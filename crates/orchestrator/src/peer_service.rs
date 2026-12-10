//! The peer protocol's handlers.
//!
//! On the peer listener (mutual TLS, a verified member on the other end):
//! - `GET /peer/v1/hello`: this node's view of itself, and the peers it verified recently;
//! - `POST /peer/v1/certificates`: renew the caller's own certificate (authorities only);
//! - `GET /peer/v1/crl`: the newest revocation list this node knows;
//! - `POST /peer/v1/enrollments`: an enrollment relayed by a member that is not an authority.
//!
//! On the enrollment listener (server TLS only, the joining node has no certificate yet):
//! - `POST /enroll/v1/join`: enroll with a one-time token. A node that is not an authority
//!   relays the request to one over mutual TLS; the token is checked only by an authority.

use crate::MemberRole;
use crate::authority::{Authority, AuthorityError, Delivery, create_enrollment, newest_signed_crl};
use crate::protocol::{
    CrlResponse, EnrollRequest, EnrollResponse, Hello, MAX_HELLO_PEERS, PROTOCOL_VERSION,
    PackageRequest, PackageResponse, PeerProblem, RenewRequest, RenewResponse, check_version,
    paths,
};
use crate::state::{MeshState, PeerHint};
use crate::transport::{PeerClient, PeerIdentity, RemoteAddr, TransportError};
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use meshuptime_domain::ids::NodeId;
use meshuptime_storage::MeshRegistry;
use secrecy::{ExposeSecret as _, SecretString};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq as _;

/// The node's mesh state, shared by the controller (which writes it) and the handlers.
pub type SharedState = Arc<tokio::sync::RwLock<MeshState>>;

/// Enrollment attempts one address may make per minute.
const ENROLL_PER_MINUTE: u32 = 10;
/// Authorities a relay tries before giving up.
const RELAY_ATTEMPTS: usize = 3;

pub struct PeerService {
    pub state: SharedState,
    pub authority: Option<Arc<Authority>>,
    pub registry: Arc<dyn MeshRegistry>,
    /// This node's current client (it changes when credentials rotate), for relaying.
    pub client: Arc<dyn Fn() -> Option<PeerClient> + Send + Sync>,
    pub app_version: String,
    pub ready: Arc<dyn Fn() -> bool + Send + Sync>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    enroll_attempts: Mutex<HashMap<IpAddr, (Instant, u32)>>,
    /// The join token's SHA-256 and the trust bundle to put in its packages; `None` when
    /// join tokens are not enabled.
    join: Option<JoinToken>,
}

