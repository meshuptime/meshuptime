//! The MeshController: one per full node, no leader.
//!
//! Each pass, event-driven (the agent exited, someone asked) and periodic (every interval,
//! with jitter so nodes never synchronize):
//! 1. load trusted local state, and the replicated registry when it can be read;
//! 2. take every revocation into the sticky local cache; a revoked node stops here;
//! 3. authority duties: register itself, issue a new revocation list when needed;
//! 4. install the newest valid revocation list (it must not revoke this node);
//! 5. discover peers: dial cached and registry hints over mutual TLS, keep only verified,
//!    non-revoked members of this mesh;
//! 6. renew this node's certificate at two thirds of its life, or when its addresses changed;
//! 7. publish this node's endpoints;
//! 8. render the desired Corrosion configuration with a bounded, diverse bootstrap list;
//! 9. inspect the agent and let [`reconcile::decide`] choose the minimal actions;
//! 10. carry them out: write, start, restart, rejoin or stop. A started agent must answer
//!     health and pass the endpoint gate (it negotiates the policy and refuses everything
//!     weaker) before its configuration becomes the last good one; an agent that fails the
//!     gate is stopped, never served.
//!
//! Nothing here deletes database state or edits Corrosion's database file.

use crate::authority::{Authority, AuthoritySettings, sans_for};
use crate::bootstrap::{DEFAULT_MAX_BOOTSTRAP, authorized_candidates, select_bootstrap};
use crate::corrosion::{
    CorrosionFiles, CorrosionManager, CorrosionTls, Desired, config_sha256, render,
};
use crate::lifecycle::{certificate_state, write_credentials};
use crate::peer_service::{PeerService, SharedState};
use crate::protocol::{
    CrlResponse, Hello, PROTOCOL_VERSION, RenewRequest, RenewResponse, check_version, paths,
};
use crate::reconcile::{self, Action, Memory, Observation};
use crate::state::{Endpoints, MeshPaths, MeshState, PeerHint, StateError, write_atomic};
use crate::supervisor::{AgentStatus, Supervisor};
use crate::transport::{Authorizer, PeerClient, PeerTls};
use crate::{MemberRole, identity_uri};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::StreamExt as _;
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::membership::{EndpointRecord, MemberRecord};
use meshuptime_domain::time::TimestampMs;
use meshuptime_pqtls::certinfo::{inspect, spki};
use meshuptime_pqtls::gate::{Endpoint, verify_crl, verify_node_certificate};
use meshuptime_pqtls::pki::{Identity, NodeKey};
use meshuptime_pqtls::policy::TransportPolicy;
use meshuptime_storage::{MeshRegistry, MeshWrite};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, CertificateRevocationListDer};
use secrecy::SecretString;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, watch};
use tokio_util::sync::CancellationToken;

/// Peers dialed per pass at most.
const MAX_DIAL: usize = 64;
const DIAL_CONCURRENCY: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum ControllerError {
    #[error("this node has not initialized or joined a mesh (no {0})")]
    NotInitialized(String),
    #[error(transparent)]
    State(#[from] StateError),
    #[error("{0}")]
    Io(String),
    #[error("TLS material: {0}")]
    Tls(String),
    #[error("{0}")]
    Config(String),
}

#[derive(Clone, Debug)]
pub struct ControllerConfig {
    pub data_dir: PathBuf,
    pub corrosion_bin: PathBuf,
    pub schema_dir: PathBuf,
    /// Where the agent's gossip socket binds (the advertised address is in the mesh state).
    pub gossip_bind: SocketAddr,
    /// The agent's API, loopback only.
    pub corrosion_api: SocketAddr,
    pub zone: Option<String>,
    pub interval: Duration,
    pub reconcile: reconcile::Settings,
    pub peer_timeout: Duration,
    pub start_timeout: Duration,
    /// Probe the gossip endpoint after every start (the spec's "verify negotiated algorithms").
    pub verify_endpoint: bool,
    pub app_version: String,
    pub authority: AuthoritySettings,
    /// Renew once this share of the certificate's lifetime has passed.
    pub renew_at_percent: i64,
    /// Lets `POST /enroll/v1/packages` mint packages for holders of this token.
    pub join_token: Option<SecretString>,
}

impl ControllerConfig {
    pub fn new(
        data_dir: PathBuf,
        corrosion_bin: PathBuf,
        schema_dir: PathBuf,
        gossip_bind: SocketAddr,
        corrosion_api: SocketAddr,
    ) -> ControllerConfig {
        ControllerConfig {
            data_dir,
            corrosion_bin,
            schema_dir,
            gossip_bind,
            corrosion_api,
            zone: None,
            interval: Duration::from_secs(15),
            reconcile: reconcile::Settings::default(),
            peer_timeout: Duration::from_secs(5),
            start_timeout: Duration::from_secs(60),
            verify_endpoint: true,
            app_version: String::new(),
            authority: AuthoritySettings::default(),
            renew_at_percent: 66,
            join_token: None,
        }
    }
}

/// Refuses revoked identities, and identities no authority enrolled.
struct RevocationAuthorizer {
    revoked: Arc<RwLock<BTreeSet<NodeId>>>,
    /// The registry's members, once read (`None` before, or while it is empty: a fresh
    /// database that has not synced yet must not lock every peer out).
    members: Arc<RwLock<Option<BTreeSet<NodeId>>>>,
}

impl Authorizer for RevocationAuthorizer {
    /// A peer is served when it is not revoked and, once the registry is known, an authority
    /// enrolled it. The CA alone is not enough: a revoked authority still holds the CA key
    /// and could mint identities (revoking an authority also needs a CA rotation; see
    /// ADR-0017).
    fn authorized(&self, node: NodeId) -> bool {
        let revoked = self.revoked.read().map_or(true, |r| r.contains(&node));
        let enrolled = self
            .members
            .read()
            .is_ok_and(|m| m.as_ref().is_none_or(|m| m.contains(&node)));
        !revoked && enrolled
    }
}

/// What one pass did, for logs and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub actions: Vec<Action>,
    pub verified_peers: Vec<NodeId>,
    pub renewed: bool,
    pub crl_installed: Option<u64>,
    pub self_revoked: bool,
    pub errors: Vec<String>,
}

