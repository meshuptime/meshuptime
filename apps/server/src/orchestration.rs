//! Unified mesh orchestration in the server (ADR-0017): the `init`, `join`, `node` and
//! `authority` commands, and managed mode for `serve`, where this process supervises the node's
//! own Corrosion agent and reconciles it continuously.

use anyhow::{Context, Result, bail};
use corrosion_client::{ClientConfig, CorrosionClient};
use meshuptime_application::{
    IssuedPackage, MemberView, MembershipView, MeshAdmin, MeshAdminError, ReachablePeer,
    SystemClock,
};
use meshuptime_config::{Config, OrchestrationConfig, read_secret_file};
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::time::TimestampMs;
use meshuptime_mesh::{load_identity, load_or_create_identity};
use meshuptime_orchestrator::MemberRole;
use meshuptime_orchestrator::authority::{
    Authority, AuthorityBundle, AuthoritySettings, NoRegistry, create_enrollment,
    has_acted_as_authority, revoke,
};
use meshuptime_orchestrator::controller::{Controller, ControllerConfig, api_token, system_now};
use meshuptime_orchestrator::corrosion::CorrosionFiles;
use meshuptime_orchestrator::lifecycle::{self, NodeSpec, Outcome};
use meshuptime_orchestrator::package::Package;
use meshuptime_orchestrator::reconcile;
use meshuptime_orchestrator::state::{Endpoints, MeshPaths, MeshState, ServeLock};
use meshuptime_orchestrator::transport::{Listener, TransportError, serve};
use meshuptime_pqtls::pki::CertificateAuthority;
use meshuptime_storage::MeshRegistry;
use meshuptime_storage_corrosion::CorrosionStore;
use secrecy::SecretString;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// A managed node: its controller and its listeners.
pub struct Managed {
    pub controller: Arc<Controller>,
    pub peer_addr: SocketAddr,
    pub enroll_addr: Option<SocketAddr>,
}

fn orchestration(config: &Config) -> Result<&OrchestrationConfig> {
    config
        .orchestration
        .as_ref()
        .context("this command needs an [orchestration] section in the configuration")
}

/// Managed mode applies when orchestration is configured and the node has a mesh state.
pub fn managed(config: &Config) -> bool {
    config.orchestration.is_some() && MeshPaths::new(&config.node.data_dir).state().exists()
}

/// Whether this node runs its own Corrosion agent: a managed node enrolled as a full member.
/// API and worker members hold no replica; they use the Corrosion API configured for them.
pub fn runs_agent(config: &Config) -> bool {
    managed(config)
        && MeshState::load(&MeshPaths::new(&config.node.data_dir))
            .ok()
            .flatten()
            .is_some_and(|s| s.role == MemberRole::Full)
}

/// On a full managed node the Corrosion agent is this node's own: point the Corrosion client at
/// its address and API token, as `serve` does. Anything else is left unchanged.
pub fn point_at_managed_agent(config: &mut Config) {
    if !runs_agent(config) {
        return;
    }
    let Some(o) = config.orchestration.as_ref() else {
        return;
    };
    if let Ok(url) = url::Url::parse(&format!("http://{}", o.corrosion_api)) {
        config.corrosion.api_url = url;
        config.corrosion.bearer_token_file =
            Some(CorrosionFiles::new(&config.node.data_dir).api_token());
    }
}

fn endpoints(o: &OrchestrationConfig) -> Result<Endpoints> {
    let advertised = o.advertised().map_err(anyhow::Error::msg)?;
    Ok(Endpoints {
        peer: Some(advertised.peer),
        enroll: advertised.enroll,
        gossip: Some(advertised.gossip),
        api: None,
    })
}

fn node_spec(config: &Config, node_id: NodeId) -> Result<NodeSpec> {
    let o = orchestration(config)?;
    Ok(NodeSpec {
        node_id,
        name: config.node.name.clone(),
        region: config.node.region.clone(),
        zone: o.zone.clone(),
        endpoints: endpoints(o)?,
    })
}

fn local_node_id(config: &Config) -> Result<Option<NodeId>> {
    let stored = load_identity(&config.node.data_dir)?.map(|i| i.node_id);
    if let (Some(stored), Some(configured)) = (stored, config.node.id)
        && stored != configured
    {
        bail!("configured node.id {configured} does not match persisted id {stored}");
    }
    Ok(stored.or(config.node.id))
}

fn authority_settings(o: &OrchestrationConfig) -> AuthoritySettings {
    AuthoritySettings {
        policy_version: 1,
        cert_validity_ms: i64::try_from(o.cert_validity_ms).unwrap_or(i64::MAX),
        ..AuthoritySettings::default()
    }
}

/// The replicated registry over the node's own agent.
pub fn local_registry(o: &OrchestrationConfig, token: &str) -> Result<Arc<dyn MeshRegistry>> {
    let url = url::Url::parse(&format!("http://{}", o.corrosion_api))?;
    let mut client = ClientConfig::new(url);
    client.bearer_token = Some(SecretString::from(token.to_string()));
    Ok(Arc::new(CorrosionStore::new(
        CorrosionClient::new(client).context("building the Corrosion client")?,
    )))
}

/// The mesh registry this node reads and writes: its own agent's database on a full member;
/// on an API or worker member (no replica), the Corrosion API configured for it.
fn registry_for(
    config: &Config,
    o: &OrchestrationConfig,
    state: &MeshState,
) -> Result<Arc<dyn MeshRegistry>> {
    if state.role == MemberRole::Full {
        let token = api_token(&CorrosionFiles::new(&config.node.data_dir))?;
        return local_registry(o, &token);
    }
    tracing::info!(
        role = ?state.role,
        corrosion = %config.corrosion.api_url,
        "this member holds no database replica; it uses the configured Corrosion API"
    );
    let client = CorrosionClient::new(crate::wiring::client_config(config)?)
        .context("building the Corrosion client")?;
    Ok(Arc::new(CorrosionStore::new(client)))
}

/// The bundle `orchestration.authority_bundle_file` names, when it is set.
fn configured_bundle(o: &OrchestrationConfig) -> Result<Option<AuthorityBundle>> {
    Ok(o.authority_bundle_file
        .as_deref()
        .map(AuthorityBundle::read)
        .transpose()?)
}

/// Creates a mesh with this node as its first member and authority: the mesh `bundle` names,
/// with its CA, or else a new one.
fn init_outcome(config: &Config, bundle: Option<&AuthorityBundle>) -> Result<Outcome> {
    let paths = MeshPaths::new(&config.node.data_dir);
    let lock = ServeLock::acquire(&paths)?;
    init_locked(config, bundle, &paths, &lock)
}

