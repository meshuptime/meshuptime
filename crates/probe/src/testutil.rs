//! Test helpers: fixed name lookups and a resolver that may reach loopback.

use crate::policy::TargetPolicy;
use crate::resolve::{GuardedResolver, LookupError, NameLookup};
use futures::future::BoxFuture;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;

pub struct StaticLookup(pub BTreeMap<String, Result<Vec<IpAddr>, LookupError>>);

impl NameLookup for StaticLookup {
    fn lookup_ip<'a>(&'a self, host: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>, LookupError>> {
        // A resolver that never answers.
        if host == "hang.test" {
            return Box::pin(futures::future::pending());
        }
        let answer = self
            .0
            .get(host)
            .cloned()
            .unwrap_or(Err(LookupError::NoSuchName));
        Box::pin(async move { answer })
    }
}

/// Loopback allowed (test servers live there); `internal.test` → 10.0.0.1 (refused);
/// `local.test` → 127.0.0.1.
pub fn loopback_resolver() -> GuardedResolver {
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    GuardedResolver::new(
        TargetPolicy::allowing(vec!["127.0.0.0/8".parse().unwrap()]),
        Arc::new(StaticLookup(
            [
                ("internal.test".to_string(), Ok(vec![ip("10.0.0.1")])),
                ("local.test".to_string(), Ok(vec![ip("127.0.0.1")])),
            ]
            .into_iter()
            .collect(),
        )),
    )
}

use hickory_resolver::proto::op::{Message, MessageType, OpCode, ResponseCode};
use hickory_resolver::proto::rr::{Name, RData, Record};
use std::net::SocketAddr;
use std::str::FromStr;

/// A tiny authoritative DNS server on 127.0.0.1 (UDP) answering from `records`. Unknown
/// names get NXDOMAIN; known names without records of the asked type, an empty answer.
pub async fn dns_server(records: Vec<(&'static str, RData)>) -> SocketAddr {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let records: Vec<(Name, RData)> = records
        .into_iter()
        .map(|(n, d)| (Name::from_str(n).unwrap(), d))
        .collect();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        loop {
            let Ok((len, peer)) = socket.recv_from(&mut buf).await else {
                continue;
            };
            let Ok(query) = Message::from_vec(&buf[..len]) else {
                continue;
            };
            let mut response =
                Message::new(query.metadata.id, MessageType::Response, OpCode::Query);
            response.metadata.recursion_desired = query.metadata.recursion_desired;
            response.metadata.recursion_available = true;
            for q in &query.queries {
                response.add_query(q.clone());
                let known = records.iter().any(|(n, _)| n == q.name());
                if !known {
                    response.metadata.response_code = ResponseCode::NXDomain;
                }
                for (name, data) in &records {
                    if name == q.name() && data.record_type() == q.query_type() {
                        response.add_answer(Record::from_rdata(name.clone(), 60, data.clone()));
                    }
                }
            }
            if let Ok(bytes) = response.to_vec() {
                let _ = socket.send_to(&bytes, peer).await;
            }
        }
    });
    addr
}

/// A TLS server on 127.0.0.1 presenting `chain` (leaf first) for `key`; it completes
/// handshakes and closes.
pub async fn tls_server(
    chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
) -> SocketAddr {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                continue;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let _ = acceptor.accept(tcp).await;
            });
        }
    });
    addr
}

/// A test CA and a leaf for `localhost`/127.0.0.1 valid `days` more days (negative: expired).
pub fn test_pki(
    days: i64,
) -> (
    rustls::pki_types::CertificateDer<'static>,
    Vec<rustls::pki_types::CertificateDer<'static>>,
    rustls::pki_types::PrivateKeyDer<'static>,
) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, SanType};
    let now = time_now();
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.not_before = now - std::time::Duration::from_secs(10 * 86_400);
    ca_params.not_after = now + std::time::Duration::from_secs(400 * 86_400);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    leaf.subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().unwrap()));
    leaf.not_before = now - std::time::Duration::from_secs(5 * 86_400);
    leaf.not_after = if days >= 0 {
        now + std::time::Duration::from_secs(u64::try_from(days).unwrap() * 86_400 + 3_600)
    } else {
        now - std::time::Duration::from_secs(u64::try_from(-days).unwrap() * 86_400)
    };
    let leaf = leaf.signed_by(&leaf_key, &issuer).unwrap();
    (
        ca.der().clone(),
        vec![leaf.der().clone()],
        rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
    )
}

fn time_now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}
