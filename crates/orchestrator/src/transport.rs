//! The peer transport: HTTP/1.1 over TLS 1.3 on TCP, under the same approved policy as the
//! Corrosion gossip transport (X25519MLKEM768 key exchange, ML-DSA-65 certificates, no
//! session resumption, no early data).
//!
//! Two listeners:
//! - the **peer listener** requires a client certificate from the mesh CA, not revoked, naming
//!   a member of this cluster; every request carries the verified [`PeerIdentity`];
//! - the **enrollment listener** is the narrowly scoped exception for a node that has no
//!   certificate yet: server authentication only, and it serves the enrollment route alone.
//!
//! Every handshake is checked after it completes: the negotiated group must be the policy's,
//! and the peer's certificate must use the policy's algorithms. Configuration alone is not
//! taken as evidence.

use crate::identity_uri;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::Request;
use hyper::body::{Body as _, Incoming};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use meshuptime_domain::ids::NodeId;
use meshuptime_pqtls::certinfo::{KeyAlgorithm, SignatureAlgorithm, inspect};
use meshuptime_pqtls::pki::Identity;
use meshuptime_pqtls::policy::{TransportPolicy, root_store};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::pki_types::{CertificateDer, CertificateRevocationListDer, ServerName};
use rustls::server::{NoServerSessionStorage, WebPkiClientVerifier};
use rustls::{ClientConfig, CommonState, ServerConfig};
use secrecy::{ExposeSecret as _, SecretString};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use uuid::Uuid;

/// Largest request or response body the peer protocol accepts.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PEER_CONNECTIONS: usize = 64;
const MAX_PEER_CONNECTIONS_PER_IP: usize = 8;
const MAX_ENROLL_CONNECTIONS: usize = 8;
const MAX_ENROLL_CONNECTIONS_PER_IP: usize = 2;

/// Connection slots of one listener: a total, and a share per remote address, so one host
/// (holding connections open without handshaking, say) cannot take them all.
#[derive(Clone)]
struct Slots {
    total: Arc<Semaphore>,
    per_ip: usize,
    by_ip: Arc<std::sync::Mutex<std::collections::HashMap<IpAddr, usize>>>,
}

/// A taken slot; dropping it frees it.
struct Slot {
    _permit: tokio::sync::OwnedSemaphorePermit,
    ip: IpAddr,
    by_ip: Arc<std::sync::Mutex<std::collections::HashMap<IpAddr, usize>>>,
}

impl Slots {
    fn new(total: usize, per_ip: usize) -> Slots {
        Slots {
            total: Arc::new(Semaphore::new(total)),
            per_ip,
            by_ip: Arc::default(),
        }
    }

    fn take(&self, ip: IpAddr) -> Option<Slot> {
        let mut by_ip = self.by_ip.lock().ok()?;
        if by_ip.get(&ip).copied().unwrap_or(0) >= self.per_ip {
            return None;
        }
        let permit = self.total.clone().try_acquire_owned().ok()?;
        *by_ip.entry(ip).or_insert(0) += 1;
        Some(Slot {
            _permit: permit,
            ip,
            by_ip: self.by_ip.clone(),
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut by_ip) = self.by_ip.lock()
            && let Some(used) = by_ip.get_mut(&self.ip)
        {
            *used -= 1;
            if *used == 0 {
                by_ip.remove(&self.ip);
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("TLS configuration: {0}")]
    Config(String),
    #[error("connecting to {addr}: {message}")]
    Connect { addr: String, message: String },
    #[error("TLS handshake with {addr}: {message}")]
    Handshake { addr: String, message: String },
    #[error("{addr} negotiated outside the policy: {message}")]
    Policy { addr: String, message: String },
    #[error("{addr} is not an authorized member: {message}")]
    Identity { addr: String, message: String },
    #[error("{addr}: {message}")]
    Http { addr: String, message: String },
    #[error("{addr} answered {status} {code}: {message}")]
    Problem {
        addr: String,
        status: u16,
        code: String,
        message: String,
    },
    #[error("{addr} sent an unreadable answer: {message}")]
    Decode { addr: String, message: String },
    /// Time ran out before the request was sent (connecting, or the TLS handshake): the other
    /// end cannot have acted on it.
    #[error("{addr} did not answer within {timeout:?}")]
    Timeout { addr: String, timeout: Duration },
    /// Time ran out after the whole request was handed to the connection: the other end may
    /// have acted on it, so its answer is unknown.
    #[error("{addr} took the request but did not answer within {timeout:?}")]
    NoAnswer { addr: String, timeout: Duration },
}

/// A request body that records when the connection has taken all of it.
struct SentBody {
    inner: Full<Bytes>,
    sent: Arc<AtomicBool>,
}

impl hyper::body::Body for SentBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        let frame = std::pin::Pin::new(&mut this.inner).poll_frame(cx);
        if this.inner.is_end_stream() {
            this.sent.store(true, Ordering::Release);
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

/// A verified member on the other end of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    pub node_id: NodeId,
    pub cluster_id: Uuid,
}

/// The address a request came from (every request on either listener carries it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteAddr(pub SocketAddr);

/// Decides, at connection time, whether a verified identity is still a member. Backed by the
/// replicated revocations and the local cache, so a revoked peer is refused even while its
/// certificate is otherwise valid.
pub trait Authorizer: Send + Sync {
    fn authorized(&self, node: NodeId) -> bool;
}

/// Every verified identity is authorized (tests, and a fresh node before it has state).
pub struct AllowAll;

impl Authorizer for AllowAll {
    fn authorized(&self, _node: NodeId) -> bool {
        true
    }
}

/// The TLS material of one node: the policy, its trust bundle and revocation lists, and its own
/// identity (absent while enrolling).
#[derive(Clone)]
pub struct PeerTls {
    policy: TransportPolicy,
    roots: Vec<CertificateDer<'static>>,
    crls: Vec<CertificateRevocationListDer<'static>>,
    identity: Option<Identity>,
    cluster_id: Uuid,
}

impl std::fmt::Debug for PeerTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerTls")
            .field("cluster_id", &self.cluster_id)
            .field("roots", &self.roots.len())
            .field("crls", &self.crls.len())
            .field("identity", &self.identity.is_some())
            .finish()
    }
}

fn config_error(e: impl std::fmt::Display) -> TransportError {
    TransportError::Config(e.to_string())
}

impl PeerTls {
    pub fn new(
        policy: TransportPolicy,
        roots: Vec<CertificateDer<'static>>,
        crls: Vec<CertificateRevocationListDer<'static>>,
        identity: Option<Identity>,
        cluster_id: Uuid,
    ) -> PeerTls {
        PeerTls {
            policy,
            roots,
            crls,
            identity,
            cluster_id,
        }
    }