pub struct Controller {
    cfg: ControllerConfig,
    paths: MeshPaths,
    files: CorrosionFiles,
    policy: TransportPolicy,
    state: SharedState,
    manager: CorrosionManager,
    supervisor: Supervisor,
    registry: Arc<dyn MeshRegistry>,
    authority: Option<Arc<Authority>>,
    tls: watch::Sender<PeerTls>,
    revoked: Arc<RwLock<BTreeSet<NodeId>>>,
    /// The registry's members, once known (see [`RevocationAuthorizer`]).
    members: Arc<RwLock<Option<BTreeSet<NodeId>>>>,
    memory: Mutex<Memory>,
    /// The configuration the running agent started with (restarts are decided against it).
    running_config: std::sync::Mutex<Option<String>>,
    leads: Mutex<Vec<PeerHint>>,
    healthy: AtomicBool,
    api_token: String,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    wake: Notify,
    pass: Mutex<()>,
}

fn io(e: impl std::fmt::Display) -> ControllerError {
    ControllerError::Io(e.to_string())
}

/// The wall clock in Unix milliseconds.
pub fn system_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The agent API's bearer token, created once (mode 0600).
pub fn api_token(files: &CorrosionFiles) -> Result<String, ControllerError> {
    let path = files.api_token();
    if let Ok(token) = std::fs::read_to_string(&path) {
        let token = token.trim().to_string();
        if token.len() >= 32 {
            return Ok(token);
        }
    }
    let mut raw = [0u8; 32];
    rand::fill(&mut raw);
    let token = hex::encode(raw);
    write_atomic(&path, token.as_bytes(), 0o600).map_err(io)?;
    Ok(token)
}

/// This node's TLS material as files say it is now.
pub fn load_tls(
    paths: &MeshPaths,
    state: &MeshState,
    policy: &TransportPolicy,
) -> Result<PeerTls, ControllerError> {
    let tls_error = |e: String| ControllerError::Tls(e);
    let roots: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(paths.ca_bundle())
        .map_err(|e| tls_error(e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| tls_error(e.to_string()))?;
    let crls: Vec<CertificateRevocationListDer<'static>> = if paths.crl().exists() {
        CertificateRevocationListDer::pem_file_iter(paths.crl())
            .map_err(|e| tls_error(e.to_string()))?
            .collect::<Result<_, _>>()
            .map_err(|e| tls_error(e.to_string()))?
    } else {
        Vec::new()
    };
    let identity = Identity::from_files(
        &paths.node_cert(state.credential_generation),
        &paths.node_key(state.credential_generation),
    )
    .map_err(|e| tls_error(e.to_string()))?;
    Ok(PeerTls::new(
        policy.clone(),
        roots,
        crls,
        Some(identity),
        state.cluster_id,
    ))
}

fn credentials_fingerprint(paths: &MeshPaths, generation: u64) -> String {
    let mut hash = Sha256::new();
    for path in [
        paths.ca_bundle(),
        paths.node_cert(generation),
        paths.node_key(generation),
        paths.crl(),
    ] {
        hash.update(std::fs::read(&path).unwrap_or_default());
        hash.update([0u8]);
    }
    hex::encode(&hash.finalize()[..16])
}

fn jittered(interval: Duration) -> Duration {
    let factor = 0.8 + rand::random::<f64>() * 0.4;
    interval.mul_f64(factor)
}