fn init_locked(
    config: &Config,
    bundle: Option<&AuthorityBundle>,
    paths: &MeshPaths,
    _lock: &ServeLock,
) -> Result<Outcome> {
    let o = orchestration(config)?;
    let identity = load_or_create_identity(&config.node.data_dir, config.node.id, &SystemClock)
        .context("loading the node identity")?;
    let spec = node_spec(config, identity.node_id)?;
    Ok(match bundle {
        Some(bundle) => lifecycle::init_with_authority(
            paths,
            &spec,
            bundle,
            authority_settings(o),
            system_now(),
        )?,
        None => lifecycle::init(paths, &spec, authority_settings(o), system_now())?,
    })
}

/// `meshuptime init`: creates a mesh with this node as its first member and authority.
pub async fn init(config: &Config) -> Result<String> {
    let bundle = configured_bundle(orchestration(config)?)?;
    Ok(match init_outcome(config, bundle.as_ref())? {
        Outcome::Created(state) => format!(
            "initialized mesh {} with node {} ({}); run `meshuptime serve` to start it",
            state.cluster_id, state.node_id, state.name
        ),
        Outcome::Unchanged(state) | Outcome::Reenrolled(state) => format!(
            "already initialized: node {} of mesh {}",
            state.node_id, state.cluster_id
        ),
    })
}

/// Enrolls this node with `package`, waiting out an authority that is briefly unavailable for
/// up to [`lifecycle::JOIN_RETRY_WINDOW`].
async fn join_outcome(config: &Config, package: &Package) -> Result<Outcome> {
    let paths = MeshPaths::new(&config.node.data_dir);
    let lock = ServeLock::acquire(&paths)?;
    join_outcome_within(config, package, lifecycle::JOIN_RETRY_WINDOW, &paths, &lock).await
}

/// [`join_outcome`], retrying transient failures for at most `retry_window`.
async fn join_outcome_within(
    config: &Config,
    package: &Package,
    retry_window: Duration,
    paths: &MeshPaths,
    _lock: &ServeLock,
) -> Result<Outcome> {
    // A bound package proposes an id. On a fresh disk the id is not ours until
    // admission succeeds: a spent package must not pin the sponsor fallback to
    // an already-enrolled id. Existing/configured identities are never replaced.
    let id = local_node_id(config)?
        .or(MeshState::load(paths)?.map(|s| s.node_id))
        .or(package.node_id)
        .unwrap_or_else(|| NodeId::from_uuid(uuid::Uuid::now_v7()));
    if let Some(bound) = package.node_id
        && bound != id
    {
        return Err(lifecycle::LifecycleError::WrongNode(bound).into());
    }
    let spec = node_spec(config, id)?;
    let outcome = lifecycle::join_with(
        paths,
        package,
        &spec,
        Duration::from_secs(20),
        system_now(),
        retry_window,
    )
    .await?;
    let state = match &outcome {
        Outcome::Created(s) | Outcome::Unchanged(s) | Outcome::Reenrolled(s) => s,
    };
    load_or_create_identity(&config.node.data_dir, Some(state.node_id), &SystemClock)?;
    Ok(outcome)
}

fn already_a_member(state: &MeshState) -> String {
    format!(
        "already a member: node {} of mesh {}",
        state.node_id, state.cluster_id
    )
}

/// `meshuptime join`: enrolls this node with a package.
pub async fn join(config: &Config, package: &Package) -> Result<String> {
    Ok(match join_outcome(config, package).await? {
        Outcome::Created(state) => format!(
            "joined mesh {} as node {} ({}); run `meshuptime serve` to start it",
            state.cluster_id, state.node_id, state.name
        ),
        Outcome::Unchanged(state) => already_a_member(&state),
        Outcome::Reenrolled(state) => format!(
            "re-enrolled node {} ({}) of mesh {} with new credentials; start `meshuptime serve` to use them",
            state.node_id, state.name, state.cluster_id
        ),
    })
}

/// How long one sponsor may take to answer a package request.
const SPONSOR_TIMEOUT: Duration = Duration::from_secs(10);

/// What auto-join did, once this node is a member.
fn joined(outcome: &Outcome, via: &str) -> String {
    match outcome {
        Outcome::Created(state) => format!(
            "joined mesh {} as node {} ({}) via {via}",
            state.cluster_id, state.node_id, state.name
        ),
        Outcome::Unchanged(state) | Outcome::Reenrolled(state) => already_a_member(state),
    }
}

