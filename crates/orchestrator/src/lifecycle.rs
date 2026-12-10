//! The two commands an operator runs on a full node: `init` creates a mesh here; `join`
//! enrolls this node with a package. Both are idempotent, write `state.json` last (so an
//! interrupted run leaves nothing half-initialized behind it), and leave everything else to
//! the controller: provisioning Corrosion, bootstrap peers, registry rows.

use crate::authority::{
    Authority, AuthorityBundle, AuthorityError, AuthoritySettings, NoRegistry, sans_for,
};
use crate::package::Package;
use crate::protocol::{
    EnrollRequest, EnrollResponse, PROTOCOL_VERSION, PackageRequest, PackageResponse, paths,
};
use crate::state::{
    CertificateState, Endpoints, MeshPaths, MeshState, STATE_VERSION, StateError, write_atomic,
};
use crate::transport::{AllowAll, PeerClient, PeerTls, TransportError};
use crate::{MemberRole, identity_uri};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use meshuptime_domain::ids::NodeId;
use meshuptime_pqtls::certinfo::{inspect, spki};
use meshuptime_pqtls::gate::{verify_crl, verify_node_certificate};
use meshuptime_pqtls::pki::{CertificateAuthority, Identity, NodeKey};
use meshuptime_pqtls::policy::TransportPolicy;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use secrecy::SecretString;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error("this node already belongs to mesh {0}; it cannot initialize or join another")]
    OtherMesh(Uuid),
    #[error("this data directory belongs to node {found}, not {expected}")]
    OtherNode { found: NodeId, expected: NodeId },
    #[error("the enrollment package expired")]
    Expired,
    #[error("the enrollment package is for node {0}, not this one")]
    WrongNode(NodeId),
    #[error("no enrollment endpoint accepted this node: {0}")]
    Unreachable(String),
    /// An authority refused the enrollment: its problem `code` and `message`.
    #[error("enrollment refused: {code}: {message}")]
    Refused { code: String, message: String },
    #[error("the enrollment answer is not trustworthy: {0}")]
    Untrusted(String),
    #[error(transparent)]
    Authority(#[from] AuthorityError),
    #[error(transparent)]
    State(#[from] StateError),
    #[error("{0}")]
    Io(String),
}

impl LifecycleError {
    /// The package itself is used up: it expired, or an authority refused it as unknown,
    /// expired or already used (one answer for all three, so the endpoint is no oracle). Any
    /// other failure says something about this node, the mesh or the answer.
    pub fn is_spent_package(&self) -> bool {
        match self {
            LifecycleError::Expired => true,
            LifecycleError::Refused { code, .. } => {
                code == AuthorityError::EnrollmentInvalid.code()
            }
            _ => false,
        }
    }
}

/// Who this node is and where it can be reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeSpec {
    pub node_id: NodeId,
    pub name: String,
    pub region: String,
    pub zone: Option<String>,
    pub endpoints: Endpoints,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Created(MeshState),
    /// Nothing to do: this node already belongs to this mesh.
    Unchanged(MeshState),
    /// A package bound to this node gave it new credentials (its certificate had expired, or
    /// its credentials were lost); its identity and what it learned are kept.
    Reenrolled(MeshState),
}

/// A member needs new credentials when its certificate has expired, or its current
/// certificate or key is missing or unreadable. Otherwise a package bound to it changes
/// nothing (so `serve --join` can run on every restart).
pub fn needs_reenrollment(paths: &MeshPaths, state: &MeshState, now_ms: i64) -> bool {
    let expired = state.certificate.not_after.saturating_mul(1000) <= now_ms;
    let generation = state.credential_generation;
    let usable =
        Identity::from_files(&paths.node_cert(generation), &paths.node_key(generation)).is_ok();
    expired || !usable
}

fn io(path: &std::path::Path, e: impl std::fmt::Display) -> LifecycleError {
    LifecycleError::Io(format!("{}: {e}", path.display()))
}

/// The certificate state recorded for a PEM certificate.
pub fn certificate_state(certificate_pem: &str) -> Result<CertificateState, LifecycleError> {
    let der = CertificateDer::from_pem_slice(certificate_pem.as_bytes())
        .map_err(|e| LifecycleError::Untrusted(e.to_string()))?;
    let info = inspect(&der).map_err(|e| LifecycleError::Untrusted(e.to_string()))?;
    Ok(CertificateState {
        serial_hex: hex::encode(&info.serial),
        not_before: info.not_before,
        not_after: info.not_after,
    })
}

/// Writes one credential generation: the certificate and its private key (mode 0600).
pub fn write_credentials(
    paths: &MeshPaths,
    generation: u64,
    certificate_pem: &str,
    key_pem: &str,
) -> Result<(), LifecycleError> {
    let (cert, key) = (paths.node_cert(generation), paths.node_key(generation));
    write_atomic(&key, key_pem.as_bytes(), 0o600).map_err(|e| io(&key, e))?;
    write_atomic(&cert, certificate_pem.as_bytes(), 0o644).map_err(|e| io(&cert, e))
}

/// Creates a mesh with this node as its first member and certificate authority.
pub fn init(
    paths: &MeshPaths,
    node: &NodeSpec,
    settings: AuthoritySettings,
    now_ms: i64,
) -> Result<Outcome, LifecycleError> {
    init_inner(paths, node, None, settings, now_ms)
}

/// Like [`init`], but the mesh is the one `bundle` names and its CA is the bundle's: a node
/// that lost its volume rebuilds the same mesh instead of minting a different one.
pub fn init_with_authority(
    paths: &MeshPaths,
    node: &NodeSpec,
    bundle: &AuthorityBundle,
    settings: AuthoritySettings,
    now_ms: i64,
) -> Result<Outcome, LifecycleError> {
    init_inner(paths, node, Some(bundle), settings, now_ms)
}

