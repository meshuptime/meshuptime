//! The approved transport policy (user decision, 2026-12-05):
//! - TLS 1.3 only;
//! - key exchange X25519MLKEM768 only;
//! - authentication ML-DSA-65 only, for the CA, servers and clients;
//! - mandatory mutual authentication;
//! - no session tickets or resumption, and so no 0-RTT.
//!
//! It is expressed three ways: rustls/quinn configurations for our own endpoints, the
//! `gossip.tls` settings of the patched Corrosion, and [`TransportPolicy::check`] over what a live
//! endpoint actually negotiated.

use std::sync::{Arc, Mutex, PoisonError};

use quinn::crypto::rustls::{NoInitialCipherSuite, QuicClientConfig, QuicServerConfig};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::crypto::{CryptoProvider, SupportedKxGroup, WebPkiSupportedAlgorithms, aws_lc_rs};
use rustls::pki_types::CertificateDer;
use rustls::server::{NoServerSessionStorage, WebPkiClientVerifier};
use rustls::{NamedGroup, RootCertStore, SignatureScheme};

use crate::certinfo::{KeyAlgorithm, SignatureAlgorithm};
use crate::pki::Identity;
use crate::probe::Negotiated;

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("no key exchange groups")]
    NoKxGroups,
    #[error("no signature schemes")]
    NoSignatureSchemes,
    #[error("key exchange group {0:?} is not available")]
    UnsupportedGroup(NamedGroup),
    #[error("signature scheme {0:?} is not available")]
    UnsupportedScheme(SignatureScheme),
    #[error("TLS configuration: {0}")]
    Tls(#[from] rustls::Error),
    #[error("certificate verifier: {0}")]
    Verifier(#[from] rustls::server::VerifierBuilderError),
    #[error("QUIC: {0}")]
    Quic(#[from] NoInitialCipherSuite),
}

/// A transport policy: the only key exchange groups and signature schemes a connection may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportPolicy {
    /// Recorded with every check; peers will exchange it during orchestration.
    pub version: u32,
    pub kx_groups: Vec<NamedGroup>,
    pub signature_schemes: Vec<SignatureScheme>,
}

/// A way a negotiated handshake falls short of the policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// The server never confirmed the handshake (no HANDSHAKE_DONE).
    NotConfirmed,
    KxGroup(Option<NamedGroup>),
    ServerSignature(Option<SignatureScheme>),
    ServerCertificateKey(Option<KeyAlgorithm>),
    ServerCertificateSignature(Option<SignatureAlgorithm>),
    TicketsIssued(usize),
}

impl TransportPolicy {
    /// X25519MLKEM768 and ML-DSA-65.
    pub fn approved() -> TransportPolicy {
        TransportPolicy {
            version: 1,
            kx_groups: vec![NamedGroup::X25519MLKEM768],
            signature_schemes: vec![SignatureScheme::ML_DSA_65],
        }
    }

    /// The patched Corrosion's `gossip.tls.kx_groups`.
    pub fn corrosion_kx_groups(&self) -> Vec<String> {
        self.kx_groups.iter().map(|g| group_name(*g)).collect()
    }

    /// The patched Corrosion's `gossip.tls.signature_schemes`.
    pub fn corrosion_signature_schemes(&self) -> Vec<String> {
        self.signature_schemes
            .iter()
            .map(|s| scheme_name(*s))
            .collect()
    }

    /// The aws-lc-rs provider restricted to this policy.
    pub fn provider(&self) -> Result<Arc<CryptoProvider>, PolicyError> {
        restricted_provider(&self.kx_groups, &self.signature_schemes)
    }

    /// A QUIC server: TLS 1.3, client certificates from `client_roots` required, no session
    /// tickets, no early data.
    pub fn server_config(
        &self,
        identity: &Identity,
        client_roots: &[CertificateDer<'static>],
    ) -> Result<quinn::ServerConfig, PolicyError> {
        let provider = self.provider()?;
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(root_store(client_roots)?),
            provider.clone(),
        )
        .build()?;
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(identity.chain().to_vec(), identity.key())?;
        tls.session_storage = Arc::new(NoServerSessionStorage {});
        tls.send_tls13_tickets = 0;
        tls.max_early_data_size = 0;
        Ok(quinn::ServerConfig::with_crypto(Arc::new(
            QuicServerConfig::try_from(tls)?,
        )))
    }