/// `serve` with `orchestration.auto_join`: makes this node a member unless it is one already.
///
/// In order:
/// 1. A member (`state.json` exists) continues as one.
/// 2. `package_file` is joined with. Its failure is final, except that a package refused as
///    spent (it expired, or the authority knows it as unknown, expired or already used) falls
///    back to the sponsors when there are any: a join-mode ordinal 0 that lost its volume
///    rejoins through them instead of crash-looping on the package it used up. A node given a
///    package never founds a mesh, whatever `may_init` says.
/// 3. Otherwise every sponsor is asked, in rounds until the deadline, for a package bound to
///    this node's id, presenting the join token over TLS verified against the bundle's CA.
///    A package is joined with; a join that fails (a relaying sponsor whose authority has not
///    replicated the package yet, say) is retried with a fresh package next round. A refusal
///    that retrying cannot change (401, 404, 409, 422) ends it at once: a member answered, so
///    this node never founds a mesh. With `may_init`, a round in which no sponsor gave any
///    HTTP answer founds the mesh from the authority bundle, unless a sponsor answered in an
///    earlier round: any answer means a mesh exists, so this process never founds one then.
///
/// `deadline_ms` bounds all of it, the package join included: a join waits out a briefly
/// unavailable authority only until the deadline (not for [`lifecycle::JOIN_RETRY_WINDOW`]),
/// so the chart's startupProbe never kills a member in the middle of its admission. The
/// deadline is checked between rounds: a round that has started finishes, each request
/// bounded by [`SPONSOR_TIMEOUT`].
///
/// A package join retries first an endpoint whose answer was unknown. That endpoint answered
/// `unavailable`, or took the request and never answered, so it may have consumed the token.
/// Meanwhile the join holds another endpoint's spent-token refusal for about
/// [`lifecycle::SPENT_REFUSAL_HOLD`] (30 s), and never past the deadline. Both are checked
/// between rounds: a round already in progress finishes first. So step 2's fallback to the
/// sponsors can come about 30 s later.
///
/// The same certificate comes back only from the authority that consumed the token, within 15
/// minutes, and not after it restarts. That is guaranteed on a direct retry. Through a relaying
/// member it happens only when the member forwards to that authority, which is always the case
/// in a mesh with one authority. The relay itself has no preference for the authority that
/// consumed the token.
pub async fn auto_join(config: &Config) -> Result<String> {
    let o = orchestration(config)?;
    let auto = o
        .auto_join
        .as_ref()
        .context("orchestration.auto_join is not configured")?;
    let paths = MeshPaths::new(&config.node.data_dir);
    let lock = ServeLock::acquire(&paths)?;
    if let Some(state) = MeshState::load(&paths)? {
        // A crash between committing membership and persisting node.json.
        if config.node.id.is_some_and(|id| id != state.node_id) {
            bail!(
                "configured node.id does not match mesh member {}",
                state.node_id
            );
        }
        load_or_create_identity(&config.node.data_dir, Some(state.node_id), &SystemClock)?;
        return Ok(already_a_member(&state));
    }
    let bundle = configured_bundle(o)?;
    let deadline = Instant::now() + Duration::from_millis(auto.deadline_ms);
    let until_deadline = || deadline.saturating_duration_since(Instant::now());
    let mut may_init = auto.may_init;
    if let Some(file) = &auto.package_file {
        let package = Package::read(file).with_context(|| {
            format!(
                "reading orchestration.auto_join.package_file {}",
                file.display()
            )
        })?;
        if bundle.as_ref().is_some_and(|b| {
            b.cluster_id != package.cluster_id || b.ca_cert_pem.trim() != package.ca_pem.trim()
        }) {
            bail!("the enrollment package does not belong to the configured authority bundle");
        }
        match join_outcome_within(config, &package, until_deadline(), &paths, &lock).await {
            Ok(outcome) => return Ok(joined(&outcome, &file.display().to_string())),
            Err(e)
                if !auto.sponsors.is_empty()
                    && e.downcast_ref::<lifecycle::LifecycleError>()
                        .is_some_and(lifecycle::LifecycleError::is_spent_package) =>
            {
                tracing::warn!(
                    package = %file.display(),
                    error = %format!("{e:#}"),
                    "the enrollment package is spent (expired, or already used); asking the sponsors instead"
                );
                may_init = false;
            }
            Err(e) => return Err(e),
        }
    }
    let token = match &o.join_token_file {
        Some(file) if !auto.sponsors.is_empty() => {
            Some(read_secret_file(file, 32).with_context(|| {
                format!("reading orchestration.join_token_file {}", file.display())
            })?)
        }
        _ => None,
    };
    let node_id = local_node_id(config)?.unwrap_or_else(|| NodeId::from_uuid(uuid::Uuid::now_v7()));
    // Validate local addressing before asking a sponsor to record an enrollment.
    let _ = node_spec(config, node_id)?;
    tracing::info!(
        node = %node_id,
        name = %config.node.name,
        sponsors = ?auto.sponsors,
        may_init,
        "not a member yet: auto-joining as a new node (if a member of this name lost its data, revoke its old id)"
    );
    let retry = Duration::from_millis(auto.retry_ms);
    let mut last_errors: Vec<Option<String>> = vec![None; auto.sponsors.len()];
    // Whether any sponsor has given any HTTP answer, in any round: then a mesh exists.
    let mut ever_answered = false;
    let mut round: u64 = 0;
    loop {
        round += 1;
        let mut answered: Vec<&str> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for (i, sponsor) in auto.sponsors.iter().enumerate() {
            let (Some(bundle), Some(token)) = (&bundle, &token) else {
                bail!(
                    "orchestration.auto_join.sponsors needs orchestration.authority_bundle_file and join_token_file"
                );
            };
            let error = match lifecycle::request_package(
                sponsor,
                &bundle.ca_cert_pem,
                bundle.cluster_id,
                &config.node.name,
                node_id,
                token,
                SPONSOR_TIMEOUT,
            )
            .await
            {
                Ok(package) => {
                    answered.push(sponsor);
                    if package.ca_pem.trim() != bundle.ca_cert_pem.trim() {
                        bail!("the sponsor returned a package with a different CA");
                    }
                    match join_outcome_within(config, &package, until_deadline(), &paths, &lock).await {
                        Ok(outcome) => return Ok(joined(&outcome, sponsor)),
                        Err(e) if e.downcast_ref::<lifecycle::LifecycleError>().is_some_and(|e|
                            e.is_spent_package() || matches!(e, lifecycle::LifecycleError::Unreachable(_))
                            || matches!(e, lifecycle::LifecycleError::Refused { code, .. } if code == "rate-limited")) =>
                            format!("joining with its package: {e:#}"),
                        Err(e) => return Err(e.context("joining with the sponsor's package")),
                    }
                }
                Err(e @ TransportError::Problem { status, .. }) => {
                    answered.push(sponsor);
                    if matches!(status, 401 | 404 | 409 | 422) {
                        bail!(
                            "{e}; a member answered, so this node neither retries nor founds a mesh"
                        );
                    }
                    e.to_string()
                }
                // A malformed answer proves a mesh exists. Try another sponsor.
                Err(e @ TransportError::Decode { .. }) => {
                    answered.push(sponsor);
                    e.to_string()
                }
                // A local trust configuration or policy error must stop admission.
                Err(
                    e @ (TransportError::Config(_)
                    | TransportError::Policy { .. }
                    | TransportError::Identity { .. }),
                ) => return Err(e.into()),
                // No answer: nothing listens yet, or the handshake failed.
                Err(e) => e.to_string(),
            };
            errors.push(format!("{sponsor}: {error}"));
            last_errors[i] = Some(error);
        }
        ever_answered |= !answered.is_empty();
        tracing::info!(
            round,
            ?answered,
            ever_answered,
            ?errors,
            "auto-join round {round}"
        );
        if !ever_answered && may_init {
            let bundle = bundle.as_ref().context(
                "orchestration.auto_join.may_init needs orchestration.authority_bundle_file",
            )?;
            return Ok(match init_locked(config, Some(bundle), &paths, &lock)? {
                Outcome::Created(state) => format!(
                    "initialized mesh {} from the authority bundle as node {} ({}): no sponsor answered",
                    state.cluster_id, state.node_id, state.name
                ),
                Outcome::Unchanged(state) | Outcome::Reenrolled(state) => already_a_member(&state),
            });
        }
        if Instant::now() + retry >= deadline {
            let last: Vec<String> = auto
                .sponsors
                .iter()
                .zip(&last_errors)
                .filter_map(|(sponsor, e)| e.as_ref().map(|e| format!("{sponsor}: {e}")))
                .collect();
            bail!(
                "no sponsor admitted this node within {} ms ({round} rounds); last errors: {}",
                auto.deadline_ms,
                last.join("; ")
            );
        }
        tokio::time::sleep(retry).await;
    }
}

fn load_state(config: &Config) -> Result<MeshState> {
    MeshState::load(&MeshPaths::new(&config.node.data_dir))?
        .context("this node has not initialized or joined a mesh (run `meshuptime init` or `meshuptime join`)")
}

/// How long `node enroll` waits for a local Corrosion agent that is not answering: the
/// supervisor restarts it to apply new certificates or revocation lists.
const AGENT_RESTART_WAIT: Duration = Duration::from_secs(60);