    pub fn cluster_id(&self) -> Uuid {
        self.cluster_id
    }

    pub fn policy(&self) -> &TransportPolicy {
        &self.policy
    }

    /// The trust bundle.
    pub fn roots(&self) -> &[CertificateDer<'static>] {
        &self.roots
    }

    fn server_config(&self, require_client: bool) -> Result<Arc<ServerConfig>, TransportError> {
        let identity = self
            .identity
            .as_ref()
            .ok_or_else(|| config_error("a listener needs this node's certificate"))?;
        let provider = self.policy.provider().map_err(config_error)?;
        let builder = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(config_error)?;
        let builder = if require_client {
            let verifier = WebPkiClientVerifier::builder_with_provider(
                Arc::new(root_store(&self.roots).map_err(config_error)?),
                provider,
            )
            .with_crls(self.crls.clone())
            .build()
            .map_err(config_error)?;
            builder.with_client_cert_verifier(verifier)
        } else {
            builder.with_no_client_auth()
        };
        let mut config = builder
            .with_single_cert(identity.chain().to_vec(), identity.key())
            .map_err(config_error)?;
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        config.max_early_data_size = 0;
        Ok(Arc::new(config))
    }

    /// The peer listener's configuration: client certificates from the mesh CA required.
    pub fn peer_server_config(&self) -> Result<Arc<ServerConfig>, TransportError> {
        self.server_config(true)
    }

    /// The enrollment listener's configuration: server authentication only.
    pub fn enroll_server_config(&self) -> Result<Arc<ServerConfig>, TransportError> {
        self.server_config(false)
    }

    /// A client presenting this node's certificate when it has one.
    pub fn client_config(&self) -> Result<Arc<ClientConfig>, TransportError> {
        let provider = self.policy.provider().map_err(config_error)?;
        let verifier = WebPkiServerVerifier::builder_with_provider(
            Arc::new(root_store(&self.roots).map_err(config_error)?),
            provider.clone(),
        )
        .with_crls(self.crls.clone())
        .build()
        .map_err(config_error)?;
        let builder = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(config_error)?
            .with_webpki_verifier(verifier);
        let mut config = match &self.identity {
            Some(identity) => builder
                .with_client_auth_cert(identity.chain().to_vec(), identity.key())
                .map_err(config_error)?,
            None => builder.with_no_client_auth(),
        };
        config.resumption = Resumption::disabled();
        config.enable_early_data = false;
        Ok(Arc::new(config))
    }