    /// A QUIC client presenting `identity`: TLS 1.3, servers verified against `server_roots`, no
    /// resumption, no early data.
    pub fn client_config(
        &self,
        identity: &Identity,
        server_roots: &[CertificateDer<'static>],
    ) -> Result<quinn::ClientConfig, PolicyError> {
        let provider = self.provider()?;
        let verifier = WebPkiServerVerifier::builder_with_provider(
            Arc::new(root_store(server_roots)?),
            provider.clone(),
        )
        .build()?;
        let mut tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_webpki_verifier(verifier)
            .with_client_auth_cert(identity.chain().to_vec(), identity.key())?;
        tls.resumption = Resumption::disabled();
        tls.enable_early_data = false;
        Ok(quinn::ClientConfig::new(Arc::new(
            QuicClientConfig::try_from(tls)?,
        )))
    }

    /// Checks what a live handshake negotiated; empty when it satisfies the policy.
    pub fn check(&self, negotiated: &Negotiated) -> Vec<Violation> {
        let mut violations = Vec::new();
        if !negotiated.handshake_confirmed {
            violations.push(Violation::NotConfirmed);
        }
        if !negotiated
            .kx_group
            .is_some_and(|g| self.kx_groups.contains(&g))
        {
            violations.push(Violation::KxGroup(negotiated.kx_group));
        }
        if !negotiated
            .server_signature
            .is_some_and(|s| self.signature_schemes.contains(&s))
        {
            violations.push(Violation::ServerSignature(negotiated.server_signature));
        }
        let cert = negotiated.server_certificate.as_ref();
        let keys: Vec<KeyAlgorithm> = self
            .signature_schemes
            .iter()
            .filter_map(|s| certificate_algorithms(*s).map(|(key, _)| key))
            .collect();
        let signatures: Vec<SignatureAlgorithm> = self
            .signature_schemes
            .iter()
            .filter_map(|s| certificate_algorithms(*s).map(|(_, sig)| sig))
            .collect();
        if !cert.is_some_and(|c| keys.contains(&c.key)) {
            violations.push(Violation::ServerCertificateKey(cert.map(|c| c.key.clone())));
        }
        if !cert.is_some_and(|c| signatures.contains(&c.signature)) {
            violations.push(Violation::ServerCertificateSignature(
                cert.map(|c| c.signature.clone()),
            ));
        }
        if negotiated.tickets_issued > 0 {
            violations.push(Violation::TicketsIssued(negotiated.tickets_issued));
        }
        violations
    }
}

/// The certificate key and signature algorithms that go with a TLS signature scheme, for the
/// schemes a policy may name.
fn certificate_algorithms(scheme: SignatureScheme) -> Option<(KeyAlgorithm, SignatureAlgorithm)> {
    match scheme {
        SignatureScheme::ML_DSA_44 => Some((KeyAlgorithm::MlDsa44, SignatureAlgorithm::MlDsa44)),
        SignatureScheme::ML_DSA_65 => Some((KeyAlgorithm::MlDsa65, SignatureAlgorithm::MlDsa65)),
        SignatureScheme::ML_DSA_87 => Some((KeyAlgorithm::MlDsa87, SignatureAlgorithm::MlDsa87)),
        _ => None,
    }
}

/// The IANA name of a group, as the patched Corrosion reads it.
pub fn group_name(group: NamedGroup) -> String {
    match group {
        NamedGroup::X25519MLKEM768 => "X25519MLKEM768".into(),
        NamedGroup::secp256r1MLKEM768 => "SecP256r1MLKEM768".into(),
        NamedGroup::MLKEM768 => "MLKEM768".into(),
        NamedGroup::MLKEM1024 => "MLKEM1024".into(),
        NamedGroup::X25519 => "x25519".into(),
        NamedGroup::secp256r1 => "secp256r1".into(),
        NamedGroup::secp384r1 => "secp384r1".into(),
        other => format!("{other:?}"),
    }
}

/// The name of a scheme, as the patched Corrosion reads it.
pub fn scheme_name(scheme: SignatureScheme) -> String {
    match scheme {
        SignatureScheme::ML_DSA_44 => "ML-DSA-44".into(),
        SignatureScheme::ML_DSA_65 => "ML-DSA-65".into(),
        SignatureScheme::ML_DSA_87 => "ML-DSA-87".into(),
        SignatureScheme::ECDSA_NISTP256_SHA256 => "ecdsa_secp256r1_sha256".into(),
        SignatureScheme::ECDSA_NISTP384_SHA384 => "ecdsa_secp384r1_sha384".into(),
        SignatureScheme::ECDSA_NISTP521_SHA512 => "ecdsa_secp521r1_sha512".into(),
        SignatureScheme::ED25519 => "ed25519".into(),
        other => format!("{other:?}"),
    }
}

/// An aws-lc-rs key exchange group by name.
pub fn kx_group(group: NamedGroup) -> Option<&'static dyn SupportedKxGroup> {
    aws_lc_rs::ALL_KX_GROUPS
        .iter()
        .copied()
        .find(|g| g.name() == group)
}

