//! Certificates for the gossip transport.
//!
//! A mesh certificate authority signs, with ML-DSA-65:
//! - node server certificates, which carry IP subject alternative names because Corrosion dials
//!   peers by IP;
//! - node client certificates, for mutual authentication.
//!
//! The CA key stays with whoever issues certificates; nodes receive only their own identity and
//! the CA certificate. Classical (ECDSA P-256) material exists only to prove it is refused.

use std::fmt;
use std::io::Write as _;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use rcgen::{
    BasicConstraints, CertificateParams, CertificateRevocationListParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, PKCS_ML_DSA_65, RevokedCertParams, SanType, SerialNumber,
    SignatureAlgorithm,
};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use time::{Duration, OffsetDateTime};

#[derive(Debug, thiserror::Error)]
pub enum PkiError {
    #[error("certificate generation failed: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("writing {path}: {source}")]
    Write {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("reading {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path}: {message}")]
    Pem { path: String, message: String },
    #[error("refused: {0}")]
    Refused(String),
}

/// The key and signature algorithm of a certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    /// ML-DSA-65 (FIPS 204): the approved algorithm.
    MlDsa65,
    /// ECDSA P-256 with SHA-256: classical, for negative tests only.
    EcdsaP256,
}

impl KeyKind {
    fn algorithm(self) -> &'static SignatureAlgorithm {
        match self {
            KeyKind::MlDsa65 => &PKCS_ML_DSA_65,
            KeyKind::EcdsaP256 => &PKCS_ECDSA_P256_SHA256,
        }
    }
}

/// When a certificate is valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Validity {
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
}

impl Validity {
    /// From five minutes ago, to tolerate clock skew between nodes, for `days` days.
    pub fn days(days: i64) -> Self {
        let now = OffsetDateTime::now_utc();
        Validity {
            not_before: now - Duration::minutes(5),
            not_after: now + Duration::days(days),
        }
    }
}

/// A certificate chain and its private key.
pub struct Identity {
    chain: Vec<CertificateDer<'static>>,
    key: PrivatePkcs8KeyDer<'static>,
    chain_pem: String,
    key_pem: String,
}

impl Identity {
    fn new(cert: &rcgen::Certificate, key: &KeyPair) -> Identity {
        Identity {
            chain: vec![cert.der().clone()],
            key: PrivatePkcs8KeyDer::from(key.serialize_der()),
            chain_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        }
    }

    /// Reads a PEM certificate chain and a PKCS#8 PEM private key.
    pub fn from_files(cert_path: &Path, key_path: &Path) -> Result<Identity, PkiError> {
        let read = |path: &Path| {
            std::fs::read_to_string(path).map_err(|source| PkiError::Read {
                path: path.display().to_string(),
                source,
            })
        };
        let pem_error = |path: &Path, message: String| PkiError::Pem {
            path: path.display().to_string(),
            message,
        };
        let chain_pem = read(cert_path)?;
        let key_pem = read(key_path)?;
        let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| pem_error(cert_path, e.to_string()))?;
        if chain.is_empty() {
            return Err(pem_error(cert_path, "no certificates".into()));
        }
        let key = PrivatePkcs8KeyDer::from_pem_slice(key_pem.as_bytes())
            .map_err(|e| pem_error(key_path, format!("not a PKCS#8 private key: {e}")))?;
        Ok(Identity {
            chain,
            key,
            chain_pem,
            key_pem,
        })
    }

    /// A PEM certificate chain and a PKCS#8 PEM private key held in memory.
    pub fn from_pem(chain_pem: &str, key_pem: &str) -> Result<Identity, PkiError> {
        let pem_error = |message: String| PkiError::Pem {
            path: "<memory>".into(),
            message,
        };
        let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| pem_error(e.to_string()))?;
        if chain.is_empty() {
            return Err(pem_error("no certificates".into()));
        }
        let key = PrivatePkcs8KeyDer::from_pem_slice(key_pem.as_bytes())
            .map_err(|e| pem_error(format!("not a PKCS#8 private key: {e}")))?;
        Ok(Identity {
            chain,
            key,
            chain_pem: chain_pem.to_string(),
            key_pem: key_pem.to_string(),
        })
    }

    /// The end-entity certificate first.
    pub fn chain(&self) -> &[CertificateDer<'static>] {
        &self.chain
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone_key())
    }

    /// Writes the chain (PEM) to `cert_path` and the private key (PKCS#8 PEM, mode 0600) to
    /// `key_path`.
    pub fn write_files(&self, cert_path: &Path, key_path: &Path) -> Result<(), PkiError> {
        write_file(cert_path, self.chain_pem.as_bytes(), 0o644)?;
        write_file(key_path, self.key_pem.as_bytes(), 0o600)
    }
}