/// Creates an enrollment, retrying while the local agent is unavailable (the write was not
/// executed, so a retry with a fresh enrollment is safe); anything else fails at once.
#[allow(clippy::too_many_arguments)]
async fn enroll_retrying(
    registry: &dyn MeshRegistry,
    cluster_id: uuid::Uuid,
    ca_pem: &str,
    endpoints: Vec<String>,
    name: &str,
    role: MemberRole,
    node_id: Option<NodeId>,
    ttl_ms: i64,
    created_by: NodeId,
    give_up_after: Duration,
) -> Result<Package, meshuptime_orchestrator::authority::AuthorityError> {
    use meshuptime_orchestrator::authority::AuthorityError;
    use meshuptime_storage::StorageError;
    let deadline = tokio::time::Instant::now() + give_up_after;
    loop {
        let attempt = create_enrollment(
            registry,
            cluster_id,
            ca_pem,
            endpoints.clone(),
            name,
            role,
            node_id,
            ttl_ms,
            created_by,
            system_now(),
        )
        .await;
        match attempt {
            Err(AuthorityError::Storage(StorageError::Unavailable(reason)))
                if tokio::time::Instant::now() < deadline =>
            {
                tracing::info!(%reason, "the local Corrosion agent is not answering; retrying");
                let pause = Duration::from_millis(500)
                    .min(deadline.saturating_duration_since(tokio::time::Instant::now()));
                tokio::time::sleep(pause).await;
            }
            other => return other,
        }
    }
}

/// `meshuptime node enroll`: writes a package for a new node. Needs this node's agent running.
pub async fn enroll(
    config: &Config,
    name: &str,
    role: MemberRole,
    ttl: Duration,
    node_id: Option<NodeId>,
    out: &std::path::Path,
) -> Result<String> {
    let o = orchestration(config)?;
    let state = load_state(config)?;
    let registry = registry_for(config, o, &state)?;
    let paths = MeshPaths::new(&config.node.data_dir);
    let ca_pem = std::fs::read_to_string(paths.ca_bundle())
        .with_context(|| format!("reading {}", paths.ca_bundle().display()))?;
    let endpoints = state.enrollment_endpoints();
    if endpoints.is_empty() {
        bail!("no enrollment endpoint is known: set orchestration.enroll_listen on some node");
    }
    let package = enroll_retrying(
        &*registry,
        state.cluster_id,
        &ca_pem,
        endpoints,
        name,
        role,
        node_id,
        i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX),
        state.node_id,
        AGENT_RESTART_WAIT,
    )
    .await
    .context("recording the enrollment (is `meshuptime serve` running on this node?)")?;
    package.write(out)?;
    Ok(format!(
        "wrote {} for {name} ({}); it works once and expires at {} (Unix ms). Run on the new node: meshuptime join --package <file>",
        out.display(),
        role.as_str(),
        package.expires_at_ms
    ))
}

/// The mesh administration port (`/api/v1/mesh/...`), backed by this node's controller.
pub struct ControllerMeshAdmin {
    controller: Arc<Controller>,
}

impl ControllerMeshAdmin {
    pub fn new(controller: Arc<Controller>) -> ControllerMeshAdmin {
        ControllerMeshAdmin { controller }
    }
}

fn unavailable(e: impl std::fmt::Display) -> MeshAdminError {
    MeshAdminError::Unavailable(e.to_string())
}

#[meshuptime_storage::async_trait]
impl MeshAdmin for ControllerMeshAdmin {
    async fn create_enrollment(
        &self,
        name: &str,
        role: MemberRole,
        ttl: Duration,
        node_id: Option<NodeId>,
    ) -> Result<IssuedPackage, MeshAdminError> {
        let state = self.controller.state().read().await.clone();
        let ca_pem =
            std::fs::read_to_string(self.controller.paths().ca_bundle()).map_err(unavailable)?;
        let endpoints = state.enrollment_endpoints();
        if endpoints.is_empty() {
            return Err(MeshAdminError::Conflict("no-enrollment-endpoint"));
        }
        let package = create_enrollment(
            &*self.controller.registry(),
            state.cluster_id,
            &ca_pem,
            endpoints.clone(),
            name,
            role,
            node_id,
            i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX),
            state.node_id,
            system_now(),
        )
        .await
        .map_err(|e| match e {
            meshuptime_orchestrator::authority::AuthorityError::Invalid(message) => {
                MeshAdminError::Invalid {
                    field: "name",
                    message,
                }
            }
            other => unavailable(other),
        })?;
        Ok(IssuedPackage {
            package: SecretString::from(package.encode()),
            enrollment_id: package.enrollment_id,
            expires_at: TimestampMs(package.expires_at_ms),
            endpoints,
        })
    }

    async fn revoke(&self, node: NodeId, reason: &str) -> Result<bool, MeshAdminError> {
        let me = self.controller.state().read().await.node_id;
        if node == me {
            return Err(MeshAdminError::Conflict("self-revocation"));
        }
        let written = revoke(&*self.controller.registry(), node, me, reason, system_now())
            .await
            .map_err(unavailable)?;
        self.controller.trigger();
        Ok(written)
    }

    async fn membership(&self) -> Result<MembershipView, MeshAdminError> {
        let state = self.controller.state().read().await.clone();
        let registry = self.controller.registry();
        let members: Vec<_> = registry
            .mesh_members()
            .await
            .map_err(unavailable)?
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let revoked: Vec<NodeId> = state.revoked.iter().copied().collect();
        let authorized: Vec<MemberView> = members
            .iter()
            .filter(|m| !state.is_revoked(m.node_id))
            .map(|m| MemberView {
                node_id: m.node_id,
                name: m.name.clone(),
                role: m.role,
                revoked: false,
            })
            .collect();
        let fresh_ms =
            i64::try_from(self.controller.interval().as_millis() * 3).unwrap_or(i64::MAX);
        let now = system_now();
        let by_role = |role: MemberRole| -> Vec<NodeId> {
            authorized
                .iter()
                .filter(|m| m.role == role)
                .map(|m| m.node_id)
                .collect()
        };
        Ok(MembershipView {
            reachable_peers: state
                .peers
                .iter()
                .filter(|p| p.verified_at_ms > 0 && now - p.verified_at_ms <= fresh_ms)
                .map(|p| ReachablePeer {
                    node_id: p.node_id,
                    name: p.name.clone(),
                    role: p.role,
                    authority: p.authority,
                    verified_at: TimestampMs(p.verified_at_ms),
                })
                .collect(),
            database_members: self.controller.database_members().await,
            replication_peers: by_role(MemberRole::Full),
            api_replicas: by_role(MemberRole::Api),
            workers: by_role(MemberRole::Worker),
            authorized_members: authorized,
            revoked,
            authority: state.authority,
        })
    }
}

