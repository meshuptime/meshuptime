//! Connects to a gossip endpoint with a chosen offer and reports what was negotiated.
//!
//! "Accepted" is protocol-level evidence: the server sent HANDSHAKE_DONE, which a QUIC server
//! does only after it has verified the client's certificate and Finished. "Refused" means the
//! handshake failed or the server closed the connection. Anything else is inconclusive, which
//! callers treat as a failure.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::QuicClientConfig;
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::pki_types::CertificateDer;
use rustls::{NamedGroup, SignatureScheme};

use crate::certinfo::{CertificateInfo, inspect};
use crate::pki::Identity;
use crate::policy::{PolicyError, TransportPolicy, restricted_provider, root_store};
use crate::record::{
    AnySchemeKey, InsistingClientCert, RecordingServerVerifier, RecordingSessionStore, SharedLog,
    lock,
};
use rustls::sign::CertifiedKey;

/// Classical key exchange groups: what a client without post-quantum support offers.
pub const CLASSICAL_KX_GROUPS: [NamedGroup; 3] = [
    NamedGroup::X25519,
    NamedGroup::secp256r1,
    NamedGroup::secp384r1,
];

/// Classical signature schemes: what a client without post-quantum support accepts.
pub const CLASSICAL_SIGNATURE_SCHEMES: [SignatureScheme; 5] = [
    SignatureScheme::ECDSA_NISTP256_SHA256,
    SignatureScheme::ECDSA_NISTP384_SHA384,
    SignatureScheme::ED25519,
    SignatureScheme::RSA_PSS_SHA256,
    SignatureScheme::RSA_PKCS1_SHA256,
];

/// After HANDSHAKE_DONE, how long to wait for session tickets, which a server sends right
/// after the handshake.
const TICKET_WAIT: Duration = Duration::from_millis(200);

/// What a probe offers.
#[derive(Clone, Debug)]
pub struct Offer {
    pub kx_groups: Vec<NamedGroup>,
    pub signature_schemes: Vec<SignatureScheme>,
    pub client_identity: Option<Identity>,
    pub server_roots: Vec<CertificateDer<'static>>,
    /// Present the client certificate and sign with its key's own scheme even when the server's
    /// CertificateRequest does not allow it, as a hostile client would.
    pub insist_on_client_certificate: bool,
}

impl Offer {
    /// Exactly the policy's algorithms.
    pub fn policy(
        policy: &TransportPolicy,
        client_identity: Option<Identity>,
        server_roots: Vec<CertificateDer<'static>>,
    ) -> Offer {
        Offer {
            kx_groups: policy.kx_groups.clone(),
            signature_schemes: policy.signature_schemes.clone(),
            client_identity,
            server_roots,
            insist_on_client_certificate: false,
        }
    }

    pub fn insisting_on_client_certificate(mut self) -> Offer {
        self.insist_on_client_certificate = true;
        self
    }

    pub fn with_kx_groups(mut self, groups: &[NamedGroup]) -> Offer {
        self.kx_groups = groups.to_vec();
        self
    }

    pub fn with_signature_schemes(mut self, schemes: &[SignatureScheme]) -> Offer {
        self.signature_schemes = schemes.to_vec();
        self
    }

    pub fn with_client_identity(mut self, identity: Option<Identity>) -> Offer {
        self.client_identity = identity;
        self
    }

    pub fn with_server_roots(mut self, roots: Vec<CertificateDer<'static>>) -> Offer {
        self.server_roots = roots;
        self
    }
}

/// What a handshake negotiated, as far as the client could see it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Negotiated {
    /// The server's key share group (QUIC is TLS 1.3 only, so a group was always negotiated
    /// when this is set).
    pub kx_group: Option<NamedGroup>,
    /// The scheme of the server's CertificateVerify.
    pub server_signature: Option<SignatureScheme>,
    pub server_certificate: Option<CertificateInfo>,
    pub tickets_issued: usize,
    /// The server sent HANDSHAKE_DONE.
    pub handshake_confirmed: bool,
    /// Why the client's verifier refused the server, if it did.
    pub verify_errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accepted,
    Refused(String),
    Inconclusive(String),
}

#[derive(Clone, Debug)]
pub struct ProbeReport {
    pub verdict: Verdict,
    pub negotiated: Negotiated,
}

impl ProbeReport {
    pub fn accepted(&self) -> bool {
        self.verdict == Verdict::Accepted
    }