impl Clone for Identity {
    fn clone(&self) -> Self {
        Identity {
            chain: self.chain.clone(),
            key: self.key.clone_key(),
            chain_pem: self.chain_pem.clone(),
            key_pem: self.key_pem.clone(),
        }
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("chain_len", &self.chain.len())
            .field("key", &"<redacted>")
            .finish()
    }
}

fn write_file(path: &Path, contents: &[u8], mode: u32) -> Result<(), PkiError> {
    let err = |source| PkiError::Write {
        path: path.display().to_string(),
        source,
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .map_err(err)?;
    file.write_all(contents).map_err(err)
}

/// A certificate authority for one mesh.
pub struct CertificateAuthority {
    issuer: Issuer<'static, CaKey>,
    certificate: CertificateDer<'static>,
    certificate_pem: String,
    key_pem: String,
}

impl fmt::Debug for CertificateAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CertificateAuthority")
            .finish_non_exhaustive()
    }
}

/// What an end-entity certificate says about its holder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndEntitySpec {
    pub common_name: String,
    pub ips: Vec<IpAddr>,
    pub dns_names: Vec<String>,
    /// URI subject alternative names, such as `urn:meshuptime:node:<uuid>`.
    pub uris: Vec<String>,
    pub server_auth: bool,
    pub client_auth: bool,
}

/// A certificate an authority issued, and its serial number (big-endian, positive, minimal).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuedCertificate {
    pub der: CertificateDer<'static>,
    pub pem: String,
    pub serial: Vec<u8>,
}

/// A node's own ML-DSA-65 key. The private half never leaves the node: an authority signs a
/// certificate for the public half (`spki_der`).
pub struct NodeKey {
    key_pem: String,
    spki_der: Vec<u8>,
}

impl fmt::Debug for NodeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeKey")
            .field("key", &"<redacted>")
            .finish()
    }
}

impl NodeKey {
    pub fn generate() -> Result<NodeKey, PkiError> {
        Self::from_pem(&KeyPair::generate_for(&PKCS_ML_DSA_65)?.serialize_pem())
    }

    /// Reads a PKCS#8 PEM ML-DSA-65 private key.
    pub fn from_pem(pem: &str) -> Result<NodeKey, PkiError> {
        let key = ProviderKey::from_pem(pem)?;
        if key.alg != &PKCS_ML_DSA_65 {
            return Err(PkiError::Refused("a node key must be ML-DSA-65".into()));
        }
        Ok(NodeKey {
            key_pem: pem.to_string(),
            spki_der: key.spki_der,
        })
    }

    /// The private key, PKCS#8 PEM.
    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }

    /// The public key as a DER SubjectPublicKeyInfo.
    pub fn spki_der(&self) -> &[u8] {
        &self.spki_der
    }
}

/// A public key named by its SubjectPublicKeyInfo, for rcgen to certify.
struct RawPublicKey {
    bits: Vec<u8>,
    alg: &'static SignatureAlgorithm,
}

impl rcgen::PublicKeyData for RawPublicKey {
    fn der_bytes(&self) -> &[u8] {
        &self.bits
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        self.alg
    }
}