/// The aws-lc-rs provider, offering and accepting only `groups` and `schemes`.
pub fn restricted_provider(
    groups: &[NamedGroup],
    schemes: &[SignatureScheme],
) -> Result<Arc<CryptoProvider>, PolicyError> {
    if groups.is_empty() {
        return Err(PolicyError::NoKxGroups);
    }
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = groups
        .iter()
        .map(|g| kx_group(*g).ok_or(PolicyError::UnsupportedGroup(*g)))
        .collect::<Result<_, _>>()?;
    provider.signature_verification_algorithms = verification_algorithms(schemes)?;
    Ok(Arc::new(provider))
}

/// rustls takes `'static` verification tables, so each distinct scheme list is built once per
/// process and kept: a handful of small tables at most.
fn verification_algorithms(
    schemes: &[SignatureScheme],
) -> Result<WebPkiSupportedAlgorithms, PolicyError> {
    type Tables = Vec<(Vec<SignatureScheme>, WebPkiSupportedAlgorithms)>;
    static TABLES: Mutex<Tables> = Mutex::new(Vec::new());
    if schemes.is_empty() {
        return Err(PolicyError::NoSignatureSchemes);
    }
    let mut tables = TABLES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, table)) = tables.iter().find(|(key, _)| key == schemes) {
        return Ok(*table);
    }
    let supported = aws_lc_rs::default_provider().signature_verification_algorithms;
    let mut mapping = Vec::with_capacity(schemes.len());
    for scheme in schemes {
        let entry = supported
            .mapping
            .iter()
            .find(|(s, _)| s == scheme)
            .ok_or(PolicyError::UnsupportedScheme(*scheme))?;
        mapping.push(*entry);
    }
    let mut all: Vec<&'static dyn rustls::pki_types::SignatureVerificationAlgorithm> = Vec::new();
    for (_, algs) in &mapping {
        for alg in algs.iter() {
            if !all.iter().any(|known| std::ptr::addr_eq(*known, *alg)) {
                all.push(*alg);
            }
        }
    }
    let table = WebPkiSupportedAlgorithms {
        all: Vec::leak(all),
        mapping: Vec::leak(mapping),
    };
    tables.push((schemes.to_vec(), table));
    Ok(table)
}

pub fn root_store(roots: &[CertificateDer<'static>]) -> Result<RootCertStore, PolicyError> {
    let mut store = RootCertStore::empty();
    for root in roots {
        store.add(root.clone())?;
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_policy_is_x25519mlkem768_and_ml_dsa_65_only() {
        let policy = TransportPolicy::approved();
        let provider = policy.provider().unwrap();
        let groups: Vec<_> = provider.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(groups, [NamedGroup::X25519MLKEM768]);
        let schemes: Vec<_> = provider
            .signature_verification_algorithms
            .mapping
            .iter()
            .map(|(s, _)| *s)
            .collect();
        assert_eq!(schemes, [SignatureScheme::ML_DSA_65]);
        assert_eq!(provider.signature_verification_algorithms.all.len(), 1);
        assert_eq!(policy.corrosion_kx_groups(), ["X25519MLKEM768"]);
        assert_eq!(policy.corrosion_signature_schemes(), ["ML-DSA-65"]);
    }

    #[test]
    fn verification_tables_are_shared() {
        let a = verification_algorithms(&[SignatureScheme::ML_DSA_65]).unwrap();
        let b = verification_algorithms(&[SignatureScheme::ML_DSA_65]).unwrap();
        assert!(std::ptr::eq(a.mapping, b.mapping));
    }

    #[test]
    fn empty_or_unknown_algorithms_are_errors() {
        assert!(matches!(
            restricted_provider(&[], &[SignatureScheme::ML_DSA_65]),
            Err(PolicyError::NoKxGroups)
        ));
        assert!(matches!(
            restricted_provider(&[NamedGroup::X25519MLKEM768], &[]),
            Err(PolicyError::NoSignatureSchemes)
        ));
        assert!(matches!(
            restricted_provider(&[NamedGroup::FFDHE2048], &[SignatureScheme::ML_DSA_65]),
            Err(PolicyError::UnsupportedGroup(_))
        ));
        assert!(matches!(
            restricted_provider(&[NamedGroup::X25519], &[SignatureScheme::RSA_PKCS1_SHA1]),
            Err(PolicyError::UnsupportedScheme(_))
        ));
    }
}