    /// Checks a completed handshake against the policy and returns the peer's identity when
    /// it presented a certificate.
    fn check_handshake(
        &self,
        conn: &CommonState,
        addr: &str,
    ) -> Result<Option<PeerIdentity>, TransportError> {
        let policy_error = |message: String| TransportError::Policy {
            addr: addr.to_string(),
            message,
        };
        if conn.protocol_version() != Some(rustls::ProtocolVersion::TLSv1_3) {
            return Err(policy_error(format!(
                "protocol {:?}",
                conn.protocol_version()
            )));
        }
        let group = conn.negotiated_key_exchange_group().map(|g| g.name());
        if !group.is_some_and(|g| self.policy.kx_groups.contains(&g)) {
            return Err(policy_error(format!("key exchange {group:?}")));
        }
        let Some(leaf) = conn.peer_certificates().and_then(|chain| chain.first()) else {
            return Ok(None);
        };
        let info = inspect(leaf).map_err(|e| policy_error(e.to_string()))?;
        if info.key != KeyAlgorithm::MlDsa65 || info.signature != SignatureAlgorithm::MlDsa65 {
            return Err(policy_error(format!(
                "certificate key {:?} signed {:?}",
                info.key, info.signature
            )));
        }
        let (node, cluster) =
            identity_uri::parse(&info.uris).ok_or_else(|| TransportError::Identity {
                addr: addr.to_string(),
                message: "the certificate names no node and cluster".into(),
            })?;
        if cluster != self.cluster_id {
            return Err(TransportError::Identity {
                addr: addr.to_string(),
                message: format!("member of cluster {cluster}, not {}", self.cluster_id),
            });
        }
        Ok(Some(PeerIdentity {
            node_id: NodeId::from_uuid(node),
            cluster_id: cluster,
        }))
    }
}

/// Which listener a connection arrived on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listener {
    Peer,
    Enroll,
}