/// The public key in a DER SubjectPublicKeyInfo, with its rcgen algorithm: ML-DSA-65 (the
/// approved one) or ECDSA P-256 (classical, for the negative tests).
fn spki_algorithm(spki_der: &[u8]) -> Result<RawPublicKey, PkiError> {
    use x509_parser::prelude::FromDer as _;
    let (rest, spki) = x509_parser::x509::SubjectPublicKeyInfo::from_der(spki_der)
        .map_err(|e| PkiError::Refused(format!("not a public key: {e}")))?;
    if !rest.is_empty() {
        return Err(PkiError::Refused(
            "trailing bytes after the public key".into(),
        ));
    }
    let oid = spki.algorithm.algorithm.to_id_string();
    let curve = spki
        .algorithm
        .parameters
        .as_ref()
        .and_then(|p| p.as_oid().ok())
        .map(|o| o.to_id_string());
    let alg: &'static SignatureAlgorithm = match (oid.as_str(), curve.as_deref()) {
        ("2.16.840.1.101.3.4.3.18", _) => &PKCS_ML_DSA_65,
        ("1.2.840.10045.2.1", Some("1.2.840.10045.3.1.7")) => &PKCS_ECDSA_P256_SHA256,
        (other, _) => {
            return Err(PkiError::Refused(format!(
                "unsupported public key algorithm {other}"
            )));
        }
    };
    Ok(RawPublicKey {
        bits: spki.subject_public_key.data.to_vec(),
        alg,
    })
}

/// A private key loaded through the TLS provider (aws-lc-rs), which reads ML-DSA PKCS#8 keys
/// that rcgen cannot. It signs the way TLS does: pure ML-DSA, or ECDSA P-256 with SHA-256.
struct ProviderKey {
    signer: Box<dyn rustls::sign::Signer>,
    public: RawPublicKey,
    alg: &'static SignatureAlgorithm,
    spki_der: Vec<u8>,
}

impl ProviderKey {
    fn from_pem(pem: &str) -> Result<ProviderKey, PkiError> {
        let refused = PkiError::Refused;
        let der = PrivatePkcs8KeyDer::from_pem_slice(pem.as_bytes())
            .map_err(|e| refused(format!("not a PKCS#8 private key: {e}")))?;
        let key = rustls::crypto::aws_lc_rs::default_provider()
            .key_provider
            .load_private_key(PrivateKeyDer::Pkcs8(der))
            .map_err(|e| refused(format!("unusable private key: {e}")))?;
        let spki_der = key
            .public_key()
            .ok_or_else(|| refused("the key has no public half".into()))?
            .as_ref()
            .to_vec();
        let public = spki_algorithm(&spki_der)?;
        let scheme = if public.alg == &PKCS_ML_DSA_65 {
            rustls::SignatureScheme::ML_DSA_65
        } else {
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256
        };
        let signer = key
            .choose_scheme(&[scheme])
            .ok_or_else(|| refused(format!("the key cannot sign with {scheme:?}")))?;
        Ok(ProviderKey {
            signer,
            alg: public.alg,
            public,
            spki_der,
        })
    }
}

/// A CA signing key: generated by rcgen, or loaded from PEM through the provider.
enum CaKey {
    Generated(KeyPair),
    Loaded(ProviderKey),
}

impl rcgen::PublicKeyData for CaKey {
    fn der_bytes(&self) -> &[u8] {
        match self {
            CaKey::Generated(key) => key.der_bytes(),
            CaKey::Loaded(key) => &key.public.bits,
        }
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        match self {
            CaKey::Generated(key) => key.algorithm(),
            CaKey::Loaded(key) => key.alg,
        }
    }
}

impl rcgen::SigningKey for CaKey {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        match self {
            CaKey::Generated(key) => key.sign(msg),
            CaKey::Loaded(key) => key
                .signer
                .sign(msg)
                .map_err(|_| rcgen::Error::RemoteKeyError),
        }
    }
}

/// A random, positive, 16-byte serial number with no leading zero byte.
fn random_serial() -> Result<Vec<u8>, PkiError> {
    let mut serial = vec![0u8; 16];
    rustls::crypto::aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut serial)
        .map_err(|_| PkiError::Refused("no secure random source".into()))?;
    serial[0] = (serial[0] & 0x7f) | 0x40;
    Ok(serial)
}