/// The body of both: `supplied` is the authority to use, or `None` for a new mesh.
fn init_inner(
    paths: &MeshPaths,
    node: &NodeSpec,
    supplied: Option<&AuthorityBundle>,
    settings: AuthoritySettings,
    now_ms: i64,
) -> Result<Outcome, LifecycleError> {
    if let Some(state) = MeshState::load(paths)? {
        if let Some(bundle) = supplied
            && state.cluster_id != bundle.cluster_id
        {
            return Err(LifecycleError::OtherMesh(state.cluster_id));
        }
        if state.node_id != node.node_id {
            return Err(LifecycleError::OtherNode {
                found: state.node_id,
                expected: node.node_id,
            });
        }
        return Ok(Outcome::Unchanged(state));
    }
    sans_for(&node.endpoints)?;
    let (cluster_id, ca) = match supplied {
        Some(bundle) => (
            bundle.cluster_id,
            CertificateAuthority::load(&bundle.ca_cert_pem, &bundle.ca_key_pem)
                .map_err(AuthorityError::from)?,
        ),
        None => {
            let cluster_id = Uuid::now_v7();
            (cluster_id, Authority::generate_ca(cluster_id)?)
        }
    };
    let authority = Authority::new(ca, cluster_id, node.node_id, Arc::new(NoRegistry), settings);
    let key = NodeKey::generate().map_err(AuthorityError::from)?;
    let issued = authority.issue_own(
        &node.name,
        &STANDARD.encode(key.spki_der()),
        &node.endpoints,
        now_ms,
    )?;
    authority.save(paths)?;
    let ca = paths.ca_bundle();
    write_atomic(&ca, authority.ca_pem().as_bytes(), 0o644).map_err(|e| io(&ca, e))?;
    write_credentials(paths, 1, &issued.pem, key.key_pem())?;
    let state = MeshState {
        version: STATE_VERSION,
        cluster_id,
        node_id: node.node_id,
        name: node.name.clone(),
        role: MemberRole::Full,
        region: node.region.clone(),
        policy_version: settings.policy_version,
        credential_generation: 1,
        authority: true,
        endpoints: node.endpoints.clone(),
        bootstrap: Vec::new(),
        peers: Vec::new(),
        revoked: BTreeSet::new(),
        certificate: certificate_state(&issued.pem)?,
        crl_number: None,
        corrosion_config_sha256: None,
        updated_at_ms: now_ms,
    };
    // Before the state, which is written last: a run interrupted in between created nothing,
    // and the next `init` writes the marker again.
    let marker = paths.founder_marker();
    let provenance = if supplied.is_none() {
        "new-authority\n"
    } else {
        ""
    };
    write_atomic(
        &marker,
        format!("{cluster_id}\n{provenance}").as_bytes(),
        0o644,
    )
    .map_err(|e| io(&marker, e))?;
    state.save(paths)?;
    Ok(Outcome::Created(state))
}

/// Enrolls this node with `package`: generates its key, asks an enrollment endpoint for a
/// certificate, checks the answer against the package's CA, and records the credentials and
/// the bootstrap peers it was given.
/// How long `join` keeps trying while every authority it can reach is briefly unavailable
/// (its storage restarting, for example).
pub const JOIN_RETRY_WINDOW: Duration = Duration::from_secs(60);

pub async fn join(
    paths: &MeshPaths,
    package: &Package,
    node: &NodeSpec,
    timeout: Duration,
    now_ms: i64,
) -> Result<Outcome, LifecycleError> {
    join_with(paths, package, node, timeout, now_ms, JOIN_RETRY_WINDOW).await
}

/// About how long `join` holds a spent-token refusal while an endpoint whose answer was
/// unknown may still answer. It is checked between rounds (see [`join_with`]).
pub const SPENT_REFUSAL_HOLD: Duration = Duration::from_secs(30);

/// `join`, retrying the package's endpoints for up to `retry_window` while every failure is
/// transient (unreachable, no authority, or an authority whose storage is unavailable). An
/// authority's other refusals are final, with one exception.
///
/// An endpoint whose answer is unknown may have consumed the token. That endpoint answered
/// `unavailable`, or took the whole request and gave no answer in time; a connect or TLS
/// failure doesn't count, since the request never left. It is tried first in later rounds.
/// Meanwhile another endpoint's spent-token refusal is held for about [`SPENT_REFUSAL_HOLD`]
/// from the first one held, and never past `retry_window`. Both are checked between rounds: a
/// round already in progress finishes first, each request bounded by `timeout`. Then the
/// refusal is returned as is. Refusals from the unknown endpoint itself stay final.
pub async fn join_with(
    paths: &MeshPaths,
    package: &Package,
    node: &NodeSpec,
    timeout: Duration,
    now_ms: i64,
    retry_window: Duration,
) -> Result<Outcome, LifecycleError> {
    join_holding(
        paths,
        package,
        node,
        timeout,
        now_ms,
        retry_window,
        SPENT_REFUSAL_HOLD,
    )
    .await
}