impl Controller {
    /// Opens the controller for a node that has initialized or joined a mesh. `make_registry`
    /// builds the replicated registry over the managed agent's API (address and token).
    pub fn open(
        cfg: ControllerConfig,
        make_registry: impl FnOnce(SocketAddr, &str) -> Arc<dyn MeshRegistry>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Arc<Controller>, ControllerError> {
        let paths = MeshPaths::new(&cfg.data_dir);
        let state = MeshState::load(&paths)?
            .ok_or_else(|| ControllerError::NotInitialized(paths.state().display().to_string()))?;
        let files = CorrosionFiles::new(&cfg.data_dir);
        let policy = TransportPolicy::approved();
        let token = api_token(&files)?;
        let manager =
            CorrosionManager::new(files.clone(), policy.clone(), cfg.corrosion_api, &token)
                .map_err(|e| ControllerError::Config(e.to_string()))?;
        let registry = make_registry(cfg.corrosion_api, &token);
        let authority = if state.authority {
            Authority::load(
                &paths,
                state.cluster_id,
                state.node_id,
                registry.clone(),
                cfg.authority,
            )
            .map_err(|e| ControllerError::Config(e.to_string()))?
            .map(Arc::new)
        } else {
            None
        };
        let tls = load_tls(&paths, &state, &policy)?;
        let (tls, _) = watch::channel(tls);
        let supervisor = Supervisor::new(cfg.corrosion_bin.clone(), files.clone());
        Ok(Arc::new(Controller {
            revoked: Arc::new(RwLock::new(state.revoked.clone())),
            members: Arc::new(RwLock::new(None)),
            state: Arc::new(tokio::sync::RwLock::new(state)),
            cfg,
            paths,
            files,
            policy,
            manager,
            supervisor,
            registry,
            authority,
            tls,
            memory: Mutex::new(Memory::default()),
            running_config: std::sync::Mutex::new(None),
            leads: Mutex::new(Vec::new()),
            healthy: AtomicBool::new(false),
            api_token: token,
            now,
            wake: Notify::new(),
            pass: Mutex::new(()),
        }))
    }

    pub fn api_addr(&self) -> SocketAddr {
        self.cfg.corrosion_api
    }

    pub fn api_token(&self) -> &str {
        &self.api_token
    }

    pub fn state(&self) -> SharedState {
        self.state.clone()
    }

    pub fn authority(&self) -> Option<Arc<Authority>> {
        self.authority.clone()
    }

    pub fn registry(&self) -> Arc<dyn MeshRegistry> {
        self.registry.clone()
    }

    pub fn paths(&self) -> &MeshPaths {
        &self.paths
    }

    /// The managed agent answered health and passed the gate since it last started.
    pub fn healthy(&self) -> bool {
        self.healthy.load(Ordering::SeqCst)
    }

    pub fn authorizer(&self) -> Arc<dyn Authorizer> {
        Arc::new(RevocationAuthorizer {
            revoked: self.revoked.clone(),
            members: self.members.clone(),
        })
    }

    /// The current TLS material; listeners follow it.
    pub fn tls_watch(&self) -> watch::Receiver<PeerTls> {
        self.tls.subscribe()
    }

    /// A client with this node's current identity.
    pub fn client(&self) -> Result<PeerClient, ControllerError> {
        PeerClient::new(
            self.tls.borrow().clone(),
            self.authorizer(),
            self.cfg.peer_timeout,
        )
        .map_err(|e| ControllerError::Tls(e.to_string()))
    }

    /// The handlers for this node's peer and enrollment listeners.
    pub fn peer_service(self: &Arc<Self>) -> Arc<PeerService> {
        let (for_client, for_ready) = (self.clone(), self.clone());
        let service = PeerService::new(
            self.state.clone(),
            self.authority.clone(),
            self.registry.clone(),
            Arc::new(move || for_client.client().ok()),
            self.cfg.app_version.clone(),
            Arc::new(move || for_ready.healthy()),
            self.now.clone(),
        );
        Arc::new(match &self.cfg.join_token {
            Some(token) => service.with_join_token(token, self.paths.ca_bundle()),
            None => service,
        })
    }

    /// Asks for a pass now.
    pub fn trigger(&self) {
        self.wake.notify_one();
    }

    /// Waits until the agent is healthy, or `timeout`.
    pub async fn wait_healthy(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if self.healthy() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.healthy()
    }

    /// Runs passes until `shutdown`, then stops the agent gracefully.
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let mut status = self.supervisor.subscribe();
        loop {
            match self.reconcile_once().await {
                Ok(report) if !report.actions.is_empty() || !report.errors.is_empty() => {
                    tracing::info!(actions = ?report.actions, errors = ?report.errors, "reconciled");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "reconciliation failed"),
            }
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = tokio::time::sleep(jittered(self.cfg.interval)) => {}
                changed = status.changed() => {
                    if changed.is_ok() {
                        // Debounce: let a burst of status changes settle.
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
                () = self.wake.notified() => {}
            }
        }
        self.healthy.store(false, Ordering::SeqCst);
        if let Err(e) = self.supervisor.stop(Duration::from_secs(15)).await {
            tracing::warn!(error = %e, "stopping the Corrosion agent");
        }
    }

    /// Stops the agent without stopping the controller (tests, decommissioning).
    pub async fn stop_agent(&self) {
        self.healthy.store(false, Ordering::SeqCst);
        let _ = self.supervisor.stop(Duration::from_secs(15)).await;
        self.set_running_config(None);
    }

    /// The configuration the running agent started with.
    fn running_config(&self) -> Option<String> {
        self.running_config.lock().map_or(None, |c| c.clone())
    }

    fn set_running_config(&self, config: Option<String>) {
        if let Ok(mut running) = self.running_config.lock() {
            *running = config;
        }
    }

    pub async fn agent_pid(&self) -> Option<u32> {
        self.supervisor.pid().await
    }

    /// The SWIM members the agent reports (`None` when it is not running or cannot say).
    pub async fn database_members(&self) -> Option<usize> {
        match self.supervisor.status() {
            AgentStatus::Running { .. } => self.manager.members().await.ok().map(|m| m.len()),
            _ => None,
        }
    }

    /// How often passes run.
    pub fn interval(&self) -> Duration {
        self.cfg.interval
    }

    /// One reconciliation pass.
    pub async fn reconcile_once(&self) -> Result<PassReport, ControllerError> {
        let _one_at_a_time = self.pass.lock().await;
        let now = (self.now)();
        let mut report = PassReport::default();
        let mut state = self.state.read().await.clone();
        let before = state.clone();

        // 1–2. The registry, when readable, and revocations.
        let revocations = self.registry.mesh_revocations().await.ok();
        let members: Option<Vec<MemberRecord>> = self
            .registry
            .mesh_members()
            .await
            .ok()
            .map(|rows| rows.into_iter().filter_map(Result::ok).collect());
        let endpoint_rows: Option<Vec<EndpointRecord>> = self
            .registry
            .mesh_endpoints()
            .await
            .ok()
            .map(|rows| rows.into_iter().filter_map(Result::ok).collect());
        for revocation in revocations.into_iter().flatten().filter_map(Result::ok) {
            state.revoke(revocation.node_id);
        }
        report.self_revoked = state.is_revoked(state.node_id);
        if let Ok(mut revoked) = self.revoked.write() {
            revoked.clone_from(&state.revoked);
        }
        if let Some(rows) = members.as_ref().filter(|rows| !rows.is_empty())
            && let Ok(mut known) = self.members.write()
        {
            *known = Some(rows.iter().map(|m| m.node_id).collect());
        }

        if !report.self_revoked {
            // 3. Authority duties.
            if let Some(authority) = &self.authority
                && members.is_some()
            {
                let cert =
                    std::fs::read_to_string(self.paths.node_cert(state.credential_generation))
                        .unwrap_or_default();
                if let Err(e) = authority
                    .ensure_self_registered(&state.name, &cert, state.credential_generation, now)
                    .await
                {
                    report
                        .errors
                        .push(format!("registering this authority: {e}"));
                }
                if let Err(e) = authority.refresh_crl(now).await {
                    report
                        .errors
                        .push(format!("issuing a revocation list: {e}"));
                }
            }
            // 4. The newest revocation list from the registry, by its signed number.
            if let Ok(rows) = self.registry.mesh_crls().await {
                let pems = rows.into_iter().filter_map(Result::ok).map(|r| r.crl_pem);
                if let Some((number, pem)) = self.best_crl(&state, pems) {
                    match self.install_crl(&mut state, &pem, number) {
                        Ok(()) => report.crl_installed = Some(number),
                        Err(e) => report.errors.push(format!("revocation list {number}: {e}")),
                    }
                }
            }
        }

        // 5. Discovery.
        let registry_hints = registry_hints(&state, members.as_deref(), endpoint_rows.as_deref());
        let hellos = if report.self_revoked {
            Vec::new()
        } else {
            self.discover(&mut state, &registry_hints, now, &mut report)
                .await
        };
        // A revocation list newer than ours, from an authority, when the registry could not
        // say (the database may be the thing that is broken).
        if !report.self_revoked && report.crl_installed.is_none() {
            self.fetch_crl_from_peers(&mut state, &hellos, &mut report)
                .await;
        }

        // 6. Renewal.
        if !report.self_revoked && self.renewal_due(&state, now) {
            match self.renew(&mut state, &hellos, now).await {
                Ok(()) => report.renewed = true,
                Err(e) => report.errors.push(format!("renewal: {e}")),
            }
        }

        // 7. Publish this node's endpoints.
        if !report.self_revoked
            && let Some(rows) = &endpoint_rows
        {
            let json = serde_json::to_string(&state.endpoints).unwrap_or_default();
            let zone = self.cfg.zone.clone().unwrap_or_default();
            let current = rows.iter().find(|r| r.node_id == state.node_id);
            if current.is_none_or(|r| {
                r.endpoints_json != json || r.region != state.region || r.zone != zone
            }) {
                let record = EndpointRecord {
                    node_id: state.node_id,
                    endpoints_json: json,
                    region: state.region.clone(),
                    zone,
                    updated_at: TimestampMs(now.max(current.map_or(0, |r| r.updated_at.0 + 1))),
                };
                if let Err(e) = self
                    .registry
                    .apply_mesh(&[MeshWrite::PutEndpoints(record)])
                    .await
                {
                    report.errors.push(format!("publishing endpoints: {e}"));
                }
            }
        }

        // 8–9. The desired configuration and the decision.
        let member_roles: Option<BTreeMap<NodeId, MemberRole>> = members
            .as_ref()
            .filter(|m| !m.is_empty())
            .map(|m| m.iter().map(|m| (m.node_id, m.role)).collect());
        let candidates = authorized_candidates(&state, &registry_hints, member_roles.as_ref());
        let fresh_ms = i64::try_from(self.cfg.interval.as_millis() * 3).unwrap_or(i64::MAX);
        let bootstrap: Vec<String> = select_bootstrap(
            state.node_id,
            &candidates,
            DEFAULT_MAX_BOOTSTRAP,
            now,
            fresh_ms,
        )
        .into_iter()
        .map(|a| a.to_string())
        .collect();
        let credentials = credentials_fingerprint(&self.paths, state.credential_generation);
        let desired = self.desired(&state, bootstrap, credentials.clone())?;
        let desired_text = render(&self.files, &desired);
        let on_disk = self.manager.current();
        let agent = self.supervisor.status();
        let running_config = match &agent {
            AgentStatus::Running { .. } => self.running_config(),
            _ => None,
        };
        let members_seen = match &agent {
            AgentStatus::Running { .. } => self.manager.members().await.ok().map(|m| m.len()),
            _ => None,
        };
        let observation = Observation {
            now_ms: now,
            agent: agent.clone(),
            config_on_disk: on_disk,
            running_config,
            desired_config: desired_text.clone(),
            credentials,
            members: members_seen,
            // Replicas by the registry's record when known, not by what peers claim.
            reachable_peers: hellos
                .iter()
                .filter(|h| {
                    member_roles
                        .as_ref()
                        .map_or(Some(h.role), |m| m.get(&h.node_id).copied())
                        == Some(MemberRole::Full)
                })
                .count(),
            self_revoked: report.self_revoked,
            runs_agent: state.role == MemberRole::Full,
        };
        let actions = {
            let mut memory = self.memory.lock().await;
            reconcile::decide(&observation, &mut memory, &self.cfg.reconcile)
        };
        if !matches!(agent, AgentStatus::Running { .. }) {
            self.healthy.store(false, Ordering::SeqCst);
        }

        // 10. Carry them out.
        for action in &actions {
            match action {
                Action::WriteConfig => {
                    if let Err(e) = self.manager.apply(&desired_text) {
                        // Never start or keep restarting on a configuration the gate refuses.
                        report.errors.push(format!("configuration refused: {e}"));
                        break;
                    }
                }
                Action::Start => {
                    if let Err(e) = self.start_agent(&mut state, &desired_text).await {
                        report.errors.push(e);
                    }
                }
                Action::Restart(cause) => {
                    tracing::info!(?cause, "restarting the Corrosion agent");
                    self.healthy.store(false, Ordering::SeqCst);
                    if let Err(e) = self.supervisor.stop(Duration::from_secs(15)).await {
                        report.errors.push(format!("stopping the agent: {e}"));
                        continue;
                    }
                    self.set_running_config(None);
                    if let Err(e) = self.start_agent(&mut state, &desired_text).await {
                        report.errors.push(e);
                    }
                }
                Action::Stop => {
                    tracing::warn!("this node is revoked: stopping its Corrosion agent");
                    self.stop_agent().await;
                }
                Action::Rejoin => {
                    if let Err(e) = self.manager.rejoin().await {
                        report.errors.push(format!("rejoin: {e}"));
                    }
                }
            }
        }
        report.actions = actions;

        // A member without a replica is healthy while the registry (the full member's
        // Corrosion API it uses) answers.
        if state.role != MemberRole::Full {
            self.healthy
                .store(members.is_some() && !report.self_revoked, Ordering::SeqCst);
        }
        // Healthy agents keep being checked; a pass must notice one that stopped answering.
        if matches!(self.supervisor.status(), AgentStatus::Running { .. })
            && report.actions.is_empty()
        {
            let answering = self.manager.health().await.is_ok_and(|h| h.db_ok);
            // Only an agent running the configuration that passed the gate counts.
            let verified = self.running_config().is_some_and(|c| {
                state.corrosion_config_sha256.as_deref() == Some(config_sha256(&c).as_str())
            });
            self.healthy.store(answering && verified, Ordering::SeqCst);
        }

        if state != before {
            state.updated_at_ms = now;
            state.save(&self.paths)?;
            *self.state.write().await = state;
        }
        Ok(report)
    }

    fn desired(
        &self,
        state: &MeshState,
        bootstrap: Vec<String>,
        credentials: String,
    ) -> Result<Desired, ControllerError> {
        let advertise = state.endpoints.gossip.ok_or_else(|| {
            ControllerError::Config("this node advertises no gossip address".into())
        })?;
        let crl = self.paths.crl();
        Ok(Desired {
            schema_dir: self.cfg.schema_dir.clone(),
            gossip_bind: self.cfg.gossip_bind,
            gossip_advertise: advertise,
            bootstrap,
            tls: CorrosionTls::for_policy(
                &self.policy,
                self.paths.node_cert(state.credential_generation),
                self.paths.node_key(state.credential_generation),
                self.paths.ca_bundle(),
                crl.exists().then_some(crl),
            ),
            api_addr: self.cfg.corrosion_api,
            api_token: self.api_token.clone(),
            credentials,
        })
    }

    /// Starts the agent on `text` (already on disk) and verifies it: health, then the endpoint
    /// gate. On success the configuration becomes the last good one. On failure the agent is
    /// stopped, further attempts back off (1 s doubling to 5 min), and the last good
    /// configuration, when it differs, runs meanwhile, so the node keeps replicating.
    async fn start_agent(&self, state: &mut MeshState, text: &str) -> Result<(), String> {
        match self.try_start(state, text).await {
            Ok(()) => {
                self.memory.lock().await.start_succeeded();
                Ok(())
            }
            Err(e) => {
                self.memory.lock().await.start_failed((self.now)());
                self.stop_agent().await;
                match self.manager.restore_last_good() {
                    Ok(true) => {
                        if let Some(good) = self.manager.current() {
                            tracing::warn!(error = %e, "back to the last good Corrosion configuration");
                            self.run_last_good(state, &good).await;
                        }
                    }
                    Ok(false) => {}
                    Err(restore) => {
                        tracing::warn!(error = %restore, "restoring the last good configuration")
                    }
                }
                Err(e)
            }
        }
    }

    /// Runs the last good configuration (it passed the gate when it was promoted).
    async fn run_last_good(&self, state: &MeshState, good: &str) {
        let sha = config_sha256(good);
        if self.supervisor.start(&sha).await.is_err() {
            return;
        }
        self.set_running_config(Some(good.to_string()));
        let deadline = tokio::time::Instant::now() + self.cfg.start_timeout;
        while tokio::time::Instant::now() < deadline {
            if self.manager.health().await.is_ok_and(|h| h.db_ok) {
                let verified = state.corrosion_config_sha256.as_deref() == Some(sha.as_str());
                self.healthy.store(verified, Ordering::SeqCst);
                return;
            }
            if !matches!(self.supervisor.status(), AgentStatus::Running { .. }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn try_start(&self, state: &mut MeshState, text: &str) -> Result<(), String> {
        let sha = config_sha256(text);
        self.supervisor
            .start(&sha)
            .await
            .map_err(|e| format!("starting the agent: {e}"))?;
        self.set_running_config(Some(text.to_string()));
        let deadline = tokio::time::Instant::now() + self.cfg.start_timeout;
        loop {
            if self.manager.health().await.is_ok_and(|h| h.db_ok) {
                break;
            }
            if !matches!(self.supervisor.status(), AgentStatus::Running { .. }) {
                return Err(format!(
                    "the agent exited while starting; see {}",
                    self.files.log().display()
                ));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("the agent did not answer health in time".into());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // Every configuration passes the gate once, whether this node started the agent or
        // adopted it: an adopted agent is skipped only if it runs the configuration verified
        // before.
        let already_verified = state.corrosion_config_sha256.as_deref() == Some(sha.as_str());
        if self.cfg.verify_endpoint && !already_verified {
            let tls = self.tls.borrow().clone();
            let identity = Identity::from_files(
                &self.paths.node_cert(state.credential_generation),
                &self.paths.node_key(state.credential_generation),
            )
            .map_err(|e| e.to_string())?;
            let advertise = state.endpoints.gossip.ok_or("no gossip address")?;
            let endpoint = Endpoint {
                addr: if advertise.ip().is_unspecified() {
                    self.cfg.gossip_bind
                } else {
                    advertise
                },
                server_name: advertise.ip().to_string(),
                client_identity: identity,
                trust_roots: tls_roots(&tls),
            };
            if let Err(e) = self.manager.verify_endpoint(&endpoint).await {
                tracing::error!(error = %e, "the Corrosion agent fails the transport policy; stopping it");
                return Err(format!("endpoint gate: {e}"));
            }
        }
        self.manager.promote().map_err(|e| e.to_string())?;
        state.corrosion_config_sha256 = Some(sha);
        self.healthy.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// The list to install among `candidates`: one the trust bundle's CA signed, current, not
    /// revoking this node, and newer by its signed number than the installed one. Numbers
    /// stated beside a list (a registry row, a peer's answer) are never used.
    fn best_crl(
        &self,
        state: &MeshState,
        candidates: impl IntoIterator<Item = String>,
    ) -> Option<(u64, String)> {
        let roots = tls_roots(&self.tls.borrow());
        let leaf = std::fs::read_to_string(self.paths.node_cert(state.credential_generation))
            .ok()
            .and_then(|pem| CertificateDer::from_pem_slice(pem.as_bytes()).ok())?;
        candidates
            .into_iter()
            .filter_map(|pem| {
                let contents = verify_crl(&self.policy, &roots, &pem).ok()?;
                verify_node_certificate(&self.policy, &roots, &leaf, Some(&pem)).ok()?;
                Some((contents.number, pem))
            })
            .filter(|(number, _)| state.crl_number < Some(*number))
            .max_by_key(|(number, _)| *number)
    }

    fn install_crl(&self, state: &mut MeshState, crl_pem: &str, number: u64) -> Result<(), String> {
        write_atomic(&self.paths.crl(), crl_pem.as_bytes(), 0o644).map_err(|e| e.to_string())?;
        state.crl_number = Some(number);
        self.reload_tls(state);
        Ok(())
    }

    /// A newer list from an authority peer, for when the registry has none (the database may
    /// be what is broken). A peer's claimed number only decides whether to ask; what is
    /// installed is chosen by [`Controller::best_crl`].
    async fn fetch_crl_from_peers(
        &self,
        state: &mut MeshState,
        hellos: &[Hello],
        report: &mut PassReport,
    ) {
        let Some(best) = hellos
            .iter()
            .filter(|h| h.authority && h.crl_number > state.crl_number)
            .max_by_key(|h| h.crl_number)
        else {
            return;
        };
        let Some(addr) = best.endpoints.peer.clone() else {
            return;
        };
        let Ok(client) = self.client() else {
            return;
        };
        match client.get::<CrlResponse>(&addr, paths::CRL).await {
            Ok((
                _,
                CrlResponse {
                    crl_pem: Some(pem), ..
                },
            )) => {
                if let Some((number, pem)) = self.best_crl(state, [pem]) {
                    match self.install_crl(state, &pem, number) {
                        Ok(()) => report.crl_installed = Some(number),
                        Err(e) => report
                            .errors
                            .push(format!("revocation list from {addr}: {e}")),
                    }
                }
            }
            Ok(_) => {}
            Err(e) => report
                .errors
                .push(format!("revocation list from {addr}: {e}")),
        }
    }

    fn reload_tls(&self, state: &MeshState) {
        match load_tls(&self.paths, state, &self.policy) {
            Ok(tls) => {
                self.tls.send_replace(tls);
            }
            Err(e) => tracing::warn!(error = %e, "reloading TLS material"),
        }
    }

    async fn discover(
        &self,
        state: &mut MeshState,
        registry_hints: &[PeerHint],
        now: i64,
        report: &mut PassReport,
    ) -> Vec<Hello> {
        let leads = std::mem::take(&mut *self.leads.lock().await);
        let mut targets: BTreeMap<String, NodeId> = BTreeMap::new();
        for hint in state
            .peers
            .iter()
            .chain(state.bootstrap.iter())
            .chain(registry_hints.iter())
            .chain(leads.iter())
        {
            if hint.node_id == state.node_id || state.is_revoked(hint.node_id) {
                continue;
            }
            if let Some(addr) = &hint.endpoints.peer
                && targets.len() < MAX_DIAL
            {
                targets.entry(addr.clone()).or_insert(hint.node_id);
            }
        }
        let Ok(client) = self.client() else {
            report.errors.push("no peer client".into());
            return Vec::new();
        };
        let answers: Vec<_> = futures::stream::iter(targets)
            .map(|(addr, expected)| {
                let client = client.clone();
                async move {
                    let answer = client.get::<Hello>(&addr, paths::HELLO).await;
                    (addr, expected, answer)
                }
            })
            .buffer_unordered(DIAL_CONCURRENCY)
            .collect()
            .await;
        let mut hellos = Vec::new();
        let mut new_leads = Vec::new();
        for (addr, expected, answer) in answers {
            let (identity, hello) = match answer {
                Ok((Some(identity), hello)) => (identity, hello),
                Ok((None, _)) => continue,
                Err(e) => {
                    tracing::debug!(%addr, error = %e, "peer unreachable");
                    continue;
                }
            };
            // The peer's claims must match its certificate.
            if check_version(hello.protocol).is_err()
                || hello.node_id != identity.node_id
                || hello.cluster_id != state.cluster_id
                || state.is_revoked(identity.node_id)
            {
                continue;
            }
            if expected != identity.node_id {
                tracing::info!(%addr, expected = %expected, found = %identity.node_id, "an address now belongs to another member");
            }
            state.remember_peer(PeerHint {
                node_id: identity.node_id,
                name: hello.name.clone(),
                role: hello.role,
                endpoints: hello.endpoints.clone(),
                region: hello.region.clone(),
                zone: hello.zone.clone(),
                verified_at_ms: now,
                authority: hello.authority,
            });
            report.verified_peers.push(identity.node_id);
            // Second-hand hints are dialed (and verified) next pass, never trusted as is.
            new_leads.extend(
                hello
                    .peers
                    .iter()
                    .take(crate::protocol::MAX_HELLO_PEERS)
                    .cloned(),
            );
            hellos.push(hello);
        }
        new_leads.retain(|h| h.node_id != state.node_id && !state.is_revoked(h.node_id));
        new_leads.truncate(MAX_DIAL);
        *self.leads.lock().await = new_leads;
        hellos
    }

    fn renewal_due(&self, state: &MeshState, now_ms: i64) -> bool {
        let c = &state.certificate;
        let lifetime = c.not_after - c.not_before;
        if lifetime > 0
            && now_ms / 1000 >= c.not_before + lifetime * self.cfg.renew_at_percent / 100
        {
            return true;
        }
        // The advertised addresses changed: the certificate must name the new ones.
        let Ok((ips, names)) = sans_for(&state.endpoints) else {
            return false;
        };
        let current = std::fs::read_to_string(self.paths.node_cert(state.credential_generation))
            .ok()
            .and_then(|pem| CertificateDer::from_pem_slice(pem.as_bytes()).ok())
            .and_then(|der| inspect(&der).ok());
        current.is_some_and(|info| {
            let mut have_ips = info.ip_addresses.clone();
            have_ips.sort();
            let mut have_names = info.dns_names.clone();
            have_names.sort();
            have_ips != ips || have_names != names
        })
    }

    async fn renew(&self, state: &mut MeshState, hellos: &[Hello], now: i64) -> Result<(), String> {
        let key = NodeKey::generate().map_err(|e| e.to_string())?;
        let request = RenewRequest {
            protocol: PROTOCOL_VERSION,
            public_key: STANDARD.encode(key.spki_der()),
            endpoints: state.endpoints.clone(),
        };
        let response = match &self.authority {
            Some(authority) => authority
                .renew(state.node_id, &request, now)
                .await
                .map_err(|e| e.to_string())?,
            None => {
                let client = self.client().map_err(|e| e.to_string())?;
                let mut last = "no authority is reachable".to_string();
                let mut answer = None;
                for addr in hellos
                    .iter()
                    .filter(|h| h.authority)
                    .filter_map(|h| h.endpoints.peer.clone())
                {
                    match client
                        .post::<_, RenewResponse>(&addr, paths::RENEW, &request)
                        .await
                    {
                        Ok((_, response)) => {
                            answer = Some(response);
                            break;
                        }
                        Err(e) => last = e.to_string(),
                    }
                }
                answer.ok_or(last)?
            }
        };
        // The new certificate names this node and mesh, for this node's key, under our CA.
        let leaf = CertificateDer::from_pem_slice(response.issued.certificate_pem.as_bytes())
            .map_err(|e| e.to_string())?;
        let info = inspect(&leaf).map_err(|e| e.to_string())?;
        if identity_uri::parse(&info.uris) != Some((state.node_id.as_uuid(), state.cluster_id)) {
            return Err("the renewed certificate names another node".into());
        }
        if spki(&leaf).map_err(|e| e.to_string())? != key.spki_der() {
            return Err("the renewed certificate is not for this node's key".into());
        }
        let tls = self.tls.borrow().clone();
        let crl = std::fs::read_to_string(self.paths.crl()).ok();
        verify_node_certificate(&self.policy, &tls_roots(&tls), &leaf, crl.as_deref())?;
        let generation = response
            .issued
            .credential_generation
            .max(state.credential_generation + 1);
        write_credentials(
            &self.paths,
            generation,
            &response.issued.certificate_pem,
            key.key_pem(),
        )
        .map_err(|e| e.to_string())?;
        let previous = state.credential_generation;
        state.credential_generation = generation;
        state.certificate =
            certificate_state(&response.issued.certificate_pem).map_err(|e| e.to_string())?;
        // Saved at once: until then `state.json` names the previous generation.
        state.updated_at_ms = now;
        state.save(&self.paths).map_err(|e| e.to_string())?;
        self.reload_tls(state);
        // Keep the previous generation and any a configuration still names (the running
        // agent's, the last good one's); remove older ones.
        let existing = self.credential_generations();
        let configs = [self.running_config(), self.manager.last_good()];
        let in_use = existing.iter().copied().filter(|g| {
            let cert = self.paths.node_cert(*g).display().to_string();
            configs.iter().flatten().any(|c| c.contains(&cert))
        });
        let keep_from = in_use.chain([previous]).min().unwrap_or(previous);
        for old in stale_generations(&existing, keep_from) {
            let _ = std::fs::remove_dir_all(self.paths.credential_dir(old));
        }
        tracing::info!(generation, "renewed this node's certificate");
        Ok(())
    }

    /// The credential generations on disk.
    fn credential_generations(&self) -> Vec<u64> {
        let Ok(entries) = std::fs::read_dir(self.paths.tls_dir()) else {
            return Vec::new();
        };
        let mut found: Vec<u64> = entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str()?.strip_prefix("gen-")?.parse().ok())
            .collect();
        found.sort_unstable();
        found
    }
}

/// The generations to remove: those below `keep_from`.
fn stale_generations(existing: &[u64], keep_from: u64) -> Vec<u64> {
    existing
        .iter()
        .copied()
        .filter(|g| *g < keep_from)
        .collect()
}

fn tls_roots(tls: &PeerTls) -> Vec<CertificateDer<'static>> {
    tls.roots().to_vec()
}

/// Registry members (full, with endpoints) as hints, other than this node.
fn registry_hints(
    state: &MeshState,
    members: Option<&[MemberRecord]>,
    endpoints: Option<&[EndpointRecord]>,
) -> Vec<PeerHint> {
    let (Some(members), Some(endpoints)) = (members, endpoints) else {
        return Vec::new();
    };
    let by_id: BTreeMap<NodeId, &MemberRecord> = members.iter().map(|m| (m.node_id, m)).collect();
    endpoints
        .iter()
        .filter(|e| e.node_id != state.node_id && !state.is_revoked(e.node_id))
        .filter_map(|e| {
            let member = by_id.get(&e.node_id)?;
            Some(PeerHint {
                node_id: e.node_id,
                name: member.name.clone(),
                role: member.role,
                endpoints: serde_json::from_str::<Endpoints>(&e.endpoints_json).ok()?,
                region: e.region.clone(),
                zone: (!e.zone.is_empty()).then(|| e.zone.clone()),
                verified_at_ms: 0,
                authority: false,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn stale_generations_never_include_the_previous_or_newer_ones() {
        // A renewal response was lost, so the authority's next one jumped from 3 to 5.
        assert_eq!(stale_generations(&[1, 2, 3, 5], 3), vec![1, 2]);
        assert_eq!(stale_generations(&[3, 4], 3), Vec::<u64>::new());
        assert_eq!(stale_generations(&[], 1), Vec::<u64>::new());
    }

    #[test]
    fn the_authorizer_refuses_revoked_and_unenrolled_identities() {
        let (member, stranger, revoked) = (
            NodeId::from_uuid(Uuid::from_u128(1)),
            NodeId::from_uuid(Uuid::from_u128(2)),
            NodeId::from_uuid(Uuid::from_u128(3)),
        );
        let authorizer = RevocationAuthorizer {
            revoked: Arc::new(RwLock::new([revoked].into_iter().collect())),
            members: Arc::new(RwLock::new(None)),
        };
        // Before the registry has been read, only revocations decide.
        assert!(authorizer.authorized(member) && authorizer.authorized(stranger));
        assert!(!authorizer.authorized(revoked));
        *authorizer.members.write().unwrap() = Some([member, revoked].into_iter().collect());
        assert!(authorizer.authorized(member));
        assert!(
            !authorizer.authorized(stranger),
            "an identity no authority enrolled"
        );
        assert!(!authorizer.authorized(revoked));
    }
}