/// `n` as a minimal big-endian unsigned integer.
fn minimal_be(n: u64) -> Vec<u8> {
    let bytes: Vec<u8> = n
        .to_be_bytes()
        .into_iter()
        .skip_while(|b| *b == 0)
        .collect();
    if bytes.is_empty() { vec![0] } else { bytes }
}

impl CertificateAuthority {
    /// A self-signed CA that may sign end-entity certificates only (path length 0).
    pub fn generate(
        common_name: &str,
        kind: KeyKind,
        validity: Validity,
    ) -> Result<CertificateAuthority, PkiError> {
        let mut params = CertificateParams::default();
        params.distinguished_name = distinguished_name(common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.not_before = validity.not_before;
        params.not_after = validity.not_after;
        let key = KeyPair::generate_for(kind.algorithm())?;
        let key_pem = key.serialize_pem();
        let cert = params.self_signed(&key)?;
        let certificate = cert.der().clone();
        let certificate_pem = cert.pem();
        Ok(CertificateAuthority {
            issuer: Issuer::new(params, CaKey::Generated(key)),
            certificate,
            certificate_pem,
            key_pem,
        })
    }

    /// A persisted authority: its certificate and its PKCS#8 private key, both PEM.
    pub fn load(certificate_pem: &str, key_pem: &str) -> Result<CertificateAuthority, PkiError> {
        let pem_error = |message: String| PkiError::Pem {
            path: "<authority>".into(),
            message,
        };
        let certificate = CertificateDer::from_pem_slice(certificate_pem.as_bytes())
            .map_err(|e| pem_error(format!("CA certificate: {e}")))?;
        let key = ProviderKey::from_pem(key_pem)?;
        if key.spki_der
            != crate::certinfo::spki(&certificate).map_err(|e| pem_error(e.to_string()))?
        {
            return Err(PkiError::Refused(
                "the private key does not belong to the CA certificate".into(),
            ));
        }
        let issuer = Issuer::from_ca_cert_der(&certificate, CaKey::Loaded(key))?;
        Ok(CertificateAuthority {
            issuer,
            certificate_pem: certificate_pem.to_string(),
            certificate,
            key_pem: key_pem.to_string(),
        })
    }

    pub fn certificate(&self) -> CertificateDer<'static> {
        self.certificate.clone()
    }

    pub fn certificate_pem(&self) -> String {
        self.certificate_pem.clone()
    }

    /// The CA private key, PKCS#8 PEM. Whoever holds it can issue mesh credentials.
    pub fn key_pem(&self) -> String {
        self.key_pem.clone()
    }

    pub fn write_certificate(&self, path: &Path) -> Result<(), PkiError> {
        write_file(path, self.certificate_pem.as_bytes(), 0o644)
    }

    /// A server certificate for a node's gossip endpoint, valid for `ips`.
    pub fn issue_server(
        &self,
        common_name: &str,
        ips: &[IpAddr],
        kind: KeyKind,
        validity: Validity,
    ) -> Result<Identity, PkiError> {
        let mut params = end_entity(common_name, validity);
        params.subject_alt_names = ips.iter().map(|ip| SanType::IpAddress(*ip)).collect();
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        self.issue(params, kind)
    }

    /// A client certificate a node presents when it dials peers.
    pub fn issue_client(
        &self,
        common_name: &str,
        kind: KeyKind,
        validity: Validity,
    ) -> Result<Identity, PkiError> {
        let mut params = end_entity(common_name, validity);
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        self.issue(params, kind)
    }

    fn issue(&self, params: CertificateParams, kind: KeyKind) -> Result<Identity, PkiError> {
        let key = KeyPair::generate_for(kind.algorithm())?;
        let cert = params.signed_by(&key, &self.issuer)?;
        Ok(Identity::new(&cert, &key))
    }