async fn join_holding(
    paths: &MeshPaths,
    package: &Package,
    node: &NodeSpec,
    timeout: Duration,
    now_ms: i64,
    retry_window: Duration,
    hold: Duration,
) -> Result<Outcome, LifecycleError> {
    let existing = match MeshState::load(paths)? {
        Some(state) => {
            if state.cluster_id != package.cluster_id {
                return Err(LifecycleError::OtherMesh(state.cluster_id));
            }
            // A package bound to this node re-enrolls it when its credentials no longer work
            // (an expired certificate cannot be renewed over mutual TLS). Any other package, or
            // working credentials, leave a member as it is.
            if package.node_id != Some(state.node_id) || !needs_reenrollment(paths, &state, now_ms)
            {
                return Ok(Outcome::Unchanged(state));
            }
            if node.node_id != state.node_id {
                return Err(LifecycleError::OtherNode {
                    found: state.node_id,
                    expected: node.node_id,
                });
            }
            Some(state)
        }
        None => None,
    };
    if package.is_expired(now_ms) {
        return Err(LifecycleError::Expired);
    }
    if let Some(bound) = package.node_id
        && bound != node.node_id
    {
        return Err(LifecycleError::WrongNode(bound));
    }
    let roots: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(package.ca_pem.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|e| LifecycleError::Untrusted(format!("the package's CA: {e}")))?;
    if roots.is_empty() {
        return Err(LifecycleError::Untrusted("the package has no CA".into()));
    }
    let policy = TransportPolicy::approved();
    let client = enrollment_client(roots.clone(), package.cluster_id, timeout)
        .map_err(|e| LifecycleError::Io(e.to_string()))?;
    let key = NodeKey::generate().map_err(AuthorityError::from)?;
    let request = EnrollRequest {
        protocol: PROTOCOL_VERSION,
        enrollment_id: package.enrollment_id,
        token: package.token.clone(),
        node_id: node.node_id,
        public_key: STANDARD.encode(key.spki_der()),
        name: package.name.clone(),
        region: node.region.clone(),
        zone: node.zone.clone(),
        endpoints: node.endpoints.clone(),
        policy_version: package.policy_version,
    };
    let deadline = tokio::time::Instant::now() + retry_window;
    let mut pause = Duration::from_millis(500);
    // Endpoints whose answer is unknown, and a spent-token refusal held (since when) while
    // they can still be retried.
    let mut unknown: Vec<&String> = Vec::new();
    let mut held: Option<(LifecycleError, tokio::time::Instant)> = None;
    let response = loop {
        let mut failures = Vec::new();
        let mut answer = None;
        let order: Vec<&String> = unknown
            .iter()
            .copied()
            .chain(package.endpoints.iter().filter(|e| !unknown.contains(e)))
            .collect();
        for endpoint in order {
            match client
                .post::<_, EnrollResponse>(endpoint, paths::ENROLL, &request)
                .await
            {
                Ok((_, response)) => {
                    answer = Some(response);
                    break;
                }
                // An authority's refusal is final: retrying elsewhere would not change it.
                // "No authority here" and "the authority's storage is unavailable" are not, and
                // a spent token waits for an endpoint whose answer is unknown.
                Err(TransportError::Problem { code, message, .. })
                    if code != "no-authority" && code != "unavailable" =>
                {
                    let refused = LifecycleError::Refused { code, message };
                    if refused.is_spent_package()
                        && !unknown.is_empty()
                        && !unknown.contains(&endpoint)
                    {
                        failures.push(refused.to_string());
                        let since = held.take().map_or_else(tokio::time::Instant::now, |h| h.1);
                        held = Some((refused, since));
                    } else {
                        return Err(refused);
                    }
                }
                Err(e) => {
                    // A connect or handshake failure doesn't count: the request never left.
                    let answer_unknown = match &e {
                        TransportError::Problem { code, .. } => code == "unavailable",
                        TransportError::NoAnswer { .. } => true,
                        _ => false,
                    };
                    if answer_unknown && !unknown.contains(&endpoint) {
                        unknown.push(endpoint);
                    }
                    failures.push(e.to_string());
                }
            }
        }
        if let Some(response) = answer {
            break response;
        }
        let now = tokio::time::Instant::now();
        let hold_ends = held.as_ref().map(|(_, since)| *since + hold);
        if now >= deadline || hold_ends.is_some_and(|end| now >= end) {
            return Err(held.map_or_else(
                || LifecycleError::Unreachable(failures.join("; ")),
                |(refused, _)| refused,
            ));
        }
        let wake = hold_ends.map_or(deadline, |end| end.min(deadline));
        tokio::time::sleep(pause.min(wake - now)).await;
        pause = (pause * 2).min(Duration::from_secs(5));
    };
    check_response(&policy, &roots, package, node, &key, &response)?;

    let ca = paths.ca_bundle();
    write_atomic(&ca, package.ca_pem.as_bytes(), 0o644).map_err(|e| io(&ca, e))?;
    // A fresh generation directory, never one a previous enrollment wrote.
    let generation = match &existing {
        Some(state) => response
            .issued
            .credential_generation
            .max(state.credential_generation + 1),
        None => response.issued.credential_generation,
    };
    write_credentials(
        paths,
        generation,
        &response.issued.certificate_pem,
        key.key_pem(),
    )?;
    // The list's number is read from the signed list (check_response verified it); a list
    // older than the one installed is not installed.
    let installed = existing.as_ref().and_then(|s| s.crl_number);
    let crl_number = match &response.issued.crl_pem {
        Some(crl) => {
            let contents = verify_crl(&policy, &roots, crl).map_err(LifecycleError::Untrusted)?;
            if installed < Some(contents.number) {
                let path = paths.crl();
                write_atomic(&path, crl.as_bytes(), 0o644).map_err(|e| io(&path, e))?;
                Some(contents.number)
            } else {
                installed
            }
        }
        None => installed,
    };
    let mut state = MeshState {
        version: STATE_VERSION,
        cluster_id: package.cluster_id,
        node_id: node.node_id,
        name: response.name.clone(),
        role: response.role,
        region: node.region.clone(),
        policy_version: response.policy_version,
        credential_generation: generation,
        authority: false,
        endpoints: node.endpoints.clone(),
        bootstrap: response.bootstrap.clone(),
        peers: Vec::new(),
        revoked: BTreeSet::new(),
        certificate: certificate_state(&response.issued.certificate_pem)?,
        crl_number,
        corrosion_config_sha256: None,
        updated_at_ms: now_ms,
    };
    let Some(previous) = existing else {
        // A joined node did not found its mesh: a marker here is left by an `init` that never
        // saved its state.
        let marker = paths.founder_marker();
        match std::fs::remove_file(&marker) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(&marker, e)),
        }
        state.save(paths)?;
        return Ok(Outcome::Created(state));
    };
    // What the node learned as a member stays: revocations, peers, and its authority role.
    state.authority = previous.authority;
    state.peers = previous.peers;
    state.revoked = previous.revoked;
    if state.bootstrap.is_empty() {
        state.bootstrap = previous.bootstrap;
    }
    state.corrosion_config_sha256 = previous.corrosion_config_sha256;
    state.save(paths)?;
    Ok(Outcome::Reenrolled(state))
}

/// A client for enrollment listeners, for a node without a certificate: server authentication
/// only, trusting `roots` alone, and only a server of mesh `cluster_id`. The TLS name checked
/// is the host of the address dialled (a DNS name or an IP address).
fn enrollment_client(
    roots: Vec<CertificateDer<'static>>,
    cluster_id: Uuid,
    timeout: Duration,
) -> Result<PeerClient, TransportError> {
    PeerClient::new(
        PeerTls::new(TransportPolicy::approved(), roots, vec![], None, cluster_id),
        Arc::new(AllowAll),
        timeout,
    )
}

/// Asks the enrollment listener at `sponsor` (`host:port`) for a full-member package bound to
/// `node_id`, presenting the join token. The sponsor must prove a certificate from `ca_pem`
/// for mesh `cluster_id` naming its host, so neither the token nor the package crosses an
/// unverified hop.
///
/// Errors are the transport's, so a caller can tell an answer ([`TransportError::Problem`],
/// or [`TransportError::Decode`] for an unusable package) from no answer at all.
pub async fn request_package(
    sponsor: &str,
    ca_pem: &str,
    cluster_id: Uuid,
    name: &str,
    node_id: NodeId,
    join_token: &SecretString,
    timeout: Duration,
) -> Result<Package, TransportError> {
    let roots: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(ca_pem.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|e| TransportError::Config(format!("the CA: {e}")))?;
    if roots.is_empty() {
        return Err(TransportError::Config("no CA certificate".into()));
    }
    let request = PackageRequest {
        protocol: PROTOCOL_VERSION,
        name: name.to_string(),
        node_id,
    };
    let (_, response): (_, PackageResponse) = enrollment_client(roots, cluster_id, timeout)?
        .post_with_bearer(sponsor, paths::PACKAGES, &request, join_token)
        .await?;
    let unusable = |message: String| TransportError::Decode {
        addr: sponsor.to_string(),
        message,
    };
    let package = Package::decode(&response.package).map_err(|e| unusable(e.to_string()))?;
    if package.cluster_id != cluster_id || package.node_id != Some(node_id) {
        return Err(unusable(format!(
            "the package is for node {:?} of mesh {}, not node {node_id} of mesh {cluster_id}",
            package.node_id, package.cluster_id
        )));
    }
    Ok(package)
}