/// Serves `router` on `listener` until `shutdown`. On the peer listener every request carries
/// the caller's [`PeerIdentity`] as an extension, and identities the `authorizer` refuses are
/// disconnected before any request is read. New TLS material (a renewed certificate, a new
/// revocation list) sent on `tls` applies to the next connection.
pub async fn serve(
    listener: TcpListener,
    mut tls: tokio::sync::watch::Receiver<PeerTls>,
    kind: Listener,
    router: Router,
    authorizer: Arc<dyn Authorizer>,
    shutdown: CancellationToken,
) -> Result<(), TransportError> {
    let config_for = |tls: &PeerTls| match kind {
        Listener::Peer => tls.peer_server_config(),
        Listener::Enroll => tls.enroll_server_config(),
    };
    let mut current = Arc::new(tls.borrow_and_update().clone());
    let mut acceptor = TlsAcceptor::from(config_for(&current)?);
    let mut watching = true;
    let router = router.layer(DefaultBodyLimit::max(MAX_BODY_BYTES));
    let slots = match kind {
        Listener::Peer => Slots::new(MAX_PEER_CONNECTIONS, MAX_PEER_CONNECTIONS_PER_IP),
        Listener::Enroll => Slots::new(MAX_ENROLL_CONNECTIONS, MAX_ENROLL_CONNECTIONS_PER_IP),
    };
    loop {
        let (tcp, remote) = tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            changed = tls.changed(), if watching => {
                if changed.is_err() {
                    watching = false;
                    continue;
                }
                let fresh = tls.borrow_and_update().clone();
                match config_for(&fresh) {
                    Ok(config) => {
                        acceptor = TlsAcceptor::from(config);
                        current = Arc::new(fresh);
                    }
                    Err(e) => tracing::warn!(error = %e, ?kind, "new TLS material refused; keeping the old"),
                }
                continue;
            }
            accepted = listener.accept() => match accepted {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!(error = %e, "peer listener accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let Some(permit) = slots.take(remote.ip()) else {
            tracing::warn!(%remote, ?kind, "too many connections (in all, or from this address); refusing one");
            continue;
        };
        let (acceptor, router, tls, authorizer, shutdown) = (
            acceptor.clone(),
            router.clone(),
            current.clone(),
            authorizer.clone(),
            shutdown.clone(),
        );
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = serve_connection(
                tcp,
                remote,
                &acceptor,
                &tls,
                kind,
                router,
                &*authorizer,
                shutdown,
            )
            .await
            {
                tracing::debug!(%remote, ?kind, error = %e, "peer connection closed");
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_connection(
    tcp: TcpStream,
    remote: SocketAddr,
    acceptor: &TlsAcceptor,
    tls: &PeerTls,
    kind: Listener,
    router: Router,
    authorizer: &dyn Authorizer,
    shutdown: CancellationToken,
) -> Result<(), TransportError> {
    let addr = remote.to_string();
    let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
        .await
        .map_err(|_| TransportError::Timeout {
            addr: addr.clone(),
            timeout: HANDSHAKE_TIMEOUT,
        })?
        .map_err(|e| TransportError::Handshake {
            addr: addr.clone(),
            message: e.to_string(),
        })?;
    let identity = tls.check_handshake(stream.get_ref().1, &addr)?;
    let identity = match (kind, identity) {
        (Listener::Peer, Some(identity)) => {
            if !authorizer.authorized(identity.node_id) {
                return Err(TransportError::Identity {
                    addr,
                    message: format!("node {} is revoked or unknown", identity.node_id),
                });
            }
            Some(identity)
        }
        (Listener::Peer, None) => {
            return Err(TransportError::Identity {
                addr,
                message: "no client certificate".into(),
            });
        }
        (Listener::Enroll, _) => None,
    };
    let service = router.map_request(move |mut request: Request<Incoming>| {
        if let Some(identity) = identity {
            request.extensions_mut().insert(identity);
        }
        request.extensions_mut().insert(RemoteAddr(remote));
        request
    });
    // One request per connection (the client opens one per request): a connection never
    // outlives its request, so a slot is never held idle and every request is authorized
    // against the current revocations.
    let connection = hyper::server::conn::http1::Builder::new()
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .keep_alive(false)
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(service));
    tokio::pin!(connection);
    tokio::select! {
        result = connection.as_mut() => result.map_err(|e| TransportError::Http { addr, message: e.to_string() }),
        () = shutdown.cancelled() => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
            Ok(())
        }
    }
}

/// A client for the peer protocol. One TLS connection per request: orchestration calls are
/// infrequent, and a fresh handshake re-verifies the peer every time.
#[derive(Clone)]
pub struct PeerClient {
    tls: Arc<PeerTls>,
    config: Arc<ClientConfig>,
    authorizer: Arc<dyn Authorizer>,
    timeout: Duration,
}

impl PeerClient {
    pub fn new(
        tls: PeerTls,
        authorizer: Arc<dyn Authorizer>,
        timeout: Duration,
    ) -> Result<PeerClient, TransportError> {
        let config = tls.client_config()?;
        Ok(PeerClient {
            tls: Arc::new(tls),
            config,
            authorizer,
            timeout,
        })
    }

    pub async fn get<T: DeserializeOwned>(
        &self,
        addr: &str,
        path: &str,
    ) -> Result<(Option<PeerIdentity>, T), TransportError> {
        self.request(addr, hyper::Method::GET, path, None, None)
            .await
    }

    pub async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        addr: &str,
        path: &str,
        body: &B,
    ) -> Result<(Option<PeerIdentity>, T), TransportError> {
        self.post_as(addr, path, body, None).await
    }

    /// [`PeerClient::post`] with `Authorization: Bearer <token>` (the join token on an
    /// enrollment listener). The header is marked sensitive; the token is never logged.
    pub async fn post_with_bearer<B: Serialize, T: DeserializeOwned>(
        &self,
        addr: &str,
        path: &str,
        body: &B,
        token: &SecretString,
    ) -> Result<(Option<PeerIdentity>, T), TransportError> {
        self.post_as(addr, path, body, Some(token)).await
    }

    async fn post_as<B: Serialize, T: DeserializeOwned>(
        &self,
        addr: &str,
        path: &str,
        body: &B,
        bearer: Option<&SecretString>,
    ) -> Result<(Option<PeerIdentity>, T), TransportError> {
        let body = serde_json::to_vec(body).map_err(|e| TransportError::Http {
            addr: addr.to_string(),
            message: e.to_string(),
        })?;
        self.request(addr, hyper::Method::POST, path, Some(body), bearer)
            .await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        addr: &str,
        method: hyper::Method,
        path: &str,
        body: Option<Vec<u8>>,
        bearer: Option<&SecretString>,
    ) -> Result<(Option<PeerIdentity>, T), TransportError> {
        let timeout = self.timeout;
        let sent = Arc::new(AtomicBool::new(false));
        tokio::time::timeout(
            timeout,
            self.exchange(addr, method, path, body, bearer, sent.clone()),
        )
        .await
        .map_err(|_| {
            let addr = addr.to_string();
            if sent.load(Ordering::Acquire) {
                TransportError::NoAnswer { addr, timeout }
            } else {
                TransportError::Timeout { addr, timeout }
            }
        })?
    }

    async fn exchange<T: DeserializeOwned>(
        &self,
        addr: &str,
        method: hyper::Method,
        path: &str,
        body: Option<Vec<u8>>,
        bearer: Option<&SecretString>,
        sent: Arc<AtomicBool>,
    ) -> Result<(Option<PeerIdentity>, T), TransportError> {
        let http_error = |message: String| TransportError::Http {
            addr: addr.to_string(),
            message,
        };
        let (host, _) = split_host_port(addr).ok_or_else(|| TransportError::Connect {
            addr: addr.to_string(),
            message: "not host:port".into(),
        })?;
        let server_name =
            ServerName::try_from(host.to_string()).map_err(|e| TransportError::Connect {
                addr: addr.to_string(),
                message: e.to_string(),
            })?;
        let tcp = TcpStream::connect(addr)
            .await
            .map_err(|e| TransportError::Connect {
                addr: addr.to_string(),
                message: e.to_string(),
            })?;
        let _ = tcp.set_nodelay(true);
        let stream = TlsConnector::from(self.config.clone())
            .connect(server_name, tcp)
            .await
            .map_err(|e| TransportError::Handshake {
                addr: addr.to_string(),
                message: e.to_string(),
            })?;
        let identity = self.tls.check_handshake(stream.get_ref().1, addr)?;
        if let Some(identity) = identity
            && !self.authorizer.authorized(identity.node_id)
        {
            return Err(TransportError::Identity {
                addr: addr.to_string(),
                message: format!("node {} is revoked or unknown", identity.node_id),
            });
        }
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| http_error(e.to_string()))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(hyper::header::HOST, host)
            .header(hyper::header::ACCEPT, "application/json");
        if body.is_some() {
            request = request.header(hyper::header::CONTENT_TYPE, "application/json");
        }
        if let Some(token) = bearer {
            let mut value = hyper::header::HeaderValue::try_from(format!(
                "Bearer {}",
                token.expose_secret()
            ))
            .map_err(|_| http_error("the bearer token is not a valid header value".into()))?;
            value.set_sensitive(true);
            request = request.header(hyper::header::AUTHORIZATION, value);
        }
        let body = Full::new(Bytes::from(body.unwrap_or_default()));
        // A request without a body is sent with its head.
        if body.is_end_stream() {
            sent.store(true, Ordering::Release);
        }
        let request = request
            .body(SentBody { inner: body, sent })
            .map_err(|e| http_error(e.to_string()))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|e| http_error(e.to_string()))?;
        let status = response.status();
        let bytes = Limited::new(response.into_body(), MAX_BODY_BYTES)
            .collect()
            .await
            .map_err(|e| http_error(e.to_string()))?
            .to_bytes();
        if !status.is_success() {
            let problem: Option<crate::protocol::PeerProblem> = serde_json::from_slice(&bytes).ok();
            return Err(TransportError::Problem {
                addr: addr.to_string(),
                status: status.as_u16(),
                code: problem
                    .as_ref()
                    .map_or_else(String::new, |p| p.code.clone()),
                message: problem.map_or_else(
                    || String::from_utf8_lossy(&bytes).chars().take(200).collect(),
                    |p| p.message,
                ),
            });
        }
        let value = serde_json::from_slice(&bytes).map_err(|e| TransportError::Decode {
            addr: addr.to_string(),
            message: e.to_string(),
        })?;
        Ok((identity, value))
    }
}