/// `meshuptime node revoke`.
pub async fn revoke_node(config: &Config, node: NodeId, reason: &str) -> Result<String> {
    let o = orchestration(config)?;
    let state = load_state(config)?;
    if node == state.node_id {
        bail!("a node cannot revoke itself; revoke it from another member");
    }
    let registry = registry_for(config, o, &state)?;
    let written = revoke(&*registry, node, state.node_id, reason, system_now())
        .await
        .context("recording the revocation (is `meshuptime serve` running on this node?)")?;
    let mut message = if written {
        format!(
            "revoked node {node}; members refuse it now, and Corrosion once the new revocation list is installed"
        )
    } else {
        format!("node {node} was already revoked")
    };
    if has_acted_as_authority(&*registry, node)
        .await
        .unwrap_or(false)
    {
        message.push_str(
            "\nwarning: this node has held the certificate authority. Revocation does not take the CA key \
             from it: it could still sign certificates that Corrosion gossip accepts. Rotate the CA \
             (docs/architecture/orchestration.md, \"Revoking an authority\").",
        );
    }
    Ok(message)
}

/// `meshuptime authority export`.
pub fn authority_export(config: &Config, out: &std::path::Path) -> Result<String> {
    let o = orchestration(config)?;
    let state = load_state(config)?;
    let paths = MeshPaths::new(&config.node.data_dir);
    let authority = Authority::load(
        &paths,
        state.cluster_id,
        state.node_id,
        Arc::new(NoRegistry),
        authority_settings(o),
    )?
    .context("this node does not hold the certificate authority")?;
    authority.bundle().write(out)?;
    Ok(format!(
        "wrote the authority of mesh {} to {} (mode 0600): whoever holds it can admit nodes",
        state.cluster_id,
        out.display()
    ))
}

/// `meshuptime authority create`: a new mesh identity and CA, written offline as a bundle
/// (mode 0600) that `init` and every member can be given.
pub fn authority_create(out: &std::path::Path) -> Result<String> {
    if out.symlink_metadata().is_ok() {
        bail!(
            "{} already exists; nothing was written (remove it first if you mean to replace it)",
            out.display()
        );
    }
    let cluster_id = uuid::Uuid::now_v7();
    let ca = Authority::generate_ca(cluster_id)?;
    AuthorityBundle {
        version: 1,
        cluster_id,
        ca_cert_pem: ca.certificate_pem(),
        ca_key_pem: ca.key_pem(),
    }
    .write(out)?;
    Ok(format!(
        "created the authority of a new mesh {cluster_id} in {} (mode 0600): whoever holds it can admit nodes",
        out.display()
    ))
}

/// Makes this member an authority from `bundle`: the bundle must be for its mesh and its CA the
/// one it trusts. Shared by `authority import` and `ensure_authority`.
fn import_authority(
    config: &Config,
    bundle: &AuthorityBundle,
    state: &mut MeshState,
) -> Result<()> {
    let o = orchestration(config)?;
    if bundle.cluster_id != state.cluster_id {
        bail!(
            "the bundle is for mesh {}, this node belongs to {}",
            bundle.cluster_id,
            state.cluster_id
        );
    }
    let paths = MeshPaths::new(&config.node.data_dir);
    let trusted = std::fs::read_to_string(paths.ca_bundle())?;
    let ca = CertificateAuthority::load(&bundle.ca_cert_pem, &bundle.ca_key_pem)?;
    if !trusted.contains(bundle.ca_cert_pem.trim()) {
        bail!("the bundle's CA is not the one this node trusts");
    }
    let authority = Authority::new(
        ca,
        state.cluster_id,
        state.node_id,
        Arc::new(NoRegistry),
        authority_settings(o),
    );
    authority.save(&paths)?;
    state.authority = true;
    state.save(&paths)?;
    Ok(())
}

/// `meshuptime authority import`: makes this node an authority too.
pub fn authority_import(config: &Config, bundle: &std::path::Path) -> Result<String> {
    orchestration(config)?;
    let _lock = ServeLock::acquire(&MeshPaths::new(&config.node.data_dir))?;
    let mut state = load_state(config)?;
    import_authority(config, &AuthorityBundle::read(bundle)?, &mut state)?;
    Ok(format!(
        "node {} now holds the authority of mesh {}; start `meshuptime serve` to use it",
        state.node_id, state.cluster_id
    ))
}

/// Before `serve`: when `authority_bundle_file` is set and this node is a member without the
/// authority, imports it, so every pod that mounts the bundle is an authority. `None` when
/// there is nothing to do.
pub fn ensure_authority(config: &Config) -> Result<Option<String>> {
    let Some(file) = config
        .orchestration
        .as_ref()
        .and_then(|o| o.authority_bundle_file.as_ref())
    else {
        return Ok(None);
    };
    let paths = MeshPaths::new(&config.node.data_dir);
    let Some(mut state) = MeshState::load(&paths)? else {
        return Ok(None);
    };
    let bundle = AuthorityBundle::read(file)?;
    if bundle.cluster_id != state.cluster_id {
        bail!(
            "the authority bundle {} is for mesh {}, this node belongs to {}",
            file.display(),
            bundle.cluster_id,
            state.cluster_id
        );
    }
    if state.authority {
        return Ok(None);
    }
    let _lock = ServeLock::acquire(&paths)?;
    import_authority(config, &bundle, &mut state)?;
    Ok(Some(format!(
        "node {} now holds the authority of mesh {}",
        state.node_id, state.cluster_id
    )))
}