struct JoinToken {
    digest: [u8; 32],
    ca_bundle: PathBuf,
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lifetime of a package minted for a join token.
const JOIN_PACKAGE_TTL_MS: i64 = 600_000;

/// An error answer in the peer protocol's shape.
pub struct Problem(StatusCode, PeerProblem);

impl Problem {
    pub fn new(status: StatusCode, code: &str, message: impl Into<String>) -> Problem {
        Problem(status, PeerProblem::new(code, message))
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<AuthorityError> for Problem {
    fn from(e: AuthorityError) -> Problem {
        let status = StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        // Storage details stay in the logs.
        let message = match &e {
            AuthorityError::Storage(_) | AuthorityError::Io(_) => {
                tracing::warn!(error = %e, "authority failed");
                "the authority is unavailable".to_string()
            }
            other => other.to_string(),
        };
        Problem::new(status, e.code(), message)
    }
}

impl From<JsonRejection> for Problem {
    fn from(e: JsonRejection) -> Problem {
        Problem::new(StatusCode::BAD_REQUEST, "invalid-request", e.body_text())
    }
}

impl PeerService {
    pub fn new(
        state: SharedState,
        authority: Option<Arc<Authority>>,
        registry: Arc<dyn MeshRegistry>,
        client: Arc<dyn Fn() -> Option<PeerClient> + Send + Sync>,
        app_version: String,
        ready: Arc<dyn Fn() -> bool + Send + Sync>,
        now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> PeerService {
        PeerService {
            state,
            authority,
            registry,
            client,
            app_version,
            ready,
            now_ms,
            enroll_attempts: Mutex::new(HashMap::new()),
            join: None,
        }
    }

    /// Lets `POST /enroll/v1/packages` mint packages for holders of `token`. Each package
    /// carries the trust bundle read from `ca_bundle` at request time.
    pub fn with_join_token(mut self, token: &SecretString, ca_bundle: PathBuf) -> PeerService {
        self.join = Some(JoinToken {
            digest: sha256(token.expose_secret().as_bytes()),
            ca_bundle,
        });
        self
    }

    pub fn peer_router(self: Arc<Self>) -> Router {
        Router::new()
            .route(paths::HELLO, get(hello))
            .route(paths::RENEW, post(renew))
            .route(paths::CRL, get(crl))
            .route(paths::RELAY, post(relay))
            .with_state(self)
    }

    pub fn enroll_router(self: Arc<Self>) -> Router {
        Router::new()
            .route(paths::ENROLL, post(enroll))
            .route(paths::PACKAGES, post(packages))
            .with_state(self)
    }

    /// This node's hello.
    pub async fn hello(&self) -> Hello {
        let state = self.state.read().await;
        let mut peers: Vec<_> = state
            .peers
            .iter()
            .filter(|p| p.verified_at_ms > 0)
            .cloned()
            .collect();
        peers.sort_by_key(|p| std::cmp::Reverse(p.verified_at_ms));
        peers.truncate(MAX_HELLO_PEERS);
        Hello {
            protocol: PROTOCOL_VERSION,
            cluster_id: state.cluster_id,
            node_id: state.node_id,
            name: state.name.clone(),
            role: state.role,
            region: state.region.clone(),
            zone: None,
            endpoints: state.endpoints.clone(),
            ready: (self.ready)(),
            authority: self.authority.is_some(),
            credential_generation: state.credential_generation,
            policy_version: state.policy_version,
            app_version: self.app_version.clone(),
            crl_number: state.crl_number,
            peers,
        }
    }

    fn allow_enrollment(&self, ip: IpAddr) -> bool {
        let mut attempts = self
            .enroll_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        attempts.retain(|_, (since, _)| now.duration_since(*since) < Duration::from_secs(60));
        let entry = attempts.entry(ip).or_insert((now, 0));
        entry.1 += 1;
        entry.1 <= ENROLL_PER_MINUTE
    }

    /// Relays an enrollment to an authority this node verified recently.
    async fn relay_to_authority(&self, request: &EnrollRequest) -> Result<EnrollResponse, Problem> {
        let client = (self.client)().ok_or_else(|| {
            Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "no-authority",
                "this node cannot reach an authority",
            )
        })?;
        let candidates: Vec<String> = {
            let state = self.state.read().await;
            let mut authorities: Vec<_> = state
                .peers
                .iter()
                .filter(|p| p.authority && !state.is_revoked(p.node_id))
                .collect();
            authorities.sort_by_key(|p| std::cmp::Reverse(p.verified_at_ms));
            authorities
                .iter()
                .filter_map(|p| p.endpoints.peer.clone())
                .take(RELAY_ATTEMPTS)
                .collect()
        };
        let mut last = None;
        for addr in candidates {
            match client
                .post::<_, EnrollResponse>(&addr, paths::RELAY, request)
                .await
            {
                Ok((_, response)) => return Ok(response),
                // The authority's own answer (an invalid token, say) is final.
                Err(TransportError::Problem {
                    status,
                    code,
                    message,
                    ..
                }) => {
                    return Err(Problem::new(
                        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                        &code,
                        message,
                    ));
                }
                Err(e) => {
                    tracing::debug!(%addr, error = %e, "relaying an enrollment failed");
                    last = Some(e.to_string());
                }
            }
        }
        Err(Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no-authority",
            last.map_or_else(
                || "no authority is known to this node".to_string(),
                |e| format!("no authority answered: {e}"),
            ),
        ))
    }
}

async fn hello(
    State(svc): State<Arc<PeerService>>,
    Extension(_peer): Extension<PeerIdentity>,
) -> Json<Hello> {
    Json(svc.hello().await)
}

fn not_an_authority() -> Problem {
    Problem::new(
        StatusCode::MISDIRECTED_REQUEST,
        "not-an-authority",
        "this node does not hold the certificate authority",
    )
}

async fn renew(
    State(svc): State<Arc<PeerService>>,
    Extension(peer): Extension<PeerIdentity>,
    body: Result<Json<RenewRequest>, JsonRejection>,
) -> Result<Json<RenewResponse>, Problem> {
    let Json(request) = body?;
    let authority = svc.authority.as_ref().ok_or_else(not_an_authority)?;
    Ok(Json(
        authority
            .renew(peer.node_id, &request, (svc.now_ms)())
            .await?,
    ))
}

async fn crl(
    State(svc): State<Arc<PeerService>>,
    Extension(_peer): Extension<PeerIdentity>,
) -> Result<Json<CrlResponse>, Problem> {
    let crls: Vec<_> = svc
        .registry
        .mesh_crls()
        .await
        .map_err(|e| Problem::from(AuthorityError::Storage(e)))?
        .into_iter()
        .filter_map(Result::ok)
        .collect();
    // The caller verifies the list and reads its number from the signed list itself.
    let newest = newest_signed_crl(&crls);
    Ok(Json(CrlResponse {
        protocol: PROTOCOL_VERSION,
        crl_number: newest.as_ref().map(|(n, _)| *n),
        crl_pem: newest.map(|(_, pem)| pem),
    }))
}

async fn relay(
    State(svc): State<Arc<PeerService>>,
    Extension(peer): Extension<PeerIdentity>,
    body: Result<Json<EnrollRequest>, JsonRejection>,
) -> Result<Json<EnrollResponse>, Problem> {
    let Json(request) = body?;
    let authority = svc.authority.as_ref().ok_or_else(not_an_authority)?;
    tracing::info!(relayed_by = %peer.node_id, joining = %request.node_id, "relayed enrollment");
    let (response, delivery) = authority
        .enroll_with_delivery(&request, (svc.now_ms)())
        .await?;
    if delivery == Delivery::Again {
        tracing::info!(relayed_by = %peer.node_id, node = %response.node_id, "redelivered the enrollment answer");
    }
    Ok(Json(response))
}

async fn enroll(
    State(svc): State<Arc<PeerService>>,
    Extension(RemoteAddr(remote)): Extension<RemoteAddr>,
    body: Result<Json<EnrollRequest>, JsonRejection>,
) -> Result<Json<EnrollResponse>, Problem> {
    if !svc.allow_enrollment(remote.ip()) {
        return Err(Problem::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate-limited",
            "too many enrollment attempts from this address",
        ));
    }
    let Json(request) = body?;
    // A relaying node cannot tell a first answer from a second one (the authority logs which).
    let (mut response, delivery) = match &svc.authority {
        Some(authority) => {
            let (response, delivery) = authority
                .enroll_with_delivery(&request, (svc.now_ms)())
                .await?;
            (response, Some(delivery))
        }
        None => (svc.relay_to_authority(&request).await?, None),
    };
    svc.name_self_as_bootstrap(&mut response).await;
    match delivery {
        Some(Delivery::First) => {
            tracing::info!(node = %response.node_id, name = %response.name, %remote, "enrolled a node");
        }
        Some(Delivery::Again) => {
            tracing::info!(node = %response.node_id, name = %response.name, %remote, "redelivered the enrollment answer");
        }
        None => {
            tracing::info!(node = %response.node_id, name = %response.name, %remote, "relayed an enrollment answer");
        }
    }
    Ok(Json(response))
}

impl PeerService {
    /// Puts this node first among the joiner's bootstrap peers. The registry's hints can miss
    /// it: a member publishes its endpoints on a reconciliation after its agent is up, and a
    /// node that joins in that window (auto-join, right after the mesh was founded) would
    /// otherwise get no bootstrap peer at all and never sync. The node answering is a running
    /// replica the joiner just reached, so it is always a usable one.
    async fn name_self_as_bootstrap(&self, response: &mut EnrollResponse) {
        let state = self.state.read().await;
        if !state.role.replicates()
            || state.endpoints.gossip.is_none()
            || state.node_id == response.node_id
        {
            return;
        }
        // This node's live endpoints win over its registry row, which only adds the zone.
        let zone = response
            .bootstrap
            .iter()
            .find(|h| h.node_id == state.node_id)
            .and_then(|h| h.zone.clone());
        response.bootstrap.retain(|h| h.node_id != state.node_id);
        response.bootstrap.insert(
            0,
            PeerHint {
                node_id: state.node_id,
                name: state.name.clone(),
                role: state.role,
                endpoints: state.endpoints.clone(),
                region: state.region.clone(),
                zone,
                verified_at_ms: 0,
                authority: state.authority,
            },
        );
    }
}

/// Whether `headers` carry `Authorization: Bearer <token>` for the token behind `digest`. The
/// comparison is on the SHA-256 of each side, in constant time.
fn bearer_matches(headers: &HeaderMap, digest: &[u8; 32]) -> bool {
    let presented = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    bool::from(sha256(presented.as_bytes()).ct_eq(digest))
}

/// A join token admits new nodes only: an id that is already a member, or was revoked, may
/// not be re-keyed with it (re-enrollment needs a package an operator created).
async fn refuse_known_identity(
    registry: &dyn MeshRegistry,
    node: NodeId,
) -> Result<(), AuthorityError> {
    let member = registry
        .mesh_members()
        .await
        .map_err(AuthorityError::Storage)?
        .into_iter()
        .filter_map(Result::ok)
        .any(|m| m.node_id == node);
    let revoked = registry
        .mesh_revocations()
        .await
        .map_err(AuthorityError::Storage)?
        .into_iter()
        .filter_map(Result::ok)
        .any(|r| r.node_id == node);
    if member || revoked {
        return Err(AuthorityError::AlreadyEnrolled(node));
    }
    Ok(())
}

async fn packages(
    State(svc): State<Arc<PeerService>>,
    Extension(RemoteAddr(remote)): Extension<RemoteAddr>,
    headers: HeaderMap,
    body: Result<Json<PackageRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<PackageResponse>), Problem> {
    let join = svc.join.as_ref().ok_or_else(|| {
        Problem::new(
            StatusCode::NOT_FOUND,
            "join-disabled",
            "this mesh does not issue packages for a join token",
        )
    })?;
    if !svc.allow_enrollment(remote.ip()) {
        return Err(Problem::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate-limited",
            "too many enrollment attempts from this address",
        ));
    }
    if !bearer_matches(&headers, &join.digest) {
        return Err(Problem::new(
            StatusCode::UNAUTHORIZED,
            "invalid-join-token",
            "the join token is missing or wrong",
        ));
    }
    let Json(request) = body?;
    check_version(request.protocol).map_err(|e| Problem::from(AuthorityError::from(e)))?;
    let ca_pem = std::fs::read_to_string(&join.ca_bundle).map_err(|e| {
        tracing::warn!(error = %e, path = %join.ca_bundle.display(), "reading the trust bundle failed");
        Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "the trust bundle is unavailable",
        )
    })?;
    let (cluster_id, node_id, endpoints) = {
        let state = svc.state.read().await;
        (
            state.cluster_id,
            state.node_id,
            state.enrollment_endpoints(),
        )
    };
    refuse_known_identity(&*svc.registry, request.node_id).await?;
    let package = create_enrollment(
        &*svc.registry,
        cluster_id,
        &ca_pem,
        endpoints,
        &request.name,
        MemberRole::Full,
        Some(request.node_id),
        JOIN_PACKAGE_TTL_MS,
        node_id,
        (svc.now_ms)(),
    )
    .await
    .map_err(|e| match e {
        // A name the registry refuses is the caller's to fix.
        AuthorityError::Invalid(message) => {
            Problem::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid-request", message)
        }
        other => Problem::from(other),
    })?;
    tracing::info!(node = %request.node_id, name = %request.name, %remote, "issued a package for a join token");
    Ok((
        StatusCode::CREATED,
        Json(PackageResponse {
            package: package.encode(),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authority::{AuthoritySettings, create_enrollment};
    use crate::identity_uri;
    use crate::package::Package;
    use crate::protocol::{PackageRequest, PackageResponse};
    use crate::state::{CertificateState, Endpoints, STATE_VERSION};
    use crate::transport::tests::start;
    use crate::transport::{AllowAll, Listener, PeerTls};
    use base64::Engine as _;
    use meshuptime_domain::ids::NodeId;
    use meshuptime_pqtls::certinfo::inspect;
    use meshuptime_pqtls::pki::{Identity, NodeKey};
    use meshuptime_pqtls::policy::TransportPolicy;
    use meshuptime_storage::memory::MemoryStore;
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject as _;
    use secrecy::SecretString;
    use std::collections::BTreeSet;
    use std::net::SocketAddr;
    use uuid::Uuid;

    /// The real clock: TLS verifies certificates against it.
    fn now() -> i64 {
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
    }

    fn loopback(port: u16) -> Endpoints {
        Endpoints {
            peer: Some(format!("127.0.0.1:{port}")),
            enroll: Some(format!("127.0.0.1:{port}")),
            gossip: Some("127.0.0.1:8787".parse().unwrap()),
            api: None,
        }
    }

    fn state(cluster: Uuid, node: NodeId, name: &str, authority: bool) -> MeshState {
        MeshState {
            version: STATE_VERSION,
            cluster_id: cluster,
            node_id: node,
            name: name.into(),
            role: MemberRole::Full,
            region: "local".into(),
            policy_version: 1,
            credential_generation: 1,
            authority,
            endpoints: loopback(1),
            bootstrap: vec![],
            peers: vec![],
            revoked: BTreeSet::new(),
            certificate: CertificateState::default(),
            crl_number: None,
            corrosion_config_sha256: None,
            updated_at_ms: now(),
        }
    }

    /// A two-node mesh: A holds the authority, B does not. Both share one registry (as if
    /// replication were instant).
    struct Mesh {
        cluster: Uuid,
        authority: Arc<Authority>,
        store: Arc<MemoryStore>,
        a: (NodeId, Identity),
        b: (NodeId, Identity),
    }

    async fn identity(
        authority: &Authority,
        store: &MemoryStore,
        cluster: Uuid,
        name: &str,
    ) -> (NodeId, Identity) {
        let key = NodeKey::generate().unwrap();
        let node = NodeId::from_uuid(Uuid::now_v7());
        let package = create_enrollment(
            store,
            cluster,
            &authority.ca_pem(),
            vec!["127.0.0.1:1".into()],
            name,
            MemberRole::Full,
            None,
            3_600_000,
            authority.id(),
            now(),
        )
        .await
        .unwrap();
        let response = authority
            .enroll(
                &EnrollRequest {
                    protocol: PROTOCOL_VERSION,
                    enrollment_id: package.enrollment_id,
                    token: package.token,
                    node_id: node,
                    public_key: base64::engine::general_purpose::STANDARD.encode(key.spki_der()),
                    name: name.into(),
                    region: "local".into(),
                    zone: None,
                    endpoints: loopback(1),
                    policy_version: 1,
                },
                now(),
            )
            .await
            .unwrap();
        (
            node,
            Identity::from_pem(&response.issued.certificate_pem, key.key_pem()).unwrap(),
        )
    }

    async fn mesh() -> Mesh {
        let store = Arc::new(MemoryStore::new());
        let cluster = Uuid::now_v7();
        let a_id = NodeId::from_uuid(Uuid::now_v7());
        let authority = Arc::new(Authority::new(
            Authority::generate_ca(cluster).unwrap(),
            cluster,
            a_id,
            store.clone(),
            AuthoritySettings::default(),
        ));
        let key = NodeKey::generate().unwrap();
        let issued = authority
            .enroll_self(
                "a",
                &base64::engine::general_purpose::STANDARD.encode(key.spki_der()),
                &loopback(1),
                now(),
            )
            .await
            .unwrap();
        let a = (
            a_id,
            Identity::from_pem(&issued.certificate_pem, key.key_pem()).unwrap(),
        );
        let b = identity(&authority, &store, cluster, "b").await;
        Mesh {
            cluster,
            authority,
            store,
            a,
            b,
        }
    }

    impl Mesh {
        fn tls(&self, identity: Option<Identity>) -> PeerTls {
            let ca = CertificateDer::from_pem_slice(self.authority.ca_pem().as_bytes()).unwrap();
            PeerTls::new(
                TransportPolicy::approved(),
                vec![ca],
                vec![],
                identity,
                self.cluster,
            )
        }

        fn service(
            &self,
            node: &(NodeId, Identity),
            name: &str,
            authority: bool,
            peers: Vec<PeerHint>,
        ) -> Arc<PeerService> {
            let mut st = state(self.cluster, node.0, name, authority);
            st.peers = peers;
            Arc::new(PeerService::new(
                Arc::new(tokio::sync::RwLock::new(st)),
                authority.then(|| self.authority.clone()),
                self.store.clone(),
                {
                    let client = PeerClient::new(
                        self.tls(Some(node.1.clone())),
                        Arc::new(AllowAll),
                        Duration::from_secs(10),
                    )
                    .unwrap();
                    Arc::new(move || Some(client.clone()))
                },
                "test".into(),
                Arc::new(|| true),
                Arc::new(now),
            ))
        }

        async fn join_request(&self, name: &str) -> (EnrollRequest, NodeKey) {
            let package = create_enrollment(
                &*self.store,
                self.cluster,
                &self.authority.ca_pem(),
                vec!["127.0.0.1:1".into()],
                name,
                MemberRole::Full,
                None,
                3_600_000,
                self.a.0,
                now(),
            )
            .await
            .unwrap();
            let key = NodeKey::generate().unwrap();
            (
                EnrollRequest {
                    protocol: PROTOCOL_VERSION,
                    enrollment_id: package.enrollment_id,
                    token: package.token,
                    node_id: NodeId::from_uuid(Uuid::now_v7()),
                    public_key: base64::engine::general_purpose::STANDARD.encode(key.spki_der()),
                    name: name.into(),
                    region: "local".into(),
                    zone: None,
                    endpoints: loopback(1),
                    policy_version: 1,
                },
                key,
            )
        }
    }

    fn joining_client(mesh: &Mesh) -> PeerClient {
        PeerClient::new(mesh.tls(None), Arc::new(AllowAll), Duration::from_secs(10)).unwrap()
    }

    const JOIN_TOKEN: &str = "a-join-token-of-at-least-32-characters";
    const WRONG_TOKEN: &str = "wrong-token-wrong-token-wrong-token-1";

    /// An authority's service with a join token (or none) and the trust bundle on disk.
    fn join_service(mesh: &Mesh, token: Option<&str>) -> (Arc<PeerService>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(&ca, mesh.authority.ca_pem()).unwrap();
        let svc = Arc::try_unwrap(mesh.service(&mesh.a, "a", true, vec![]))
            .ok()
            .unwrap();
        let svc = match token {
            Some(t) => svc.with_join_token(&SecretString::from(t.to_string()), ca),
            None => svc,
        };
        (Arc::new(svc), dir)
    }

    fn package_request(name: &str) -> PackageRequest {
        PackageRequest {
            protocol: PROTOCOL_VERSION,
            name: name.into(),
            node_id: NodeId::from_uuid(Uuid::now_v7()),
        }
    }

    /// Calls `/enroll/v1/packages` on the router as a client at `ip`.
    async fn post_packages(
        router: &Router,
        bearer: Option<&str>,
        request: &PackageRequest,
        ip: [u8; 4],
    ) -> (StatusCode, serde_json::Value) {
        use tower::ServiceExt as _;
        let mut http =
            axum::http::Request::post(paths::PACKAGES).header("content-type", "application/json");
        if let Some(t) = bearer {
            http = http.header("authorization", format!("Bearer {t}"));
        }
        let mut http = http
            .body(axum::body::Body::from(serde_json::to_vec(request).unwrap()))
            .unwrap();
        http.extensions_mut()
            .insert(RemoteAddr(SocketAddr::from((ip, 40000))));
        let response = router.clone().oneshot(http).await.unwrap();
        let status = response.status();
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn packages_needs_the_join_token() {
        let mesh = mesh().await;
        let (svc, _dir) = join_service(&mesh, Some(JOIN_TOKEN));
        let router = svc.enroll_router();
        let request = package_request("c");
        for bearer in [None, Some(WRONG_TOKEN)] {
            let (status, body) = post_packages(&router, bearer, &request, [10, 0, 0, 1]).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
            assert_eq!(body["code"], "invalid-join-token");
        }
        let (unset, _dir) = join_service(&mesh, None);
        let (status, body) = post_packages(
            &unset.enroll_router(),
            Some(JOIN_TOKEN),
            &request,
            [10, 0, 0, 1],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "join-disabled");
    }

    #[tokio::test]
    async fn packages_issues_a_full_package_bound_to_the_node() {
        let mesh = mesh().await;
        let (svc, _dir) = join_service(&mesh, Some(JOIN_TOKEN));
        let request = package_request("pod-1");
        let before = now();
        let (status, body) = post_packages(
            &svc.enroll_router(),
            Some(JOIN_TOKEN),
            &request,
            [10, 0, 0, 1],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let response: PackageResponse = serde_json::from_value(body).unwrap();
        let package = Package::decode(&response.package).unwrap();
        assert_eq!(package.role, MemberRole::Full);
        assert_eq!(package.node_id, Some(request.node_id));
        assert_eq!(package.name, "pod-1");
        assert_eq!(package.cluster_id, mesh.cluster);
        assert_eq!(package.endpoints[0], "127.0.0.1:1");
        assert_eq!(package.ca_pem, mesh.authority.ca_pem());
        let ttl = package.expires_at_ms - before;
        assert!((600_000..600_000 + 5_000).contains(&ttl), "{ttl}");
        let row = mesh
            .store
            .mesh_enrollment(package.enrollment_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(row.role, MemberRole::Full);
        assert_eq!(row.node_id, Some(request.node_id));
        assert_eq!(row.created_by, mesh.a.0);
        assert_eq!(row.expires_at.0, package.expires_at_ms);
    }

    #[tokio::test]
    async fn packages_refuses_an_invalid_name() {
        let mesh = mesh().await;
        let (svc, _dir) = join_service(&mesh, Some(JOIN_TOKEN));
        let (status, body) = post_packages(
            &svc.enroll_router(),
            Some(JOIN_TOKEN),
            &package_request(""),
            [10, 0, 0, 1],
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }

    #[tokio::test]
    async fn packages_refuses_a_node_id_that_is_already_a_member() {
        let mesh = mesh().await;
        let (svc, _dir) = join_service(&mesh, Some(JOIN_TOKEN));
        let mut request = package_request("takeover");
        let router = svc.enroll_router();
        for existing in [mesh.a.0, mesh.b.0] {
            request.node_id = existing;
            let (status, body) =
                post_packages(&router, Some(JOIN_TOKEN), &request, [10, 0, 0, 1]).await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "already-enrolled");
        }
    }

    #[tokio::test]
    async fn a_package_from_the_endpoint_completes_a_join() {
        let mesh = mesh().await;
        let (svc, _dir) = join_service(&mesh, Some(JOIN_TOKEN));
        let request = package_request("pod-2");
        let (status, body) = post_packages(
            &svc.clone().enroll_router(),
            Some(JOIN_TOKEN),
            &request,
            [10, 0, 0, 1],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let response: PackageResponse = serde_json::from_value(body).unwrap();
        let package = Package::decode(&response.package).unwrap();
        let (addr, stop) = start(
            mesh.tls(Some(mesh.a.1.clone())),
            Listener::Enroll,
            svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;
        let key = NodeKey::generate().unwrap();
        let join = EnrollRequest {
            protocol: PROTOCOL_VERSION,
            enrollment_id: package.enrollment_id,
            token: package.token,
            node_id: request.node_id,
            public_key: base64::engine::general_purpose::STANDARD.encode(key.spki_der()),
            name: package.name,
            region: "local".into(),
            zone: None,
            endpoints: loopback(1),
            policy_version: 1,
        };
        let (_, enrolled): (_, EnrollResponse) = joining_client(&mesh)
            .post(&addr, paths::ENROLL, &join)
            .await
            .unwrap();
        assert_eq!(enrolled.node_id, request.node_id);
        stop.cancel();
    }

    #[tokio::test]
    async fn packages_is_rate_limited_with_join() {
        let mesh = mesh().await;
        let (svc, _dir) = join_service(&mesh, Some(JOIN_TOKEN));
        let router = svc.enroll_router();
        for _ in 0..10 {
            let (status, _) = post_packages(
                &router,
                Some(WRONG_TOKEN),
                &package_request("c"),
                [10, 0, 0, 7],
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, body) = post_packages(
            &router,
            Some(JOIN_TOKEN),
            &package_request("c"),
            [10, 0, 0, 7],
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
        assert_eq!(body["code"], "rate-limited");
        // The limit is per address.
        let (status, _) = post_packages(
            &router,
            Some(JOIN_TOKEN),
            &package_request("c"),
            [10, 0, 0, 8],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn hello_answers_members_with_the_nodes_view() {
        let mesh = mesh().await;
        let svc = mesh.service(&mesh.a, "a", true, vec![]);
        let (addr, stop) = start(
            mesh.tls(Some(mesh.a.1.clone())),
            Listener::Peer,
            svc.peer_router(),
            Arc::new(AllowAll),
        )
        .await;
        let client = PeerClient::new(
            mesh.tls(Some(mesh.b.1.clone())),
            Arc::new(AllowAll),
            Duration::from_secs(10),
        )
        .unwrap();
        let (peer, hello): (_, Hello) = client.get(&addr, paths::HELLO).await.unwrap();
        assert_eq!(peer.map(|p| p.node_id), Some(mesh.a.0));
        assert_eq!(hello.node_id, mesh.a.0);
        assert!(hello.authority && hello.ready);
        assert_eq!(hello.cluster_id, mesh.cluster);
        stop.cancel();
    }

    #[tokio::test]
    async fn enroll_on_an_authority_issues_a_certificate_for_the_joiner() {
        let mesh = mesh().await;
        let svc = mesh.service(&mesh.a, "a", true, vec![]);
        let (addr, stop) = start(
            mesh.tls(Some(mesh.a.1.clone())),
            Listener::Enroll,
            svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;
        let (request, _key) = mesh.join_request("c").await;
        let (server, response): (_, EnrollResponse) = joining_client(&mesh)
            .post(&addr, paths::ENROLL, &request)
            .await
            .unwrap();
        assert_eq!(server.map(|p| p.node_id), Some(mesh.a.0));
        assert_eq!(response.node_id, request.node_id);
        let der =
            CertificateDer::from_pem_slice(response.issued.certificate_pem.as_bytes()).unwrap();
        assert_eq!(
            identity_uri::parse(&inspect(&der).unwrap().uris),
            Some((request.node_id.as_uuid(), mesh.cluster))
        );
        // The same request again (its answer may have been lost) gets the same certificate…
        let (_, again): (_, EnrollResponse) = joining_client(&mesh)
            .post(&addr, paths::ENROLL, &request)
            .await
            .unwrap();
        assert_eq!(
            again.issued.certificate_pem,
            response.issued.certificate_pem
        );
        // …but the token was consumed: anyone else is refused.
        let mut stranger = request.clone();
        stranger.node_id = NodeId::from_uuid(Uuid::now_v7());
        stranger.public_key = base64::engine::general_purpose::STANDARD
            .encode(NodeKey::generate().unwrap().spki_der());
        let refused: Result<(_, EnrollResponse), _> = joining_client(&mesh)
            .post(&addr, paths::ENROLL, &stranger)
            .await;
        assert!(
            matches!(&refused, Err(TransportError::Problem { status: 403, code, .. }) if code == "enrollment-invalid"),
            "{refused:?}"
        );
        stop.cancel();
    }

    #[tokio::test]
    async fn a_joiner_bootstraps_from_the_member_that_answered() {
        // The authority has just founded the mesh: its own endpoints are not in the registry
        // yet (it publishes them on a later reconciliation), so the registry has no hint.
        let mesh = mesh().await;
        assert!(
            mesh.store
                .mesh_endpoints()
                .await
                .unwrap()
                .iter()
                .all(|r| r.as_ref().is_ok_and(|r| r.node_id != mesh.a.0))
        );
        let svc = mesh.service(&mesh.a, "a", true, vec![]);
        let (addr, stop) = start(
            mesh.tls(Some(mesh.a.1.clone())),
            Listener::Enroll,
            svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;
        let (request, _key) = mesh.join_request("c").await;
        let (_, response): (_, EnrollResponse) = joining_client(&mesh)
            .post(&addr, paths::ENROLL, &request)
            .await
            .unwrap();
        let hints: Vec<_> = response
            .bootstrap
            .iter()
            .map(|h| (h.node_id, h.endpoints.gossip, h.role))
            .collect();
        assert_eq!(
            hints,
            [(
                mesh.a.0,
                Some("127.0.0.1:8787".parse().unwrap()),
                MemberRole::Full
            )]
        );
        stop.cancel();
    }

    #[tokio::test]
    async fn relay_from_a_non_authority_reaches_an_authority() {
        let mesh = mesh().await;
        // A: the authority's peer listener.
        let a_svc = mesh.service(&mesh.a, "a", true, vec![]);
        let (a_addr, stop_a) = start(
            mesh.tls(Some(mesh.a.1.clone())),
            Listener::Peer,
            a_svc.peer_router(),
            Arc::new(AllowAll),
        )
        .await;
        // B knows A as an authority and serves the enrollment listener.
        let hint = PeerHint {
            node_id: mesh.a.0,
            name: "a".into(),
            role: MemberRole::Full,
            endpoints: Endpoints {
                peer: Some(a_addr.clone()),
                ..Endpoints::default()
            },
            region: "local".into(),
            zone: None,
            verified_at_ms: now(),
            authority: true,
        };
        let b_svc = mesh.service(&mesh.b, "b", false, vec![hint]);
        let (b_addr, stop_b) = start(
            mesh.tls(Some(mesh.b.1.clone())),
            Listener::Enroll,
            b_svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;
        let (request, _key) = mesh.join_request("c").await;
        let (server, response): (_, EnrollResponse) = joining_client(&mesh)
            .post(&b_addr, paths::ENROLL, &request)
            .await
            .unwrap();
        // The joiner talked to B; A issued.
        assert_eq!(server.map(|p| p.node_id), Some(mesh.b.0));
        assert_eq!(response.node_id, request.node_id);
        let use_row = mesh
            .store
            .mesh_enrollment_use(request.enrollment_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(use_row.used_by, mesh.a.0);
        // B, the member the joiner reached, is its first bootstrap peer.
        assert_eq!(
            response.bootstrap.first().map(|h| h.node_id),
            Some(mesh.b.0)
        );
        // An invalid token is the authority's answer, passed through unchanged.
        let mut forged = request.clone();
        forged.token = crate::package::new_token(forged.enrollment_id);
        let refused: Result<(_, EnrollResponse), _> = joining_client(&mesh)
            .post(&b_addr, paths::ENROLL, &forged)
            .await;
        assert!(
            matches!(&refused, Err(TransportError::Problem { status: 403, code, .. }) if code == "enrollment-invalid"),
            "{refused:?}"
        );
        stop_a.cancel();
        stop_b.cancel();
    }

    #[tokio::test]
    async fn renew_needs_an_authority_and_names_the_caller() {
        let mesh = mesh().await;
        let a_svc = mesh.service(&mesh.a, "a", true, vec![]);
        let (a_addr, stop_a) = start(
            mesh.tls(Some(mesh.a.1.clone())),
            Listener::Peer,
            a_svc.peer_router(),
            Arc::new(AllowAll),
        )
        .await;
        let b_svc = mesh.service(&mesh.b, "b", false, vec![]);
        let (b_addr, stop_b) = start(
            mesh.tls(Some(mesh.b.1.clone())),
            Listener::Peer,
            b_svc.peer_router(),
            Arc::new(AllowAll),
        )
        .await;
        let key = NodeKey::generate().unwrap();
        let request = RenewRequest {
            protocol: PROTOCOL_VERSION,
            public_key: base64::engine::general_purpose::STANDARD.encode(key.spki_der()),
            endpoints: loopback(2),
        };
        let as_b = PeerClient::new(
            mesh.tls(Some(mesh.b.1.clone())),
            Arc::new(AllowAll),
            Duration::from_secs(10),
        )
        .unwrap();
        let (_, renewed): (_, RenewResponse) =
            as_b.post(&a_addr, paths::RENEW, &request).await.unwrap();
        let der =
            CertificateDer::from_pem_slice(renewed.issued.certificate_pem.as_bytes()).unwrap();
        assert_eq!(
            identity_uri::parse(&inspect(&der).unwrap().uris).map(|(n, _)| n),
            Some(mesh.b.0.as_uuid())
        );
        let as_a = PeerClient::new(
            mesh.tls(Some(mesh.a.1.clone())),
            Arc::new(AllowAll),
            Duration::from_secs(10),
        )
        .unwrap();
        let misdirected: Result<(_, RenewResponse), _> =
            as_a.post(&b_addr, paths::RENEW, &request).await;
        assert!(
            matches!(
                &misdirected,
                Err(TransportError::Problem { status: 421, .. })
            ),
            "{misdirected:?}"
        );
        stop_a.cancel();
        stop_b.cancel();
    }

    #[tokio::test]
    async fn the_enrollment_listener_limits_attempts_per_address() {
        let mesh = mesh().await;
        let svc = mesh.service(&mesh.a, "a", true, vec![]);
        let (addr, stop) = start(
            mesh.tls(Some(mesh.a.1.clone())),
            Listener::Enroll,
            svc.enroll_router(),
            Arc::new(AllowAll),
        )
        .await;
        let (request, _) = mesh.join_request("c").await;
        let mut statuses = Vec::new();
        for _ in 0..(ENROLL_PER_MINUTE + 2) {
            let mut forged = request.clone();
            forged.token = crate::package::new_token(forged.enrollment_id);
            match joining_client(&mesh)
                .post::<_, EnrollResponse>(&addr, paths::ENROLL, &forged)
                .await
            {
                Err(TransportError::Problem { status, .. }) => statuses.push(status),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(
            statuses.iter().filter(|s| **s == 403).count(),
            ENROLL_PER_MINUTE as usize
        );
        assert_eq!(statuses.last(), Some(&429));
        stop.cancel();
    }
}