/// `host:port`, with IPv6 hosts in brackets.
pub fn split_host_port(addr: &str) -> Option<(&str, u16)> {
    let (host, port) = addr.rsplit_once(':')?;
    let port = port.parse().ok()?;
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    (!host.is_empty()).then_some((host, port))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::protocol::{Hello, PROTOCOL_VERSION, paths};
    use crate::state::Endpoints;
    use axum::Json;
    use axum::routing::{get, post};
    use meshuptime_pqtls::pki::{CertificateAuthority, EndEntitySpec, KeyKind, NodeKey, Validity};
    use std::net::IpAddr;

    pub(crate) struct Mesh {
        pub ca: CertificateAuthority,
        pub cluster: Uuid,
    }

    impl Mesh {
        pub fn new() -> Mesh {
            Mesh {
                ca: CertificateAuthority::generate("mesh", KeyKind::MlDsa65, Validity::days(1))
                    .unwrap(),
                cluster: Uuid::now_v7(),
            }
        }

        /// A node identity of `cluster` for 127.0.0.1; returns it with its serial.
        pub fn node(&self, node: NodeId, cluster: Uuid) -> (Identity, Vec<u8>) {
            let key = NodeKey::generate().unwrap();
            let issued = self
                .ca
                .issue_node(
                    key.spki_der(),
                    &EndEntitySpec {
                        common_name: format!("node-{node}"),
                        ips: vec!["127.0.0.1".parse::<IpAddr>().unwrap()],
                        dns_names: vec![],
                        uris: vec![
                            identity_uri::node(node.as_uuid()),
                            identity_uri::cluster(cluster),
                        ],
                        server_auth: true,
                        client_auth: true,
                    },
                    Validity::days(1),
                )
                .unwrap();
            (
                Identity::from_pem(&issued.pem, key.key_pem()).unwrap(),
                issued.serial,
            )
        }

        pub fn tls(&self, identity: Option<Identity>, crls: Vec<String>) -> PeerTls {
            let crls = crls
                .iter()
                .flat_map(|pem| {
                    CertificateRevocationListDer::pem_slice_iter(pem.as_bytes())
                        .collect::<Result<Vec<_>, _>>()
                        .unwrap()
                })
                .collect();
            PeerTls::new(
                TransportPolicy::approved(),
                vec![self.ca.certificate()],
                crls,
                identity,
                self.cluster,
            )
        }
    }

    use rustls::pki_types::pem::PemObject as _;

    fn new_node() -> NodeId {
        NodeId::from_uuid(Uuid::now_v7())
    }

    fn hello(node: NodeId, cluster: Uuid) -> Hello {
        Hello {
            protocol: PROTOCOL_VERSION,
            cluster_id: cluster,
            node_id: node,
            name: "server".into(),
            role: crate::MemberRole::Full,
            region: "local".into(),
            zone: None,
            endpoints: Endpoints::default(),
            ready: true,
            authority: false,
            credential_generation: 1,
            policy_version: 1,
            app_version: "test".into(),
            crl_number: None,
            peers: vec![],
        }
    }

    /// A router that answers the hello with the caller's node id in `name`.
    fn router(server: NodeId, cluster: Uuid) -> Router {
        Router::new()
            .route(
                paths::HELLO,
                get(
                    move |axum::Extension(peer): axum::Extension<PeerIdentity>| async move {
                        let mut h = hello(server, cluster);
                        h.name = peer.node_id.to_string();
                        Json(h)
                    },
                ),
            )
            .route(
                paths::ENROLL,
                post(|Json(v): Json<serde_json::Value>| async move { Json(v) }),
            )
    }

    pub(crate) async fn start(
        tls: PeerTls,
        kind: Listener,
        router: Router,
        authorizer: Arc<dyn Authorizer>,
    ) -> (String, CancellationToken) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let shutdown = CancellationToken::new();
        let (_tx, rx) = tokio::sync::watch::channel(tls);
        tokio::spawn(serve(
            listener,
            rx,
            kind,
            router,
            authorizer,
            shutdown.clone(),
        ));
        (addr, shutdown)
    }

    fn client(tls: PeerTls) -> PeerClient {
        PeerClient::new(tls, Arc::new(AllowAll), Duration::from_secs(10)).unwrap()
    }

    struct Deny(NodeId);

    impl Authorizer for Deny {
        fn authorized(&self, node: NodeId) -> bool {
            node != self.0
        }
    }

    #[test]
    fn one_address_cannot_take_every_slot() {
        let slots = Slots::new(4, 2);
        let a: IpAddr = "10.0.0.1".parse().unwrap();
        let b: IpAddr = "10.0.0.2".parse().unwrap();
        let a1 = slots.take(a).unwrap();
        let _a2 = slots.take(a).unwrap();
        assert!(
            slots.take(a).is_none(),
            "a third connection from one address"
        );
        let _b1 = slots.take(b).unwrap();
        let _b2 = slots.take(b).unwrap();
        let c: IpAddr = "10.0.0.3".parse().unwrap();
        assert!(slots.take(c).is_none(), "over the listener's total");
        drop(a1);
        assert!(slots.take(a).is_some(), "a slot freed is usable again");
    }

    #[tokio::test]
    async fn a_listener_closes_connections_over_the_per_address_limit() {
        use tokio::io::AsyncReadExt as _;
        let mesh = Mesh::new();
        let (server_identity, _) = mesh.node(new_node(), mesh.cluster);
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Enroll,
            Router::new(),
            Arc::new(AllowAll),
        )
        .await;
        // Idle connections that never handshake hold their slots until the handshake timeout.
        let mut held = Vec::new();
        for _ in 0..MAX_ENROLL_CONNECTIONS_PER_IP {
            held.push(TcpStream::connect(&addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut extra = TcpStream::connect(&addr).await.unwrap();
        let mut buf = [0u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(2), extra.read(&mut buf)).await;
        assert!(
            matches!(closed, Ok(Ok(0)) | Ok(Err(_))),
            "the connection over the limit was kept: {closed:?}"
        );
        let open = tokio::time::timeout(Duration::from_millis(500), held[0].read(&mut buf)).await;
        assert!(
            open.is_err(),
            "a connection within the limit was closed: {open:?}"
        );
        shutdown.cancel();
    }

    #[tokio::test]
    async fn mutual_tls_peer_round_trip_negotiates_the_policy() {
        let mesh = Mesh::new();
        let (server_id, client_id) = (new_node(), new_node());
        let (server_identity, _) = mesh.node(server_id, mesh.cluster);
        let (client_identity, _) = mesh.node(client_id, mesh.cluster);
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Peer,
            router(server_id, mesh.cluster),
            Arc::new(AllowAll),
        )
        .await;
        let (peer, answer): (_, Hello) = client(mesh.tls(Some(client_identity), vec![]))
            .get(&addr, paths::HELLO)
            .await
            .unwrap();
        assert_eq!(
            peer,
            Some(PeerIdentity {
                node_id: server_id,
                cluster_id: mesh.cluster
            })
        );
        // The server saw the client's verified identity.
        assert_eq!(answer.name, client_id.to_string());
        shutdown.cancel();
    }

    #[tokio::test]
    async fn peer_port_refuses_a_client_without_a_certificate() {
        let mesh = Mesh::new();
        let server_id = new_node();
        let (server_identity, _) = mesh.node(server_id, mesh.cluster);
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Peer,
            router(server_id, mesh.cluster),
            Arc::new(AllowAll),
        )
        .await;
        let result: Result<(_, Hello), _> = client(mesh.tls(None, vec![]))
            .get(&addr, paths::HELLO)
            .await;
        assert!(result.is_err(), "{result:?}");
        shutdown.cancel();
    }

    #[tokio::test]
    async fn classical_offer_is_refused() {
        let mesh = Mesh::new();
        let (server_id, client_id) = (new_node(), new_node());
        let (server_identity, _) = mesh.node(server_id, mesh.cluster);
        let (client_identity, _) = mesh.node(client_id, mesh.cluster);
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Peer,
            router(server_id, mesh.cluster),
            Arc::new(AllowAll),
        )
        .await;
        // The same identity, offering only classical key exchange.
        let mut classical = mesh.tls(Some(client_identity), vec![]);
        classical.policy.kx_groups =
            vec![rustls::NamedGroup::X25519, rustls::NamedGroup::secp256r1];
        let result: Result<(_, Hello), _> = client(classical).get(&addr, paths::HELLO).await;
        assert!(
            matches!(result, Err(TransportError::Handshake { .. })),
            "{result:?}"
        );
        shutdown.cancel();
    }

    #[tokio::test]
    async fn enrollment_port_needs_no_client_certificate_but_serves_only_enroll() {
        let mesh = Mesh::new();
        let server_id = new_node();
        let (server_identity, _) = mesh.node(server_id, mesh.cluster);
        let enroll_only = Router::new().route(
            paths::ENROLL,
            post(|Json(v): Json<serde_json::Value>| async move { Json(v) }),
        );
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Enroll,
            enroll_only,
            Arc::new(AllowAll),
        )
        .await;
        let joining = client(mesh.tls(None, vec![]));
        let (peer, echoed): (_, serde_json::Value) = joining
            .post(&addr, paths::ENROLL, &serde_json::json!({"x": 1}))
            .await
            .unwrap();
        assert_eq!(echoed["x"], 1);
        assert_eq!(peer.map(|p| p.node_id), Some(server_id));
        let hello: Result<(_, Hello), _> = joining.get(&addr, paths::HELLO).await;
        assert!(
            matches!(hello, Err(TransportError::Problem { status: 404, .. })),
            "{hello:?}"
        );
        shutdown.cancel();
    }

    /// Accepts TCP connections and holds them without ever speaking: TLS never completes.
    pub(crate) async fn blackhole() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((tcp, _)) = listener.accept().await {
                held.push(tcp);
            }
        });
        addr
    }

    #[tokio::test]
    async fn only_a_request_sent_and_never_answered_is_an_unknown_answer() {
        let mesh = Mesh::new();
        let short =
            |tls| PeerClient::new(tls, Arc::new(AllowAll), Duration::from_millis(500)).unwrap();
        // TLS never completes: the request was never sent.
        let result: Result<(_, serde_json::Value), _> = short(mesh.tls(None, vec![]))
            .post(&blackhole().await, paths::ENROLL, &serde_json::json!({}))
            .await;
        assert!(
            matches!(result, Err(TransportError::Timeout { .. })),
            "{result:?}"
        );
        // The server takes the request and never answers: the answer is unknown.
        let server_id = new_node();
        let (server_identity, _) = mesh.node(server_id, mesh.cluster);
        let silent = Router::new().route(
            paths::ENROLL,
            post(std::future::pending::<Json<serde_json::Value>>),
        );
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Enroll,
            silent,
            Arc::new(AllowAll),
        )
        .await;
        let result: Result<(_, serde_json::Value), _> = short(mesh.tls(None, vec![]))
            .post(&addr, paths::ENROLL, &serde_json::json!({"x": 1}))
            .await;
        assert!(
            matches!(result, Err(TransportError::NoAnswer { .. })),
            "{result:?}"
        );
        shutdown.cancel();
    }

    #[tokio::test]
    async fn revoked_identity_is_refused_by_the_application_check() {
        let mesh = Mesh::new();
        let (server_id, client_id) = (new_node(), new_node());
        let (server_identity, _) = mesh.node(server_id, mesh.cluster);
        let (client_identity, _) = mesh.node(client_id, mesh.cluster);
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Peer,
            router(server_id, mesh.cluster),
            Arc::new(Deny(client_id)),
        )
        .await;
        let result: Result<(_, Hello), _> = client(mesh.tls(Some(client_identity), vec![]))
            .get(&addr, paths::HELLO)
            .await;
        assert!(result.is_err(), "{result:?}");
        // And a client refuses a revoked server the same way.
        let other = new_node();
        let (other_identity, _) = mesh.node(other, mesh.cluster);
        let (addr2, shutdown2) = start(
            mesh.tls(Some(other_identity), vec![]),
            Listener::Peer,
            router(other, mesh.cluster),
            Arc::new(AllowAll),
        )
        .await;
        let (fine_identity, _) = mesh.node(new_node(), mesh.cluster);
        let refusing = PeerClient::new(
            mesh.tls(Some(fine_identity), vec![]),
            Arc::new(Deny(other)),
            Duration::from_secs(10),
        )
        .unwrap();
        let result: Result<(_, Hello), _> = refusing.get(&addr2, paths::HELLO).await;
        assert!(
            matches!(result, Err(TransportError::Identity { .. })),
            "{result:?}"
        );
        shutdown.cancel();
        shutdown2.cancel();
    }

    #[tokio::test]
    async fn client_refuses_a_server_from_another_cluster_or_revoked_by_the_crl() {
        let mesh = Mesh::new();
        let (server_id, client_id) = (new_node(), new_node());
        // Same CA, but the certificate names another cluster.
        let (foreign_identity, _) = mesh.node(server_id, Uuid::now_v7());
        let (client_identity, _) = mesh.node(client_id, mesh.cluster);
        let (addr, shutdown) = start(
            mesh.tls(Some(foreign_identity), vec![]),
            Listener::Enroll,
            router(server_id, mesh.cluster),
            Arc::new(AllowAll),
        )
        .await;
        let result: Result<(_, serde_json::Value), _> = client(mesh.tls(None, vec![]))
            .post(&addr, paths::ENROLL, &serde_json::json!({}))
            .await;
        assert!(
            matches!(result, Err(TransportError::Identity { .. })),
            "{result:?}"
        );
        shutdown.cancel();

        // A server whose certificate the CRL revokes fails the handshake.
        let (server_identity, serial) = mesh.node(server_id, mesh.cluster);
        let crl = mesh.ca.crl(1, &[serial], Validity::days(1)).unwrap();
        let (addr, shutdown) = start(
            mesh.tls(Some(server_identity), vec![]),
            Listener::Peer,
            router(server_id, mesh.cluster),
            Arc::new(AllowAll),
        )
        .await;
        let result: Result<(_, Hello), _> = client(mesh.tls(Some(client_identity), vec![crl]))
            .get(&addr, paths::HELLO)
            .await;
        assert!(
            matches!(result, Err(TransportError::Handshake { .. })),
            "{result:?}"
        );
        shutdown.cancel();
    }

    #[tokio::test]
    async fn new_tls_material_applies_to_the_next_connection() {
        let mesh = Mesh::new();
        let (server_id, client_id) = (new_node(), new_node());
        let (server_identity, _) = mesh.node(server_id, mesh.cluster);
        let (client_identity, client_serial) = mesh.node(client_id, mesh.cluster);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let shutdown = CancellationToken::new();
        let (tx, rx) = tokio::sync::watch::channel(mesh.tls(Some(server_identity.clone()), vec![]));
        tokio::spawn(serve(
            listener,
            rx,
            Listener::Peer,
            router(server_id, mesh.cluster),
            Arc::new(AllowAll),
            shutdown.clone(),
        ));
        let calling = client(mesh.tls(Some(client_identity), vec![]));
        let ok: Result<(_, Hello), _> = calling.get(&addr, paths::HELLO).await;
        assert!(ok.is_ok(), "{ok:?}");
        // The server learns that the client's certificate was revoked.
        let crl = mesh.ca.crl(1, &[client_serial], Validity::days(1)).unwrap();
        tx.send(mesh.tls(Some(server_identity), vec![crl])).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let refused: Result<(_, Hello), _> = calling.get(&addr, paths::HELLO).await;
        assert!(refused.is_err(), "{refused:?}");
        shutdown.cancel();
    }

    #[test]
    fn host_port_splits_ipv4_ipv6_and_names() {
        assert_eq!(split_host_port("10.0.0.1:8790"), Some(("10.0.0.1", 8790)));
        assert_eq!(split_host_port("[::1]:8790"), Some(("::1", 8790)));
        assert_eq!(
            split_host_port("node-a.example:1"),
            Some(("node-a.example", 1))
        );
        assert_eq!(split_host_port("nope"), None);
        assert_eq!(split_host_port(":80"), None);
    }
}