    pub fn refused(&self) -> bool {
        matches!(self.verdict, Verdict::Refused(_))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error("TLS client configuration: {0}")]
    Tls(#[from] rustls::Error),
    #[error("binding the probe endpoint: {0}")]
    Bind(#[source] std::io::Error),
    #[error("starting the connection: {0}")]
    Connect(#[from] quinn::ConnectError),
}

/// Connects to `addr` as `server_name` (Corrosion peers are named by IP address) with `offer`.
pub async fn probe(
    addr: SocketAddr,
    server_name: &str,
    offer: &Offer,
    timeout: Duration,
) -> Result<ProbeReport, ProbeError> {
    let log = SharedLog::default();
    let provider = restricted_provider(&offer.kx_groups, &offer.signature_schemes)?;
    let inner = WebPkiServerVerifier::builder_with_provider(
        Arc::new(root_store(&offer.server_roots)?),
        provider.clone(),
    )
    .build()
    .map_err(PolicyError::from)?;
    // The recording verifier delegates every decision to `inner`.
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(RecordingServerVerifier {
            inner,
            log: log.clone(),
        }));
    let mut tls = match &offer.client_identity {
        Some(identity) if offer.insist_on_client_certificate => {
            let key = provider_key(identity)?;
            builder.with_client_cert_resolver(Arc::new(InsistingClientCert(Arc::new(
                CertifiedKey::new(identity.chain().to_vec(), Arc::new(AnySchemeKey(key))),
            ))))
        }
        Some(identity) => {
            builder.with_client_auth_cert(identity.chain().to_vec(), identity.key())?
        }
        None => builder.with_no_client_auth(),
    };
    tls.resumption = Resumption::store(Arc::new(RecordingSessionStore { log: log.clone() }));
    tls.enable_early_data = false;
    let config = quinn::ClientConfig::new(Arc::new(
        QuicClientConfig::try_from(tls).map_err(PolicyError::from)?,
    ));

    let endpoint = quinn::Endpoint::client(bind_addr(addr)).map_err(ProbeError::Bind)?;
    let outcome = run(&endpoint, config, addr, server_name, timeout).await;
    endpoint.close(0u32.into(), b"probe done");
    let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
    let (verdict, handshake_confirmed) = outcome?;

    let log = lock(&log).clone();
    Ok(ProbeReport {
        verdict,
        negotiated: Negotiated {
            kx_group: log.kx_group,
            server_signature: log.server_signature,
            server_certificate: log
                .server_certificate
                .as_ref()
                .and_then(|cert| inspect(cert).ok()),
            tickets_issued: log.tickets,
            handshake_confirmed,
            verify_errors: log.verify_errors,
        },
    })
}

/// Loads any key type: the restriction lies in what the server accepts, not in what a probe can
/// present.
fn provider_key(identity: &Identity) -> Result<Arc<dyn rustls::sign::SigningKey>, ProbeError> {
    Ok(rustls::crypto::aws_lc_rs::default_provider()
        .key_provider
        .load_private_key(identity.key())?)
}

fn bind_addr(target: SocketAddr) -> SocketAddr {
    let ip = match (target.ip(), target.ip().is_loopback()) {
        (IpAddr::V4(_), true) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        (IpAddr::V4(_), false) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        (IpAddr::V6(_), true) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        (IpAddr::V6(_), false) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    SocketAddr::new(ip, 0)
}

async fn run(
    endpoint: &quinn::Endpoint,
    config: quinn::ClientConfig,
    addr: SocketAddr,
    server_name: &str,
    timeout: Duration,
) -> Result<(Verdict, bool), ProbeError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let connecting = endpoint.connect_with(config, addr, server_name)?;
    let conn = match tokio::time::timeout_at(deadline, connecting).await {
        Err(_) => {
            return Ok((
                Verdict::Inconclusive("no handshake before the deadline".into()),
                false,
            ));
        }
        Ok(Err(e)) => return Ok((Verdict::Refused(e.to_string()), false)),
        Ok(Ok(conn)) => conn,
    };
    loop {
        if conn.stats().frame_rx.handshake_done > 0 {
            tokio::time::sleep(TICKET_WAIT).await;
            let verdict = match conn.close_reason() {
                Some(reason) => Verdict::Refused(reason.to_string()),
                None => Verdict::Accepted,
            };
            conn.close(0u32.into(), b"probe done");
            return Ok((verdict, true));
        }
        if let Some(reason) = conn.close_reason() {
            return Ok((Verdict::Refused(reason.to_string()), false));
        }
        tokio::select! {
            _ = conn.closed() => {}
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            _ = tokio::time::sleep_until(deadline) => {
                conn.close(0u32.into(), b"probe timed out");
                return Ok((
                    Verdict::Inconclusive(
                        "the server neither confirmed nor closed the connection".into(),
                    ),
                    false,
                ));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::certinfo::KeyAlgorithm;
    use crate::pki::{CertificateAuthority, KeyKind, Validity};
    use crate::policy::Violation;
    use rustls::server::WebPkiClientVerifier;

    pub(crate) struct Mesh {
        pub ca: CertificateAuthority,
        pub server: Identity,
        pub client: Identity,
    }

    pub(crate) fn mesh() -> Mesh {
        let ca =
            CertificateAuthority::generate("mesh", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let server = ca
            .issue_server(
                "node-a",
                &["127.0.0.1".parse().unwrap()],
                KeyKind::MlDsa65,
                Validity::days(1),
            )
            .unwrap();
        let client = ca
            .issue_client("node-b", KeyKind::MlDsa65, Validity::days(1))
            .unwrap();
        Mesh { ca, server, client }
    }

    pub(crate) struct TestServer {
        pub addr: SocketAddr,
        _endpoint: quinn::Endpoint,
    }

    /// Accepts every connection attempt and holds connections open until the client closes.
    pub(crate) fn serve(config: quinn::ServerConfig) -> TestServer {
        let endpoint = quinn::Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = endpoint.local_addr().unwrap();
        let accept = endpoint.clone();
        tokio::spawn(async move {
            while let Some(incoming) = accept.accept().await {
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        conn.closed().await;
                    }
                });
            }
        });
        TestServer {
            addr,
            _endpoint: endpoint,
        }
    }

    fn policy_server(mesh: &Mesh) -> TestServer {
        serve(
            TransportPolicy::approved()
                .server_config(&mesh.server, &[mesh.ca.certificate()])
                .unwrap(),
        )
    }

    /// A server with rustls's defaults: every aws-lc-rs group and scheme, session tickets.
    fn unrestricted_server(mesh: &Mesh) -> TestServer {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(root_store(&[mesh.ca.certificate()]).unwrap()),
            provider.clone(),
        )
        .build()
        .unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(mesh.server.chain().to_vec(), mesh.server.key())
            .unwrap();
        serve(quinn::ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap(),
        )))
    }