/// Starts managed mode: the controller, the peer and enrollment listeners, and the agent.
/// `stop` stops all of it when cancelled; the returned task ends once the agent has stopped.
pub async fn start_managed(
    config: &Config,
    stop: CancellationToken,
) -> Result<(Managed, tokio::task::JoinHandle<()>)> {
    let o = orchestration(config)?;
    let paths = MeshPaths::new(&config.node.data_dir);
    // Held until the controller stops (the task below owns it).
    let lock = ServeLock::acquire(&paths)?;
    // The configured addresses are the truth: a node that moved advertises its new ones, and
    // the controller renews its certificate for them.
    let mut state = load_state(config)?;
    let wanted = endpoints(o)?;
    if state.endpoints != wanted || state.region != config.node.region {
        tracing::info!(old = ?state.endpoints, new = ?wanted, "advertised endpoints changed");
        state.endpoints = wanted;
        state.region.clone_from(&config.node.region);
        state.save(&paths)?;
    }
    let mut cfg = ControllerConfig::new(
        config.node.data_dir.clone(),
        o.corrosion_bin.clone(),
        o.schema_dir.clone(),
        o.gossip_listen,
        o.corrosion_api,
    );
    cfg.zone.clone_from(&o.zone);
    cfg.interval = Duration::from_millis(o.interval_ms);
    cfg.reconcile = reconcile::Settings {
        restart_interval_ms: i64::try_from(o.restart_interval_ms).unwrap_or(i64::MAX),
        isolation_after_ms: i64::try_from(o.isolation_after_ms).unwrap_or(i64::MAX),
        ..reconcile::Settings::default()
    };
    cfg.verify_endpoint = o.verify_endpoint;
    cfg.app_version = env!("CARGO_PKG_VERSION").to_string();
    cfg.authority = authority_settings(o);
    cfg.renew_at_percent = i64::from(o.renew_at_percent);
    if let Some(file) = &o.join_token_file {
        cfg.join_token = Some(read_secret_file(file, 32).with_context(|| {
            format!("reading orchestration.join_token_file {}", file.display())
        })?);
    }
    let registry = registry_for(config, o, &state)?;
    let controller = Controller::open(cfg, |_, _| registry, Arc::new(system_now))?;

    let service = controller.peer_service();
    let peer_listener = TcpListener::bind(o.peer_listen)
        .await
        .with_context(|| format!("binding the peer listener on {}", o.peer_listen))?;
    let peer_addr = peer_listener.local_addr()?;
    tokio::spawn(serve(
        peer_listener,
        controller.tls_watch(),
        Listener::Peer,
        service.clone().peer_router(),
        controller.authorizer(),
        stop.child_token(),
    ));
    let enroll_addr = match o.enroll_listen {
        Some(listen) => {
            let listener = TcpListener::bind(listen)
                .await
                .with_context(|| format!("binding the enrollment listener on {listen}"))?;
            let addr = listener.local_addr()?;
            tokio::spawn(serve(
                listener,
                controller.tls_watch(),
                Listener::Enroll,
                service.enroll_router(),
                controller.authorizer(),
                stop.child_token(),
            ));
            Some(addr)
        }
        None => None,
    };
    let run = tokio::spawn({
        let controller = controller.clone();
        async move {
            controller.run(stop).await;
            drop(lock);
        }
    });
    if !controller.wait_healthy(Duration::from_secs(90)).await {
        tracing::warn!(
            log = %CorrosionFiles::new(&config.node.data_dir).log().display(),
            "the managed Corrosion agent is not healthy yet; readiness stays off until it is"
        );
    }
    tracing::info!(peer = %peer_addr, enroll = ?enroll_addr, "mesh orchestration running");
    Ok((
        Managed {
            controller,
            peer_addr,
            enroll_addr,
        },
        run,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_config::AutoJoinConfig;

    #[tokio::test]
    async fn enrolling_waits_for_a_restarting_agent() {
        use meshuptime_storage::StorageError;
        use meshuptime_storage::memory::MemoryStore;
        let store = std::sync::Arc::new(MemoryStore::new());
        let unreachable = || Some(StorageError::Unavailable("Unreachable".into()));
        let enroll = |name: &'static str, give_up: Duration| {
            let store = store.clone();
            async move {
                enroll_retrying(
                    &*store,
                    uuid::Uuid::nil(),
                    "ca",
                    vec!["127.0.0.1:1".into()],
                    name,
                    MemberRole::Full,
                    None,
                    3_600_000,
                    NodeId::from_uuid(uuid::Uuid::from_u128(1)),
                    give_up,
                )
                .await
            }
        };

        // The agent is restarting (Corrosion is unreachable) and comes back.
        store.set_failure(unreachable());
        let healer = {
            let store = store.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                store.set_failure(None);
            })
        };
        let package = enroll("d", Duration::from_secs(20)).await.unwrap();
        assert_eq!(package.name, "d");
        healer.await.unwrap();

        // An agent that stays away is given up on after the deadline.
        store.set_failure(unreachable());
        let started = std::time::Instant::now();
        assert!(enroll("e", Duration::from_secs(2)).await.is_err());
        assert!(started.elapsed() >= Duration::from_secs(2));

        // A rejection is not retried.
        store.set_failure(Some(StorageError::Rejected("bad".into())));
        let started = std::time::Instant::now();
        assert!(enroll("f", Duration::from_secs(20)).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    fn config_in(dir: &std::path::Path) -> Config {
        let mut config = Config::default();
        config.node.data_dir = dir.to_path_buf();
        config.orchestration = Some(OrchestrationConfig::default());
        config
    }

    /// A joined node's state with `role`.
    fn member(dir: &std::path::Path, role: MemberRole) {
        MeshState {
            version: meshuptime_orchestrator::state::STATE_VERSION,
            cluster_id: uuid::Uuid::now_v7(),
            node_id: NodeId::from_uuid(uuid::Uuid::now_v7()),
            name: "n".into(),
            role,
            region: "local".into(),
            policy_version: 1,
            credential_generation: 1,
            authority: false,
            endpoints: Endpoints::default(),
            bootstrap: vec![],
            peers: vec![],
            revoked: std::collections::BTreeSet::new(),
            certificate: meshuptime_orchestrator::state::CertificateState {
                serial_hex: "01".into(),
                not_before: 0,
                not_after: 1,
            },
            crl_number: None,
            corrosion_config_sha256: None,
            updated_at_ms: 0,
        }
        .save(&MeshPaths::new(dir))
        .unwrap();
    }

    fn bundle_for(cluster_id: uuid::Uuid) -> AuthorityBundle {
        let ca = Authority::generate_ca(cluster_id).unwrap();
        AuthorityBundle {
            version: 1,
            cluster_id,
            ca_cert_pem: ca.certificate_pem(),
            ca_key_pem: ca.key_pem(),
        }
    }

    /// A member of `bundle`'s mesh that trusts its CA but holds no authority.
    fn member_trusting(dir: &std::path::Path, bundle: &AuthorityBundle) -> Config {
        member(dir, MemberRole::Full);
        let paths = MeshPaths::new(dir);
        let mut state = MeshState::load(&paths).unwrap().unwrap();
        state.cluster_id = bundle.cluster_id;
        state.save(&paths).unwrap();
        std::fs::create_dir_all(paths.ca_bundle().parent().unwrap()).unwrap();
        std::fs::write(paths.ca_bundle(), &bundle.ca_cert_pem).unwrap();
        let mut config = config_in(dir);
        config.orchestration.as_mut().unwrap().authority_bundle_file = Some(dir.join("b.json"));
        config
    }

    #[test]
    fn ensure_authority_imports_on_a_member_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = bundle_for(uuid::Uuid::now_v7());
        let config = member_trusting(dir.path(), &bundle);
        bundle.write(&dir.path().join("b.json")).unwrap();
        assert!(ensure_authority(&config).unwrap().is_some());
        let state = MeshState::load(&MeshPaths::new(dir.path()))
            .unwrap()
            .unwrap();
        assert!(state.authority);
        assert!(ensure_authority(&config).unwrap().is_none());
    }

    #[test]
    fn ensure_authority_refuses_a_bundle_for_another_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let config = member_trusting(dir.path(), &bundle_for(uuid::Uuid::now_v7()));
        bundle_for(uuid::Uuid::now_v7())
            .write(&dir.path().join("b.json"))
            .unwrap();
        let err = ensure_authority(&config).unwrap_err();
        assert!(format!("{err:#}").contains("belongs to"), "{err:#}");
        let state = MeshState::load(&MeshPaths::new(dir.path()))
            .unwrap()
            .unwrap();
        assert!(!state.authority);
    }

    #[test]
    fn ensure_authority_does_nothing_without_a_bundle_setting_or_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(dir.path());
        config.orchestration = None;
        assert!(ensure_authority(&config).unwrap().is_none());
        config.orchestration = Some(OrchestrationConfig::default());
        assert!(ensure_authority(&config).unwrap().is_none());
        config.orchestration.as_mut().unwrap().authority_bundle_file = Some(dir.path().join("x"));
        assert!(ensure_authority(&config).unwrap().is_none());
    }

    /// A node configured to auto-join with `auto`, holding a bundle and a join token.
    fn auto_joining(dir: &std::path::Path, auto: AutoJoinConfig) -> Config {
        bundle_for(uuid::Uuid::now_v7())
            .write(&dir.join("b.json"))
            .unwrap();
        std::fs::write(
            dir.join("join.token"),
            "a-join-token-of-at-least-32-characters",
        )
        .unwrap();
        let mut config = config_in(&dir.join("data"));
        let o = config.orchestration.as_mut().unwrap();
        o.advertise_host = "127.0.0.1".into();
        o.authority_bundle_file = Some(dir.join("b.json"));
        o.join_token_file = Some(dir.join("join.token"));
        o.auto_join = Some(auto);
        config
    }

    /// A loopback address nothing listens on.
    fn closed_port() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().to_string()
    }

    #[tokio::test]
    async fn auto_join_gives_up_at_the_deadline_naming_each_sponsors_last_error() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (closed_port(), closed_port());
        let config = auto_joining(
            dir.path(),
            AutoJoinConfig {
                sponsors: vec![first.clone(), second.clone()],
                deadline_ms: 400,
                retry_ms: 50,
                ..AutoJoinConfig::default()
            },
        );
        let started = std::time::Instant::now();
        let err = format!("{:#}", auto_join(&config).await.unwrap_err());
        assert!(started.elapsed() < Duration::from_secs(5), "{err}");
        assert!(err.contains("400 ms"), "{err}");
        for sponsor in [&first, &second] {
            assert!(
                err.contains(&format!("{sponsor}: connecting to {sponsor}")),
                "{err}"
            );
        }
        assert!(!MeshPaths::new(&config.node.data_dir).state().exists());
    }

    #[tokio::test]
    async fn auto_join_prefers_its_package_file_and_leaves_a_member_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = auto_joining(
            dir.path(),
            AutoJoinConfig {
                may_init: true,
                package_file: Some(dir.path().join("missing.package")),
                ..AutoJoinConfig::default()
            },
        );
        // The package decides: a bad one is an error, never a new mesh.
        let err = format!("{:#}", auto_join(&config).await.unwrap_err());
        assert!(err.contains("missing.package"), "{err}");
        assert!(!MeshPaths::new(&config.node.data_dir).state().exists());
        // A member continues as one, whatever else is configured.
        member(&config.node.data_dir, MemberRole::Full);
        config.orchestration.as_mut().unwrap().join_token_file = None;
        let message = auto_join(&config).await.unwrap();
        assert!(message.starts_with("already a member"), "{message}");
    }

    #[tokio::test]
    async fn auto_join_with_only_may_init_founds_the_bundles_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let config = auto_joining(
            dir.path(),
            AutoJoinConfig {
                may_init: true,
                ..AutoJoinConfig::default()
            },
        );
        let message = auto_join(&config).await.unwrap();
        let bundle = AuthorityBundle::read(&dir.path().join("b.json")).unwrap();
        let state = MeshState::load(&MeshPaths::new(&config.node.data_dir))
            .unwrap()
            .unwrap();
        assert_eq!(state.cluster_id, bundle.cluster_id);
        assert!(state.authority);
        assert!(message.contains("initialized mesh"), "{message}");
    }

    /// A package for `bundle`'s mesh, enrolling at `endpoints`, that expires `ttl_ms` after
    /// `now_ms` (minted on a throwaway registry, so no authority knows it).
    async fn package_for(
        bundle: &AuthorityBundle,
        endpoints: Vec<String>,
        ttl_ms: i64,
        now_ms: i64,
    ) -> Package {
        create_enrollment(
            &meshuptime_storage::memory::MemoryStore::new(),
            bundle.cluster_id,
            &bundle.ca_cert_pem,
            endpoints,
            "n",
            MemberRole::Full,
            None,
            ttl_ms,
            NodeId::from_uuid(uuid::Uuid::now_v7()),
            now_ms,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn auto_join_retries_a_package_join_only_until_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("join.package");
        let config = auto_joining(
            dir.path(),
            AutoJoinConfig {
                package_file: Some(file.clone()),
                deadline_ms: 1_500,
                retry_ms: 100,
                ..AutoJoinConfig::default()
            },
        );
        assert!(Duration::from_millis(1_500) < lifecycle::JOIN_RETRY_WINDOW);
        // Its one enrollment endpoint never answers, which `meshuptime join` would retry for
        // the whole JOIN_RETRY_WINDOW.
        let bundle = AuthorityBundle::read(&dir.path().join("b.json")).unwrap();
        package_for(&bundle, vec![closed_port()], 3_600_000, system_now())
            .await
            .write(&file)
            .unwrap();
        let started = std::time::Instant::now();
        let joined = tokio::time::timeout(Duration::from_secs(15), auto_join(&config))
            .await
            .expect("auto_join ran on far past its deadline");
        let err = format!("{:#}", joined.unwrap_err());
        assert!(
            started.elapsed() < Duration::from_millis(1_500) + Duration::from_secs(2),
            "{:?}: {err}",
            started.elapsed()
        );
        assert!(err.contains("no enrollment endpoint accepted"), "{err}");
        assert!(!MeshPaths::new(&config.node.data_dir).state().exists());
    }

    /// A sponsor at 127.0.0.1 with a certificate from `bundle`'s CA. It answers its first
    /// package request with `status` and `body`, then stops listening; returns its address and
    /// how many requests it answered.
    async fn sponsor_answering_once(
        bundle: &AuthorityBundle,
        status: u16,
        body: &'static str,
    ) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use meshuptime_orchestrator::protocol::paths;
        use meshuptime_orchestrator::transport::{AllowAll, PeerTls};
        use meshuptime_pqtls::pki::Identity;
        use meshuptime_pqtls::policy::TransportPolicy;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let spec = NodeSpec {
            node_id: NodeId::from_uuid(uuid::Uuid::now_v7()),
            name: "sponsor".into(),
            region: "local".into(),
            zone: None,
            endpoints: Endpoints {
                peer: Some(addr.to_string()),
                enroll: Some(addr.to_string()),
                gossip: Some(addr),
                api: None,
            },
        };
        lifecycle::init_with_authority(
            &paths,
            &spec,
            bundle,
            AuthoritySettings::default(),
            system_now(),
        )
        .unwrap();
        let identity = Identity::from_files(&paths.node_cert(1), &paths.node_key(1)).unwrap();
        let ca = CertificateAuthority::load(&bundle.ca_cert_pem, &bundle.ca_key_pem).unwrap();
        let tls = PeerTls::new(
            TransportPolicy::approved(),
            vec![ca.certificate()],
            vec![],
            Some(identity),
            bundle.cluster_id,
        );
        let (keep, tls) = tokio::sync::watch::channel(tls);
        let stop = CancellationToken::new();
        let answered = Arc::new(AtomicUsize::new(0));
        let router = axum::Router::new().route(
            paths::PACKAGES,
            axum::routing::post({
                let (stop, answered) = (stop.clone(), answered.clone());
                move || async move {
                    answered.fetch_add(1, Ordering::SeqCst);
                    // Gone once this answer is out: later rounds find nothing listening.
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        stop.cancel();
                    });
                    (axum::http::StatusCode::from_u16(status).unwrap(), body)
                }
            }),
        );
        tokio::spawn(async move {
            let _keep = keep;
            serve(
                listener,
                tls,
                Listener::Enroll,
                router,
                Arc::new(AllowAll),
                stop,
            )
            .await
        });
        (addr.to_string(), answered)
    }

    #[tokio::test]
    async fn permanent_local_join_errors_never_spend_a_sponsor_package() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = auto_joining(dir.path(), AutoJoinConfig::default());
        let bundle = AuthorityBundle::read(&dir.path().join("b.json")).unwrap();
        let (sponsor, requests) = sponsor_answering_once(&bundle, 503, "{}").await;
        config
            .orchestration
            .as_mut()
            .unwrap()
            .auto_join
            .as_mut()
            .unwrap()
            .sponsors = vec![sponsor];
        let paths = MeshPaths::new(&config.node.data_dir);
        let lock = ServeLock::acquire(&paths).unwrap();
        let err = auto_join(&config).await.unwrap_err();
        assert!(err.to_string().contains("stop it first"), "{err:#}");
        drop(lock);
        let original = load_or_create_identity(&config.node.data_dir, None, &SystemClock).unwrap();
        config.node.id = Some(NodeId::from_uuid(uuid::Uuid::now_v7()));
        let err = auto_join(&config).await.unwrap_err();
        assert!(
            err.to_string().contains("does not match persisted id"),
            "{err:#}"
        );
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(
            load_identity(&config.node.data_dir)
                .unwrap()
                .unwrap()
                .node_id,
            original.node_id
        );
        assert!(!paths.state().exists());
    }

    #[tokio::test]
    async fn a_sponsor_that_answered_once_means_never_founding() {
        // Each answer is retried (it is not final), and then the sponsor goes silent.
        for (status, body) in [
            (503, r#"{"code":"unavailable","message":"storage"}"#),
            (429, r#"{"code":"too-many-requests","message":"slow down"}"#),
            (200, "not a package"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut config = auto_joining(
                dir.path(),
                AutoJoinConfig {
                    may_init: true,
                    deadline_ms: 2_000,
                    retry_ms: 300,
                    ..AutoJoinConfig::default()
                },
            );
            let bundle = AuthorityBundle::read(&dir.path().join("b.json")).unwrap();
            let (sponsor, answered) = sponsor_answering_once(&bundle, status, body).await;
            config
                .orchestration
                .as_mut()
                .unwrap()
                .auto_join
                .as_mut()
                .unwrap()
                .sponsors = vec![sponsor];
            let result = auto_join(&config).await;
            assert_eq!(
                answered.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "{status}"
            );
            let err = format!(
                "{:#}",
                result.expect_err(&format!("{status}: it founded a mesh"))
            );
            assert!(err.contains("no sponsor admitted"), "{status}: {err}");
            assert!(
                !MeshPaths::new(&config.node.data_dir).state().exists(),
                "{status}: state.json"
            );
        }
    }

    #[tokio::test]
    async fn an_expired_package_falls_back_to_the_sponsors() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("join.package");
        let sponsor = closed_port();
        let mut config = auto_joining(
            dir.path(),
            AutoJoinConfig {
                package_file: Some(file.clone()),
                deadline_ms: 600,
                retry_ms: 100,
                ..AutoJoinConfig::default()
            },
        );
        let bundle = AuthorityBundle::read(&dir.path().join("b.json")).unwrap();
        let an_hour_ago = system_now() - 3_600_000;
        package_for(&bundle, vec![closed_port()], 60_000, an_hour_ago)
            .await
            .write(&file)
            .unwrap();
        // Without sponsors the refusal stands.
        let err = format!("{:#}", auto_join(&config).await.unwrap_err());
        assert!(err.contains("expired"), "{err}");
        // With sponsors, they are asked instead (here none answers, so it ends at the deadline).
        config
            .orchestration
            .as_mut()
            .unwrap()
            .auto_join
            .as_mut()
            .unwrap()
            .sponsors = vec![sponsor.clone()];
        let err = format!("{:#}", auto_join(&config).await.unwrap_err());
        assert!(err.contains("no sponsor admitted"), "{err}");
        assert!(
            err.contains(&format!("{sponsor}: connecting to {sponsor}")),
            "{err}"
        );
        // A join mode node never founds a mesh, even when nothing answers at all.
        config
            .orchestration
            .as_mut()
            .unwrap()
            .auto_join
            .as_mut()
            .unwrap()
            .may_init = true;
        let err = format!("{:#}", auto_join(&config).await.unwrap_err());
        assert!(err.contains("no sponsor admitted"), "{err}");
        assert!(!MeshPaths::new(&config.node.data_dir).state().exists());
    }

    #[test]
    fn an_api_member_keeps_its_configured_corrosion() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(dir.path());
        member(dir.path(), MemberRole::Api);
        let before = config.clone();
        assert!(managed(&config) && !runs_agent(&config));
        point_at_managed_agent(&mut config);
        assert_eq!(config.corrosion.api_url, before.corrosion.api_url);
        assert_eq!(config.corrosion.bearer_token_file, None);
    }

    #[test]
    fn managed_node_points_the_cli_at_its_own_agent() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(dir.path());
        member(dir.path(), MemberRole::Full);
        point_at_managed_agent(&mut config);
        assert_eq!(config.corrosion.api_url.as_str(), "http://127.0.0.1:8788/");
        assert_eq!(
            config.corrosion.bearer_token_file,
            Some(CorrosionFiles::new(dir.path()).api_token())
        );
    }

    #[test]
    fn unmanaged_config_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_in(dir.path());
        let before = config.clone();
        point_at_managed_agent(&mut config);
        assert_eq!(config.corrosion.api_url, before.corrosion.api_url);
        assert_eq!(config.corrosion.bearer_token_file, None);
    }
}