/// The answer names this node and this mesh, certifies this node's own key, and chains to the
/// package's CA (passing the revocation list that came with it).
fn check_response(
    policy: &TransportPolicy,
    roots: &[CertificateDer<'static>],
    package: &Package,
    node: &NodeSpec,
    key: &NodeKey,
    response: &EnrollResponse,
) -> Result<(), LifecycleError> {
    let untrusted = LifecycleError::Untrusted;
    if response.cluster_id != package.cluster_id || response.node_id != node.node_id {
        return Err(untrusted("it names another node or mesh".into()));
    }
    let answered_roots: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(response.issued.ca_pem.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|e| untrusted(e.to_string()))?;
    if answered_roots.iter().any(|r| !roots.contains(r)) {
        return Err(untrusted("it carries a CA the package does not".into()));
    }
    let leaf = CertificateDer::from_pem_slice(response.issued.certificate_pem.as_bytes())
        .map_err(|e| untrusted(e.to_string()))?;
    let info = inspect(&leaf).map_err(|e| untrusted(e.to_string()))?;
    if identity_uri::parse(&info.uris) != Some((node.node_id.as_uuid(), package.cluster_id)) {
        return Err(untrusted("the certificate does not name this node".into()));
    }
    if spki(&leaf).map_err(|e| untrusted(e.to_string()))? != key.spki_der() {
        return Err(untrusted(
            "the certificate is not for this node's key".into(),
        ));
    }
    verify_node_certificate(policy, roots, &leaf, response.issued.crl_pem.as_deref())
        .map_err(untrusted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authority::create_enrollment;
    use crate::peer_service::PeerService;
    use crate::transport::Listener;
    use crate::transport::tests::start;
    use meshuptime_domain::membership::EnrollmentUse;
    use meshuptime_domain::time::TimestampMs;
    use meshuptime_storage::memory::MemoryStore;
    use meshuptime_storage::{MeshRegistry, MeshWrite};

    fn now() -> i64 {
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
    }

    fn spec(name: &str) -> NodeSpec {
        NodeSpec {
            node_id: NodeId::from_uuid(Uuid::now_v7()),
            name: name.into(),
            region: "local".into(),
            zone: None,
            endpoints: Endpoints {
                peer: Some("127.0.0.1:1".into()),
                enroll: Some("127.0.0.1:1".into()),
                gossip: Some("127.0.0.1:8787".parse().unwrap()),
                api: None,
            },
        }
    }

    fn supplied_bundle() -> crate::authority::AuthorityBundle {
        let cluster_id = Uuid::now_v7();
        let ca = Authority::generate_ca(cluster_id).unwrap();
        crate::authority::AuthorityBundle {
            version: 1,
            cluster_id,
            ca_cert_pem: ca.certificate_pem(),
            ca_key_pem: ca.key_pem(),
        }
    }

    #[test]
    fn init_with_authority_uses_the_bundles_cluster_and_ca() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let node = spec("a");
        let bundle = supplied_bundle();
        let Outcome::Created(state) =
            init_with_authority(&paths, &node, &bundle, AuthoritySettings::default(), now())
                .unwrap()
        else {
            panic!("expected a new mesh");
        };
        assert_eq!(state.cluster_id, bundle.cluster_id);
        assert!(state.authority);
        assert_eq!(
            std::fs::read_to_string(paths.ca_bundle()).unwrap(),
            bundle.ca_cert_pem
        );
        assert!(matches!(
            init_with_authority(&paths, &node, &bundle, AuthoritySettings::default(), now())
                .unwrap(),
            Outcome::Unchanged(_)
        ));
    }

    #[test]
    fn init_writes_founder_marker() {
        // A new mesh, minted or from a bundle: this node founded it.
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        assert_eq!(paths.founder_marker(), dir.path().join("mesh/founder"));
        assert!(!paths.founder_marker().exists());
        let created = init(&paths, &spec("a"), AuthoritySettings::default(), now()).unwrap();
        assert!(matches!(created, Outcome::Created(_)));
        assert!(paths.founder_marker().exists());
        assert!(paths.founded_new_authority());
        let rebuilt = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(rebuilt.path());
        let created = init_with_authority(
            &paths,
            &spec("a"),
            &supplied_bundle(),
            AuthoritySettings::default(),
            now(),
        )
        .unwrap();
        assert!(matches!(created, Outcome::Created(_)));
        assert!(paths.founder_marker().exists());
        assert!(!paths.founded_new_authority());
    }

    #[test]
    fn init_with_authority_refuses_another_meshs_state() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let node = spec("a");
        let first = supplied_bundle();
        init_with_authority(&paths, &node, &first, AuthoritySettings::default(), now()).unwrap();
        let other = supplied_bundle();
        let err = init_with_authority(&paths, &node, &other, AuthoritySettings::default(), now())
            .unwrap_err();
        assert!(matches!(err, LifecycleError::OtherMesh(_)), "{err}");
    }

    #[test]
    fn init_creates_an_authority_and_credentials_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let node = spec("a");
        let Outcome::Created(state) =
            init(&paths, &node, AuthoritySettings::default(), now()).unwrap()
        else {
            panic!("not created");
        };
        assert!(state.authority);
        assert_eq!(state.credential_generation, 1);
        assert!(paths.authority_key().exists() && paths.node_key(1).exists());
        use std::os::unix::fs::PermissionsExt as _;
        for private in [paths.authority_key(), paths.node_key(1)] {
            assert_eq!(
                std::fs::metadata(&private).unwrap().permissions().mode() & 0o777,
                0o600,
                "{}",
                private.display()
            );
        }
        // The certificate names this node and cluster and chains to the new CA.
        let cert = std::fs::read_to_string(paths.node_cert(1)).unwrap();
        let identity =
            Identity::from_pem(&cert, &std::fs::read_to_string(paths.node_key(1)).unwrap())
                .unwrap();
        let roots: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(paths.ca_bundle())
            .unwrap()
            .map(Result::unwrap)
            .collect();
        verify_node_certificate(
            &TransportPolicy::approved(),
            &roots,
            &identity.chain()[0],
            None,
        )
        .unwrap();
        // Again: nothing changes.
        assert_eq!(
            init(&paths, &node, AuthoritySettings::default(), now()).unwrap(),
            Outcome::Unchanged(state.clone())
        );
        assert!(matches!(
            init(
                &paths,
                &spec("someone-else"),
                AuthoritySettings::default(),
                now()
            ),
            Err(LifecycleError::OtherNode { .. })
        ));
    }

    /// An initialized authority node serving enrollment over a memory registry.
    struct Served {
        _dir: tempfile::TempDir,
        state: MeshState,
        store: Arc<MemoryStore>,
        authority: Arc<Authority>,
        addr: String,
        stop: tokio_util::sync::CancellationToken,
    }

    async fn serve_enrollment() -> Served {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let Outcome::Created(state) =
            init(&paths, &spec("a"), AuthoritySettings::default(), now()).unwrap()
        else {
            panic!()
        };
        let store = Arc::new(MemoryStore::new());
        let authority = Arc::new(
            Authority::load(
                &paths,
                state.cluster_id,
                state.node_id,
                store.clone(),
                AuthoritySettings::default(),
            )
            .unwrap()
            .unwrap(),
        );
        let identity = Identity::from_files(&paths.node_cert(1), &paths.node_key(1)).unwrap();
        let roots: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(paths.ca_bundle())
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let svc = Arc::new(
            PeerService::new(
                Arc::new(tokio::sync::RwLock::new(state.clone())),
                Some(authority.clone()),
                store.clone(),
                Arc::new(|| None),
                "test".into(),
                Arc::new(|| true),
                Arc::new(now),
            )
            .with_join_token(&SecretString::from(JOIN_TOKEN), paths.ca_bundle()),
        );
        let tls = PeerTls::new(
            TransportPolicy::approved(),
            roots,
            vec![],
            Some(identity),
            state.cluster_id,
        );
        let (addr, stop) = start(
            tls,
            Listener::Enroll,
            svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;
        Served {
            _dir: dir,
            state,
            store,
            authority,
            addr,
            stop,
        }
    }

    /// Another authority of `served`'s mesh (the same CA) over `store`: its enrollment TLS and
    /// router, to serve.
    fn second_authority(served: &Served, store: Arc<dyn MeshRegistry>) -> (PeerTls, axum::Router) {
        let bundle = served.authority.bundle();
        let id = NodeId::from_uuid(Uuid::now_v7());
        let authority = Arc::new(Authority::new(
            CertificateAuthority::load(&bundle.ca_cert_pem, &bundle.ca_key_pem).unwrap(),
            served.state.cluster_id,
            id,
            store.clone(),
            AuthoritySettings::default(),
        ));
        let key = NodeKey::generate().unwrap();
        let issued = authority
            .issue_own(
                "y",
                &STANDARD.encode(key.spki_der()),
                &spec("y").endpoints,
                now(),
            )
            .unwrap();
        let identity = Identity::from_pem(&issued.pem, key.key_pem()).unwrap();
        let roots = vec![CertificateDer::from_pem_slice(authority.ca_pem().as_bytes()).unwrap()];
        let mut state = served.state.clone();
        state.node_id = id;
        state.name = "y".into();
        let svc = Arc::new(PeerService::new(
            Arc::new(tokio::sync::RwLock::new(state)),
            Some(authority),
            store,
            Arc::new(|| None),
            "test".into(),
            Arc::new(|| true),
            Arc::new(now),
        ));
        let tls = PeerTls::new(
            TransportPolicy::approved(),
            roots,
            vec![],
            Some(identity),
            served.state.cluster_id,
        );
        (tls, svc.enroll_router())
    }

    /// A package of `served`'s mesh, with `served` as its only endpoint so far.
    async fn package_of(served: &Served) -> Package {
        create_enrollment(
            &*served.store,
            served.state.cluster_id,
            &served.authority.ca_pem(),
            vec![served.addr.clone()],
            "b",
            MemberRole::Full,
            None,
            3_600_000,
            served.state.node_id,
            now(),
        )
        .await
        .unwrap()
    }

    /// A store holding `package`'s enrollment as replicated from `served`, and, with
    /// `used_by`, its consumption for that joiner too.
    async fn replica_of(
        served: &Served,
        package: &Package,
        used_by: Option<NodeId>,
    ) -> Arc<MemoryStore> {
        let replica = Arc::new(MemoryStore::new());
        let record = served
            .store
            .mesh_enrollment(package.enrollment_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut writes = vec![MeshWrite::InsertEnrollment(record)];
        if let Some(joiner) = used_by {
            writes.push(MeshWrite::InsertEnrollmentUse(EnrollmentUse {
                enrollment_id: package.enrollment_id,
                node_id: joiner,
                used_at: TimestampMs(now()),
                used_by: served.state.node_id,
            }));
        }
        replica.apply_mesh(&writes).await.unwrap();
        replica
    }

    /// A second authority Y that already holds `served`'s consumption of a new package for
    /// `joiner` (replicated), so it refuses the token as spent. The package lists `served`
    /// (X), then Y.
    async fn package_spent_at_a_second_authority(
        served: &Served,
        joiner: NodeId,
    ) -> (Package, String, tokio_util::sync::CancellationToken) {
        let mut package = package_of(served).await;
        let replica = replica_of(served, &package, Some(joiner)).await;
        let (tls, router) = second_authority(served, replica);
        let (y_addr, stop_y) = start(tls, Listener::Enroll, router, Arc::new(AllowAll)).await;
        package.endpoints.push(y_addr.clone());
        (package, y_addr, stop_y)
    }

    /// [`package_spent_at_a_second_authority`], where X will consume the package and then lose
    /// its storage before it answers.
    async fn two_authorities_and_a_lost_answer(
        served: &Served,
        joiner: NodeId,
    ) -> (Package, tokio_util::sync::CancellationToken) {
        let (package, _, stop_y) = package_spent_at_a_second_authority(served, joiner).await;
        served.store.fail_after_next_mesh_write(
            meshuptime_storage::StorageError::Unavailable("Unreachable".into()),
            false,
        );
        (package, stop_y)
    }

    #[tokio::test]
    async fn a_join_retries_the_authority_whose_answer_was_unknown_when_another_refuses() {
        let served = serve_enrollment().await;
        let b_node = spec("b");
        let (package, stop_y) = two_authorities_and_a_lost_answer(&served, b_node.node_id).await;
        let healer = {
            let store = served.store.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                store.set_failure(None);
            })
        };
        // `meshuptime join` and `serve --join`: the 60 s window.
        let b_dir = tempfile::tempdir().unwrap();
        let joined = join(
            &MeshPaths::new(b_dir.path()),
            &package,
            &b_node,
            Duration::from_secs(10),
            now(),
        )
        .await;
        healer.await.unwrap();
        assert!(
            matches!(joined, Ok(Outcome::Created(ref s)) if s.node_id == b_node.node_id),
            "{joined:?}"
        );
        assert_eq!(
            served
                .store
                .mesh_certificates(b_node.node_id)
                .await
                .unwrap()
                .len(),
            1
        );
        served.stop.cancel();
        stop_y.cancel();
    }

    #[tokio::test]
    async fn a_refusal_held_for_an_unknown_answer_is_final_when_the_window_ends() {
        let served = serve_enrollment().await;
        let b_node = spec("b");
        // X never comes back.
        let (package, stop_y) = two_authorities_and_a_lost_answer(&served, b_node.node_id).await;
        let window = Duration::from_secs(2);
        let started = std::time::Instant::now();
        let b_dir = tempfile::tempdir().unwrap();
        let joined = join_with(
            &MeshPaths::new(b_dir.path()),
            &package,
            &b_node,
            Duration::from_secs(10),
            now(),
            window,
        )
        .await;
        let elapsed = started.elapsed();
        // Y's refusal waited for X through the window, and no longer…
        assert!(elapsed >= window, "{elapsed:?}");
        assert!(elapsed < window + Duration::from_secs(2), "{elapsed:?}");
        // …then stands as the spent-package refusal that auto-join falls back from.
        let Err(refused) = joined else {
            panic!("{joined:?}")
        };
        assert!(
            matches!(refused, LifecycleError::Refused { ref code, .. } if code == "enrollment-invalid"),
            "{refused:?}"
        );
        assert!(refused.is_spent_package());
        served.stop.cancel();
        stop_y.cancel();
    }

    #[tokio::test]
    async fn a_held_refusal_is_final_after_the_hold_even_in_a_long_window() {
        assert_eq!(SPENT_REFUSAL_HOLD, Duration::from_secs(30));
        let served = serve_enrollment().await;
        let b_node = spec("b");
        // X never comes back; auto-join's window is long (the chart's is 240 s).
        let (package, stop_y) = two_authorities_and_a_lost_answer(&served, b_node.node_id).await;
        let hold = Duration::from_secs(2);
        let started = std::time::Instant::now();
        let b_dir = tempfile::tempdir().unwrap();
        let joined = tokio::time::timeout(
            Duration::from_secs(20),
            join_holding(
                &MeshPaths::new(b_dir.path()),
                &package,
                &b_node,
                Duration::from_secs(10),
                now(),
                Duration::from_secs(240),
                hold,
            ),
        )
        .await
        .expect("the refusal was held past the hold");
        let elapsed = started.elapsed();
        assert!(elapsed >= hold, "{elapsed:?}");
        let Err(refused) = joined else {
            panic!("{joined:?}")
        };
        assert!(
            matches!(refused, LifecycleError::Refused { ref code, .. } if code == "enrollment-invalid"),
            "{refused:?}"
        );
        assert!(refused.is_spent_package());
        served.stop.cancel();
        stop_y.cancel();
    }

    #[tokio::test]
    async fn an_endpoint_that_never_completes_tls_is_not_an_unknown_answer() {
        let served = serve_enrollment().await;
        let b_node = spec("b");
        // The first endpoint accepts TCP and never speaks (a stale address, say); the second
        // refuses the token as spent. Nothing could have consumed it at the first, so the
        // refusal is final at once.
        let (mut package, y_addr, stop_y) =
            package_spent_at_a_second_authority(&served, b_node.node_id).await;
        package.endpoints = vec![crate::transport::tests::blackhole().await, y_addr];
        let started = std::time::Instant::now();
        let b_dir = tempfile::tempdir().unwrap();
        let joined = join_with(
            &MeshPaths::new(b_dir.path()),
            &package,
            &b_node,
            Duration::from_secs(1),
            now(),
            Duration::from_secs(20),
        )
        .await;
        let elapsed = started.elapsed();
        assert!(
            matches!(joined, Err(LifecycleError::Refused { ref code, .. }) if code == "enrollment-invalid"),
            "{joined:?}"
        );
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        served.stop.cancel();
        stop_y.cancel();
    }

    /// A registry that loses the answer to its first consumption (the write commits, its
    /// outcome is reported unknown) and works normally afterwards.
    struct LosesTheFirstConsumptionsAnswer {
        inner: Arc<MemoryStore>,
        lost: std::sync::atomic::AtomicBool,
    }

    #[meshuptime_storage::async_trait]
    impl MeshRegistry for LosesTheFirstConsumptionsAnswer {
        async fn apply_mesh(
            &self,
            writes: &[MeshWrite],
        ) -> Result<meshuptime_storage::WriteReceipt, meshuptime_storage::StorageError> {
            let receipt = self.inner.apply_mesh(writes).await?;
            let consumes = writes
                .iter()
                .any(|w| matches!(w, MeshWrite::InsertEnrollmentUse(_)));
            if consumes && !self.lost.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Err(meshuptime_storage::StorageError::AmbiguousWrite(
                    "the answer was lost".into(),
                ));
            }
            Ok(receipt)
        }
        async fn mesh_members(
            &self,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::membership::MemberRecord>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_members().await
        }
        async fn mesh_certificates(
            &self,
            node: NodeId,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::membership::CertificateRecord>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_certificates(node).await
        }
        async fn mesh_revoked_certificates(
            &self,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::membership::CertificateRecord>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_revoked_certificates().await
        }
        async fn mesh_revocations(
            &self,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::membership::RevocationRecord>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_revocations().await
        }
        async fn mesh_crls(
            &self,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::membership::CrlRecord>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_crls().await
        }
        async fn mesh_enrollment(
            &self,
            id: Uuid,
        ) -> Result<
            Option<meshuptime_storage::Loaded<meshuptime_domain::membership::EnrollmentRecord>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_enrollment(id).await
        }
        async fn mesh_enrollment_use(
            &self,
            id: Uuid,
        ) -> Result<
            Option<meshuptime_storage::Loaded<EnrollmentUse>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_enrollment_use(id).await
        }
        async fn mesh_endpoints(
            &self,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::membership::EndpointRecord>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.mesh_endpoints().await
        }
    }

    #[tokio::test]
    async fn a_join_asks_the_endpoint_whose_answer_was_unknown_before_the_others() {
        let served = serve_enrollment().await;
        let b_node = spec("b");
        let mut package = package_of(&served).await;
        // X consumes the package and loses its answer, then works normally.
        let x_store = replica_of(&served, &package, None).await;
        let (x_tls, x_router) = second_authority(
            &served,
            Arc::new(LosesTheFirstConsumptionsAnswer {
                inner: x_store.clone(),
                lost: std::sync::atomic::AtomicBool::new(false),
            }),
        );
        let (x_addr, stop_x) = start(x_tls, Listener::Enroll, x_router, Arc::new(AllowAll)).await;
        // Y, listed first, is a second authority that has not received X's consumption. Its
        // listener stays bound throughout: it drops the first round's connection before TLS
        // (nothing reaches Y), then serves.
        let y_store = replica_of(&served, &package, None).await;
        let (y_tls, y_router) = second_authority(&served, y_store.clone());
        let y_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let y_addr = y_listener.local_addr().unwrap().to_string();
        let stop_y = tokio_util::sync::CancellationToken::new();
        let y = {
            let stop_y = stop_y.clone();
            tokio::spawn(async move {
                let (first, _) = y_listener.accept().await.unwrap();
                drop(first);
                let (_tx, rx) = tokio::sync::watch::channel(y_tls);
                let _ = crate::transport::serve(
                    y_listener,
                    rx,
                    Listener::Enroll,
                    y_router,
                    Arc::new(AllowAll),
                    stop_y,
                )
                .await;
            })
        };
        package.endpoints = vec![y_addr, x_addr];
        let b_dir = tempfile::tempdir().unwrap();
        let joined = join_with(
            &MeshPaths::new(b_dir.path()),
            &package,
            &b_node,
            Duration::from_secs(10),
            now(),
            Duration::from_secs(20),
        )
        .await;
        assert!(matches!(joined, Ok(Outcome::Created(_))), "{joined:?}");
        // X answered the retry: Y never consumed the package a second time.
        assert!(
            y_store
                .mesh_enrollment_use(package.enrollment_id)
                .await
                .unwrap()
                .is_none(),
            "a second authority consumed the package again"
        );
        assert_eq!(
            x_store
                .mesh_certificates(b_node.node_id)
                .await
                .unwrap()
                .len(),
            1
        );
        served.stop.cancel();
        stop_x.cancel();
        stop_y.cancel();
        y.await.unwrap();
    }

    const JOIN_TOKEN: &str = "lifecycle-test-join-token-0123456789abcdef";

    #[tokio::test]
    async fn request_package_presents_the_join_token_to_a_verified_sponsor() {
        let served = serve_enrollment().await;
        let ca_pem = served.authority.ca_pem();
        let cluster = served.state.cluster_id;
        let node = NodeId::from_uuid(Uuid::now_v7());
        let ask = |ca_pem: String, token: &'static str| {
            let addr = served.addr.clone();
            async move {
                request_package(
                    &addr,
                    &ca_pem,
                    cluster,
                    "b",
                    node,
                    &SecretString::from(token),
                    Duration::from_secs(10),
                )
                .await
            }
        };
        // The token holder gets a full package bound to its own id, which then enrolls it.
        let mut package = ask(ca_pem.clone(), JOIN_TOKEN).await.unwrap();
        assert_eq!(package.node_id, Some(node));
        assert_eq!(
            (package.cluster_id, package.role),
            (cluster, MemberRole::Full)
        );
        // The fixture advertises a placeholder enrollment endpoint; the listener is here.
        package.endpoints = vec![served.addr.clone()];
        let dir = tempfile::tempdir().unwrap();
        let joined = join(
            &MeshPaths::new(dir.path()),
            &package,
            &NodeSpec {
                node_id: node,
                ..spec("b")
            },
            Duration::from_secs(10),
            now(),
        )
        .await
        .unwrap();
        assert!(
            matches!(joined, Outcome::Created(ref s) if s.node_id == node),
            "{joined:?}"
        );
        // A wrong token is an answer: the sponsor's refusal, with its code.
        let refused = ask(ca_pem, "not-the-join-token-0123456789abcdefghij").await;
        assert!(
            matches!(refused, Err(TransportError::Problem { status: 401, ref code, .. }) if code == "invalid-join-token"),
            "{refused:?}"
        );
        // A sponsor whose certificate another CA signed is never trusted (and nothing is sent).
        let stranger = Authority::generate_ca(cluster).unwrap().certificate_pem();
        let untrusted = ask(stranger, JOIN_TOKEN).await;
        assert!(
            matches!(untrusted, Err(TransportError::Handshake { .. })),
            "{untrusted:?}"
        );
        served.stop.cancel();
    }

    #[tokio::test]
    async fn joining_does_not_write_the_founder_marker() {
        let served = serve_enrollment().await;
        let ca_pem = served.authority.ca_pem();
        let package = || {
            create_enrollment(
                &*served.store,
                served.state.cluster_id,
                &ca_pem,
                vec![served.addr.clone()],
                "b",
                MemberRole::Full,
                None,
                3_600_000,
                served.state.node_id,
                now(),
            )
        };
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        let joined = join(
            &paths,
            &package().await.unwrap(),
            &spec("b"),
            Duration::from_secs(10),
            now(),
        )
        .await
        .unwrap();
        assert!(matches!(joined, Outcome::Created(_)), "{joined:?}");
        assert!(!paths.founder_marker().exists());
        // A marker left by an `init` that failed before saving its state is not this node's
        // once it joins instead.
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::new(dir.path());
        write_atomic(&paths.founder_marker(), b"stale\n", 0o644).unwrap();
        let joined = join(
            &paths,
            &package().await.unwrap(),
            &spec("c"),
            Duration::from_secs(10),
            now(),
        )
        .await
        .unwrap();
        assert!(matches!(joined, Outcome::Created(_)), "{joined:?}");
        assert!(!paths.founder_marker().exists());
        served.stop.cancel();
    }

    #[tokio::test]
    async fn a_package_bound_to_a_joined_node_re_enrolls_it() {
        let served = serve_enrollment().await;
        let ca_pem = served.authority.ca_pem();
        let package_for = |node_id: Option<NodeId>| {
            create_enrollment(
                &*served.store,
                served.state.cluster_id,
                &ca_pem,
                vec![served.addr.clone()],
                "b",
                MemberRole::Full,
                node_id,
                3_600_000,
                served.state.node_id,
                now(),
            )
        };
        let b_dir = tempfile::tempdir().unwrap();
        let b_paths = MeshPaths::new(b_dir.path());
        let b_node = spec("b");
        let Outcome::Created(mut first) = join(
            &b_paths,
            &package_for(None).await.unwrap(),
            &b_node,
            Duration::from_secs(10),
            now(),
        )
        .await
        .unwrap() else {
            panic!()
        };
        // What it learned while a member is kept.
        let revoked_other = NodeId::from_uuid(Uuid::now_v7());
        first.revoke(revoked_other);
        first.save(&b_paths).unwrap();
        // An operator issues a package bound to it. While its credentials work, the package
        // changes nothing and nothing is sent (`serve --join` runs again on every restart).
        let rebound = package_for(Some(b_node.node_id)).await.unwrap();
        assert_eq!(
            join(&b_paths, &rebound, &b_node, Duration::from_secs(10), now())
                .await
                .unwrap(),
            Outcome::Unchanged(first.clone())
        );
        // Its credentials are lost (or its certificate expired while it was away): re-enrolled.
        std::fs::remove_file(b_paths.node_key(first.credential_generation)).unwrap();
        let outcome = join(&b_paths, &rebound, &b_node, Duration::from_secs(10), now())
            .await
            .unwrap();
        let Outcome::Reenrolled(second) = outcome else {
            panic!("not re-enrolled: {outcome:?}")
        };
        assert_eq!(second.node_id, b_node.node_id);
        assert!(second.credential_generation > first.credential_generation);
        assert!(b_paths.node_key(second.credential_generation).exists());
        assert!(second.revoked.contains(&revoked_other));
        assert_eq!(MeshState::load(&b_paths).unwrap(), Some(second.clone()));
        // The spent package, again (a container restart): unchanged, not refused.
        assert_eq!(
            join(&b_paths, &rebound, &b_node, Duration::from_secs(10), now())
                .await
                .unwrap(),
            Outcome::Unchanged(second.clone())
        );
        // An expired certificate needs re-enrollment too.
        assert!(needs_reenrollment(
            &b_paths,
            &second,
            second.certificate.not_after * 1000
        ));
        assert!(!needs_reenrollment(&b_paths, &second, now()));
        // A package bound to another node leaves this one alone, without contacting anyone.
        let other = package_for(Some(NodeId::from_uuid(Uuid::now_v7())))
            .await
            .unwrap();
        assert_eq!(
            join(&b_paths, &other, &b_node, Duration::from_secs(10), now())
                .await
                .unwrap(),
            Outcome::Unchanged(second)
        );
        served.stop.cancel();
    }

    #[tokio::test]
    async fn join_waits_for_an_authority_whose_storage_is_briefly_unavailable() {
        let a_dir = tempfile::tempdir().unwrap();
        let a_paths = MeshPaths::new(a_dir.path());
        let Outcome::Created(a_state) =
            init(&a_paths, &spec("a"), AuthoritySettings::default(), now()).unwrap()
        else {
            panic!()
        };
        let store = Arc::new(MemoryStore::new());
        let authority = Arc::new(
            Authority::load(
                &a_paths,
                a_state.cluster_id,
                a_state.node_id,
                store.clone(),
                AuthoritySettings::default(),
            )
            .unwrap()
            .unwrap(),
        );
        let a_identity = Identity::from_files(&a_paths.node_cert(1), &a_paths.node_key(1)).unwrap();
        let roots: Vec<CertificateDer<'static>> =
            CertificateDer::pem_file_iter(a_paths.ca_bundle())
                .unwrap()
                .map(Result::unwrap)
                .collect();
        let svc = Arc::new(PeerService::new(
            Arc::new(tokio::sync::RwLock::new(a_state.clone())),
            Some(authority.clone()),
            store.clone(),
            Arc::new(|| None),
            "test".into(),
            Arc::new(|| true),
            Arc::new(now),
        ));
        let tls = PeerTls::new(
            TransportPolicy::approved(),
            roots,
            vec![],
            Some(a_identity),
            a_state.cluster_id,
        );
        let (addr, stop) = start(
            tls,
            Listener::Enroll,
            svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;
        let package = create_enrollment(
            &*store,
            a_state.cluster_id,
            &authority.ca_pem(),
            vec![addr],
            "b",
            MemberRole::Full,
            None,
            3_600_000,
            a_state.node_id,
            now(),
        )
        .await
        .unwrap();

        // The authority's storage goes away (its agent restarting) and comes back.
        store.set_failure(Some(meshuptime_storage::StorageError::Unavailable(
            "Unreachable".into(),
        )));
        let healer = {
            let store = store.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                store.set_failure(None);
            })
        };
        let b_dir = tempfile::tempdir().unwrap();
        let joined = join_with(
            &MeshPaths::new(b_dir.path()),
            &package,
            &spec("b"),
            Duration::from_secs(10),
            now(),
            Duration::from_secs(20),
        )
        .await;
        assert!(matches!(joined, Ok(Outcome::Created(_))), "{joined:?}");
        healer.await.unwrap();
        stop.cancel();
    }

    #[tokio::test]
    async fn a_join_whose_answer_was_lost_after_its_enrollment_committed_succeeds_on_retry() {
        let served = serve_enrollment().await;
        let package = create_enrollment(
            &*served.store,
            served.state.cluster_id,
            &served.authority.ca_pem(),
            vec![served.addr.clone()],
            "b",
            MemberRole::Full,
            None,
            3_600_000,
            served.state.node_id,
            now(),
        )
        .await
        .unwrap();
        // The authority consumes the enrollment, then its storage goes away before it answers
        // (its agent restarting): the joiner is told "unavailable", and retries.
        served.store.fail_after_next_mesh_write(
            meshuptime_storage::StorageError::Unavailable("Unreachable".into()),
            false,
        );
        let healer = {
            let store = served.store.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                store.set_failure(None);
            })
        };
        let b_dir = tempfile::tempdir().unwrap();
        let b_node = spec("b");
        let joined = join_with(
            &MeshPaths::new(b_dir.path()),
            &package,
            &b_node,
            Duration::from_secs(10),
            now(),
            Duration::from_secs(20),
        )
        .await;
        healer.await.unwrap();
        assert!(
            matches!(joined, Ok(Outcome::Created(ref s)) if s.node_id == b_node.node_id),
            "{joined:?}"
        );
        // One consumption and one certificate: the retry was given the first answer.
        assert_eq!(
            served
                .store
                .mesh_certificates(b_node.node_id)
                .await
                .unwrap()
                .len(),
            1
        );
        served.stop.cancel();
    }

    #[tokio::test]
    async fn join_enrolls_through_an_endpoint_and_is_idempotent() {
        // A: initialized, serving enrollment with its authority over a shared registry.
        let a_dir = tempfile::tempdir().unwrap();
        let a_paths = MeshPaths::new(a_dir.path());
        let a_node = spec("a");
        let Outcome::Created(a_state) =
            init(&a_paths, &a_node, AuthoritySettings::default(), now()).unwrap()
        else {
            panic!()
        };
        let store = Arc::new(MemoryStore::new());
        let authority = Arc::new(
            Authority::load(
                &a_paths,
                a_state.cluster_id,
                a_state.node_id,
                store.clone(),
                AuthoritySettings::default(),
            )
            .unwrap()
            .unwrap(),
        );
        let a_identity = Identity::from_files(&a_paths.node_cert(1), &a_paths.node_key(1)).unwrap();
        let roots: Vec<CertificateDer<'static>> =
            CertificateDer::pem_file_iter(a_paths.ca_bundle())
                .unwrap()
                .map(Result::unwrap)
                .collect();
        let svc = Arc::new(PeerService::new(
            Arc::new(tokio::sync::RwLock::new(a_state.clone())),
            Some(authority.clone()),
            store.clone(),
            Arc::new(|| None),
            "test".into(),
            Arc::new(|| true),
            Arc::new(now),
        ));
        let tls = PeerTls::new(
            TransportPolicy::approved(),
            roots,
            vec![],
            Some(a_identity),
            a_state.cluster_id,
        );
        let (addr, stop) = start(
            tls,
            Listener::Enroll,
            svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;

        let mut package = create_enrollment(
            &*store,
            a_state.cluster_id,
            &authority.ca_pem(),
            vec!["127.0.0.1:9".into(), addr.clone()],
            "b",
            MemberRole::Full,
            None,
            3_600_000,
            a_state.node_id,
            now(),
        )
        .await
        .unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let b_paths = MeshPaths::new(b_dir.path());
        let b_node = spec("b");
        // The first endpoint is down; the second answers.
        let Outcome::Created(b_state) =
            join(&b_paths, &package, &b_node, Duration::from_secs(10), now())
                .await
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(b_state.cluster_id, a_state.cluster_id);
        assert_eq!(b_state.node_id, b_node.node_id);
        assert!(!b_state.authority);
        assert!(b_paths.node_key(b_state.credential_generation).exists());
        // Again: unchanged, without contacting anyone (the token is spent).
        assert_eq!(
            join(&b_paths, &package, &b_node, Duration::from_secs(10), now())
                .await
                .unwrap(),
            Outcome::Unchanged(b_state)
        );
        // The spent package is refused for another node, with the authority's reason.
        let c_dir = tempfile::tempdir().unwrap();
        let refused = join(
            &MeshPaths::new(c_dir.path()),
            &package,
            &spec("c"),
            Duration::from_secs(10),
            now(),
        )
        .await;
        assert!(
            matches!(refused, Err(LifecycleError::Refused { ref code, .. }) if code == "enrollment-invalid"),
            "{refused:?}"
        );
        assert!(refused.unwrap_err().is_spent_package());
        // An expired package is refused before anything is sent.
        package.expires_at_ms = now() - 1;
        let d_dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            join(
                &MeshPaths::new(d_dir.path()),
                &package,
                &spec("d"),
                Duration::from_secs(10),
                now()
            )
            .await,
            Err(LifecycleError::Expired)
        ));
        stop.cancel();
    }

    #[test]
    fn only_a_used_up_package_counts_as_spent() {
        let refused = |code: &str| LifecycleError::Refused {
            code: code.into(),
            message: String::new(),
        };
        assert!(LifecycleError::Expired.is_spent_package());
        assert!(refused("enrollment-invalid").is_spent_package());
        for code in [
            "revoked",
            "already-enrolled",
            "not-a-member",
            "invalid-request",
            "protocol-version",
            "invalid-public-key",
        ] {
            assert!(!refused(code).is_spent_package(), "{code}");
        }
        for other in [
            LifecycleError::OtherMesh(Uuid::now_v7()),
            LifecycleError::WrongNode(NodeId::from_uuid(Uuid::now_v7())),
            LifecycleError::Untrusted("a stranger's certificate".into()),
            LifecycleError::Unreachable("nothing listens".into()),
        ] {
            assert!(!other.is_spent_package(), "{other}");
        }
    }
}