    fn approved(mesh: &Mesh) -> Offer {
        Offer::policy(
            &TransportPolicy::approved(),
            Some(mesh.client.clone()),
            vec![mesh.ca.certificate()],
        )
    }

    async fn run_probe(server: &TestServer, offer: &Offer) -> ProbeReport {
        probe(server.addr, "127.0.0.1", offer, Duration::from_secs(5))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn approved_offer_is_accepted_and_negotiates_the_policy() {
        let mesh = mesh();
        let server = policy_server(&mesh);
        let report = run_probe(&server, &approved(&mesh)).await;
        assert_eq!(report.verdict, Verdict::Accepted, "{report:?}");
        let n = &report.negotiated;
        assert_eq!(n.kx_group, Some(NamedGroup::X25519MLKEM768));
        assert_eq!(n.server_signature, Some(SignatureScheme::ML_DSA_65));
        assert_eq!(
            n.server_certificate.as_ref().map(|c| c.key.clone()),
            Some(KeyAlgorithm::MlDsa65)
        );
        assert_eq!(n.tickets_issued, 0);
        assert!(TransportPolicy::approved().check(n).is_empty(), "{n:?}");
    }

    #[tokio::test]
    async fn classical_key_exchange_is_refused() {
        let mesh = mesh();
        let offer = approved(&mesh).with_kx_groups(&CLASSICAL_KX_GROUPS);
        let report = run_probe(&policy_server(&mesh), &offer).await;
        assert!(report.refused(), "{report:?}");

        // Control: a server with rustls's defaults accepts it, and the check notices.
        let report = run_probe(&unrestricted_server(&mesh), &offer).await;
        assert!(report.accepted(), "{report:?}");
        assert_eq!(report.negotiated.kx_group, Some(NamedGroup::X25519));
        assert!(
            TransportPolicy::approved()
                .check(&report.negotiated)
                .contains(&Violation::KxGroup(Some(NamedGroup::X25519)))
        );
    }

    #[tokio::test]
    async fn classical_signature_schemes_are_refused() {
        let mesh = mesh();
        let offer = approved(&mesh).with_signature_schemes(&CLASSICAL_SIGNATURE_SCHEMES);
        assert!(
            run_probe(&policy_server(&mesh), &offer).await.refused(),
            "a client that cannot verify ML-DSA-65 never completes a handshake"
        );
    }

    #[tokio::test]
    async fn unauthenticated_client_is_refused() {
        let mesh = mesh();
        let offer = approved(&mesh).with_client_identity(None);
        let report = run_probe(&policy_server(&mesh), &offer).await;
        assert!(report.refused(), "{report:?}");
        assert!(!report.negotiated.handshake_confirmed);
    }

    #[tokio::test]
    async fn client_from_an_untrusted_ca_is_refused() {
        let mesh = mesh();
        let other =
            CertificateAuthority::generate("other", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let stranger = other
            .issue_client("stranger", KeyKind::MlDsa65, Validity::days(1))
            .unwrap();
        let offer = approved(&mesh).with_client_identity(Some(stranger));
        assert!(run_probe(&policy_server(&mesh), &offer).await.refused());
    }

    #[tokio::test]
    async fn classical_client_certificates_are_refused() {
        let mesh = mesh();
        // An ECDSA key, even under the mesh CA's ML-DSA signature.
        let ecdsa_leaf = mesh
            .ca
            .issue_client("ecdsa", KeyKind::EcdsaP256, Validity::days(1))
            .unwrap();
        let offer = approved(&mesh).with_client_identity(Some(ecdsa_leaf.clone()));
        assert!(run_probe(&policy_server(&mesh), &offer).await.refused());

        // A wholly classical chain.
        let classical =
            CertificateAuthority::generate("classical", KeyKind::EcdsaP256, Validity::days(1))
                .unwrap();
        let classical_leaf = classical
            .issue_client("classical", KeyKind::EcdsaP256, Validity::days(1))
            .unwrap();
        let offer = approved(&mesh).with_client_identity(Some(classical_leaf.clone()));
        assert!(run_probe(&policy_server(&mesh), &offer).await.refused());

        // Presented anyway, the server's verifier refuses both: the mesh-signed ECDSA leaf at
        // its CertificateVerify, the classical chain at the certificate.
        for leaf in [ecdsa_leaf.clone(), classical_leaf] {
            let offer = approved(&mesh)
                .with_client_identity(Some(leaf))
                .insisting_on_client_certificate();
            let report = run_probe(&policy_server(&mesh), &offer).await;
            assert!(report.refused(), "{report:?}");
            let Verdict::Refused(reason) = &report.verdict else {
                unreachable!()
            };
            assert!(!reason.contains("peer sent no certificates"), "{reason}");
        }

        // Control: rustls's defaults accept the mesh-signed ECDSA leaf, so the insisting client
        // really delivers a usable classical certificate.
        let offer = approved(&mesh)
            .with_client_identity(Some(ecdsa_leaf))
            .insisting_on_client_certificate();
        let report = run_probe(&unrestricted_server(&mesh), &offer).await;
        assert!(report.accepted(), "{report:?}");
    }

    #[tokio::test]
    async fn server_from_an_untrusted_ca_is_refused_by_the_client() {
        let mesh = mesh();
        let other =
            CertificateAuthority::generate("other", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let offer = approved(&mesh).with_server_roots(vec![other.certificate()]);
        let report = run_probe(&policy_server(&mesh), &offer).await;
        assert!(report.refused(), "{report:?}");
        assert!(
            report
                .negotiated
                .verify_errors
                .iter()
                .any(|e| e.starts_with("server certificate")),
            "{report:?}"
        );
    }

    #[tokio::test]
    async fn classical_first_offer_still_negotiates_x25519mlkem768() {
        let mesh = mesh();
        let offer =
            approved(&mesh).with_kx_groups(&[NamedGroup::X25519, NamedGroup::X25519MLKEM768]);
        let report = run_probe(&policy_server(&mesh), &offer).await;
        assert!(report.accepted(), "{report:?}");
        assert_eq!(report.negotiated.kx_group, Some(NamedGroup::X25519MLKEM768));
    }

    #[tokio::test]
    async fn tickets_are_detected() {
        let mesh = mesh();
        // rustls's default server issues session tickets; the policy server issues none.
        let report = run_probe(&unrestricted_server(&mesh), &approved(&mesh)).await;
        assert!(report.accepted(), "{report:?}");
        assert!(report.negotiated.tickets_issued > 0, "{report:?}");
        assert!(
            TransportPolicy::approved()
                .check(&report.negotiated)
                .iter()
                .any(|v| matches!(v, Violation::TicketsIssued(_)))
        );
    }
}