    /// Signs a certificate for a node's own public key (a DER SubjectPublicKeyInfo). Only
    /// ML-DSA-65 keys are accepted.
    pub fn issue_node(
        &self,
        spki_der: &[u8],
        spec: &EndEntitySpec,
        validity: Validity,
    ) -> Result<IssuedCertificate, PkiError> {
        let public_key = spki_algorithm(spki_der)?;
        if public_key.alg != &PKCS_ML_DSA_65 {
            return Err(PkiError::Refused(
                "node certificates are issued for ML-DSA-65 keys only".into(),
            ));
        }
        let mut params = end_entity(&spec.common_name, validity);
        let mut sans: Vec<SanType> = spec.ips.iter().map(|ip| SanType::IpAddress(*ip)).collect();
        for name in &spec.dns_names {
            sans.push(SanType::DnsName(name.as_str().try_into()?));
        }
        for uri in &spec.uris {
            sans.push(SanType::URI(uri.as_str().try_into()?));
        }
        params.subject_alt_names = sans;
        params.extended_key_usages = [
            (spec.server_auth, ExtendedKeyUsagePurpose::ServerAuth),
            (spec.client_auth, ExtendedKeyUsagePurpose::ClientAuth),
        ]
        .into_iter()
        .filter_map(|(on, eku)| on.then_some(eku))
        .collect();
        let serial = random_serial()?;
        params.serial_number = Some(SerialNumber::from_slice(&serial));
        let cert = params.signed_by(&public_key, &self.issuer)?;
        Ok(IssuedCertificate {
            der: cert.der().clone(),
            pem: cert.pem(),
            serial,
        })
    }

    /// A CRL (PEM) numbered `number` that revokes the certificates with these serials. It is
    /// valid from `validity.not_before` until `validity.not_after`.
    pub fn crl(
        &self,
        number: u64,
        revoked: &[Vec<u8>],
        validity: Validity,
    ) -> Result<String, PkiError> {
        let params = CertificateRevocationListParams {
            this_update: validity.not_before,
            next_update: validity.not_after,
            crl_number: SerialNumber::from(minimal_be(number)),
            issuing_distribution_point: None,
            revoked_certs: revoked
                .iter()
                .map(|serial| RevokedCertParams {
                    serial_number: SerialNumber::from_slice(serial),
                    revocation_time: validity.not_before,
                    reason_code: None,
                    invalidity_date: None,
                })
                .collect(),
            key_identifier_method: KeyIdMethod::Sha256,
        };
        Ok(params.signed_by(&self.issuer)?.pem()?)
    }
}

fn distinguished_name(common_name: &str) -> DistinguishedName {
    let mut name = DistinguishedName::new();
    name.push(DnType::OrganizationName, "meshuptime");
    name.push(DnType::CommonName, common_name);
    name
}

fn end_entity(common_name: &str, validity: Validity) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = distinguished_name(common_name);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.use_authority_key_identifier_extension = true;
    params.not_before = validity.not_before;
    params.not_after = validity.not_after;
    params
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::certinfo::{KeyAlgorithm, SignatureAlgorithm, inspect};

    #[test]
    fn ml_dsa_ca_issues_ml_dsa_server_and_client_certificates() {
        let ca = CertificateAuthority::generate("mesh ca", KeyKind::MlDsa65, Validity::days(30))
            .unwrap();
        let ca_info = inspect(&ca.certificate()).unwrap();
        assert!(ca_info.is_ca);
        assert_eq!(ca_info.key, KeyAlgorithm::MlDsa65);
        assert_eq!(ca_info.signature, SignatureAlgorithm::MlDsa65);

        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        let server = ca
            .issue_server("node-a", &[ip], KeyKind::MlDsa65, Validity::days(30))
            .unwrap();
        let info = inspect(&server.chain()[0]).unwrap();
        assert!(!info.is_ca);
        assert_eq!(info.key, KeyAlgorithm::MlDsa65);
        assert_eq!(info.signature, SignatureAlgorithm::MlDsa65);
        assert_eq!(info.ip_addresses, vec![ip]);
        assert!(info.server_auth);
        assert!(info.subject.contains("node-a"));

        let client = ca
            .issue_client("node-a", KeyKind::MlDsa65, Validity::days(30))
            .unwrap();
        let info = inspect(&client.chain()[0]).unwrap();
        assert_eq!(info.key, KeyAlgorithm::MlDsa65);
        assert!(info.client_auth);
        assert!(!info.server_auth);
    }

    #[test]
    fn classical_material_is_ecdsa_even_under_an_ml_dsa_ca() {
        let ca =
            CertificateAuthority::generate("mesh ca", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let client = ca
            .issue_client("rogue", KeyKind::EcdsaP256, Validity::days(1))
            .unwrap();
        let info = inspect(&client.chain()[0]).unwrap();
        assert_eq!(info.key, KeyAlgorithm::EcdsaP256);
        // The CA's signature over it is still ML-DSA-65.
        assert_eq!(info.signature, SignatureAlgorithm::MlDsa65);
    }

    use rustls::pki_types::{CertificateRevocationListDer, UnixTime};
    use rustls::server::WebPkiClientVerifier;
    use std::sync::Arc;

    fn node_spec(name: &str) -> EndEntitySpec {
        EndEntitySpec {
            common_name: name.to_string(),
            ips: vec!["10.0.0.7".parse().unwrap()],
            dns_names: vec!["node-a.mesh.example".to_string()],
            uris: vec![
                "urn:meshuptime:node:00000000-0000-7000-8000-000000000001".to_string(),
                "urn:meshuptime:cluster:00000000-0000-7000-8000-0000000000c1".to_string(),
            ],
            server_auth: true,
            client_auth: true,
        }
    }

    /// Verifies `leaf` as a client certificate under `ca`, with the approved policy's
    /// algorithms and the given CRLs.
    fn verify_client(
        ca: &CertificateDer<'static>,
        leaf: &CertificateDer<'static>,
        crls: Vec<CertificateRevocationListDer<'static>>,
    ) -> Result<(), rustls::Error> {
        let policy = crate::policy::TransportPolicy::approved();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.clone()).unwrap();
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            policy.provider().unwrap(),
        )
        .with_crls(crls)
        .build()
        .unwrap();
        verifier
            .verify_client_cert(leaf, &[], UnixTime::now())
            .map(|_| ())
    }

    #[test]
    fn persisted_ca_reloads_and_issues() {
        let ca = CertificateAuthority::generate("mesh ca", KeyKind::MlDsa65, Validity::days(30))
            .unwrap();
        let reloaded = CertificateAuthority::load(&ca.certificate_pem(), &ca.key_pem()).unwrap();
        assert_eq!(reloaded.certificate(), ca.certificate());
        assert!(format!("{reloaded:?}").contains("CertificateAuthority"));
        assert!(!format!("{reloaded:?}").contains("PRIVATE"));

        let key = NodeKey::generate().unwrap();
        let issued = reloaded
            .issue_node(key.spki_der(), &node_spec("node-a"), Validity::days(1))
            .unwrap();
        // The original CA certificate (the trust anchor nodes hold) verifies it.
        verify_client(&ca.certificate(), &issued.der, vec![]).unwrap();
        // The certificate and the node's own key form a usable identity.
        let dir = tempfile::tempdir().unwrap();
        let (cert, keyf) = (dir.path().join("n.pem"), dir.path().join("n.key"));
        std::fs::write(&cert, &issued.pem).unwrap();
        std::fs::write(&keyf, key.key_pem()).unwrap();
        let identity = Identity::from_files(&cert, &keyf).unwrap();
        assert_eq!(identity.chain()[0], issued.der);
        let reread = NodeKey::from_pem(key.key_pem()).unwrap();
        assert_eq!(reread.spki_der(), key.spki_der());
    }

    #[test]
    fn node_certificate_carries_identity_uris_and_both_ekus() {
        let ca = CertificateAuthority::generate("mesh ca", KeyKind::MlDsa65, Validity::days(30))
            .unwrap();
        let key = NodeKey::generate().unwrap();
        let issued = ca
            .issue_node(key.spki_der(), &node_spec("node-a"), Validity::days(1))
            .unwrap();
        let info = inspect(&issued.der).unwrap();
        assert_eq!(info.key, KeyAlgorithm::MlDsa65);
        assert_eq!(info.signature, SignatureAlgorithm::MlDsa65);
        assert!(info.server_auth && info.client_auth);
        assert!(!info.is_ca);
        assert_eq!(
            info.ip_addresses,
            vec!["10.0.0.7".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(info.dns_names, vec!["node-a.mesh.example".to_string()]);
        assert_eq!(info.uris, node_spec("node-a").uris);
        assert_eq!(info.serial, issued.serial);
        assert!(info.subject.contains("node-a"));
        // Serials are random, positive and 16 bytes.
        let other = ca
            .issue_node(key.spki_der(), &node_spec("node-a"), Validity::days(1))
            .unwrap();
        assert_ne!(other.serial, issued.serial);
        assert_eq!(issued.serial.len(), 16);
        assert!(issued.serial[0] & 0x80 == 0 && issued.serial[0] != 0);
    }

    #[test]
    fn issue_node_refuses_a_classical_public_key() {
        let ca = CertificateAuthority::generate("mesh ca", KeyKind::MlDsa65, Validity::days(30))
            .unwrap();
        let classical = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let err = ca
            .issue_node(
                &rcgen::PublicKeyData::subject_public_key_info(&classical),
                &node_spec("rogue"),
                Validity::days(1),
            )
            .unwrap_err();
        assert!(err.to_string().contains("ML-DSA-65"), "{err}");
        assert!(
            ca.issue_node(b"not a key", &node_spec("rogue"), Validity::days(1))
                .is_err()
        );
    }

    #[test]
    fn crl_lists_serials_and_verifies_under_the_ca() {
        let ca = CertificateAuthority::generate("mesh ca", KeyKind::MlDsa65, Validity::days(30))
            .unwrap();
        let key = NodeKey::generate().unwrap();
        let revoked = ca
            .issue_node(key.spki_der(), &node_spec("revoked"), Validity::days(1))
            .unwrap();
        let kept = ca
            .issue_node(key.spki_der(), &node_spec("kept"), Validity::days(1))
            .unwrap();
        let crl_pem = ca
            .crl(7, std::slice::from_ref(&revoked.serial), Validity::days(1))
            .unwrap();
        assert!(crl_pem.starts_with("-----BEGIN X509 CRL-----"), "{crl_pem}");
        let crls: Vec<CertificateRevocationListDer<'static>> =
            CertificateRevocationListDer::pem_slice_iter(crl_pem.as_bytes())
                .collect::<Result<_, _>>()
                .unwrap();
        assert_eq!(crls.len(), 1);
        let err = verify_client(&ca.certificate(), &revoked.der, crls.clone()).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("revoked"), "{err}");
        verify_client(&ca.certificate(), &kept.der, crls.clone()).unwrap();
        // A CRL from another CA is not authoritative: the status is unknown and refused.
        let stranger =
            CertificateAuthority::generate("other", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let foreign: Vec<CertificateRevocationListDer<'static>> =
            CertificateRevocationListDer::pem_slice_iter(
                stranger.crl(1, &[], Validity::days(1)).unwrap().as_bytes(),
            )
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(verify_client(&ca.certificate(), &kept.der, foreign).is_err());
    }

    #[test]
    fn key_files_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let ca =
            CertificateAuthority::generate("mesh ca", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let client = ca
            .issue_client("node-a", KeyKind::MlDsa65, Validity::days(1))
            .unwrap();
        let (cert, key) = (dir.path().join("c.pem"), dir.path().join("c.key"));
        client.write_files(&cert, &key).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&key).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let read = Identity::from_files(&cert, &key).unwrap();
        assert_eq!(read.chain(), client.chain());
        assert_eq!(read.key().secret_der(), client.key().secret_der());
        let pem = std::fs::read_to_string(&key).unwrap();
        assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----"));
        assert!(format!("{client:?}").contains("<redacted>"));
    }
}
