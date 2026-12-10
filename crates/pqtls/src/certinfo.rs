//! What a certificate actually contains: its key and signature algorithms, read from the DER
//! rather than from anyone's description of it.

use std::net::IpAddr;

use x509_parser::extensions::GeneralName;
use x509_parser::prelude::{FromDer as _, X509Certificate};

#[derive(Debug, thiserror::Error)]
pub enum CertError {
    #[error("not a DER X.509 certificate: {0}")]
    Parse(String),
}

/// A certificate's subject public key algorithm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyAlgorithm {
    MlDsa44,
    MlDsa65,
    MlDsa87,
    EcdsaP256,
    EcdsaP384,
    EcdsaP521,
    Ed25519,
    Rsa,
    /// Anything else, by OID.
    Other(String),
}

/// The algorithm the issuer signed a certificate with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignatureAlgorithm {
    MlDsa44,
    MlDsa65,
    MlDsa87,
    EcdsaSha256,
    EcdsaSha384,
    EcdsaSha512,
    Ed25519,
    RsaPkcs1,
    RsaPss,
    /// Anything else, by OID.
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateInfo {
    pub subject: String,
    pub key: KeyAlgorithm,
    pub signature: SignatureAlgorithm,
    pub is_ca: bool,
    pub ip_addresses: Vec<IpAddr>,
    pub dns_names: Vec<String>,
    /// Unix seconds.
    pub not_before: i64,
    /// Unix seconds.
    pub not_after: i64,
    /// Extended key usage allows TLS server authentication (or there is no EKU extension).
    pub server_auth: bool,
    /// Extended key usage allows TLS client authentication (or there is no EKU extension).
    pub client_auth: bool,
    /// The serial number: big-endian, without leading zero bytes.
    pub serial: Vec<u8>,
    /// URI subject alternative names.
    pub uris: Vec<String>,
}

const ML_DSA_44: &str = "2.16.840.1.101.3.4.3.17";
const ML_DSA_65: &str = "2.16.840.1.101.3.4.3.18";
const ML_DSA_87: &str = "2.16.840.1.101.3.4.3.19";

fn key_algorithm(oid: &str, curve: Option<&str>) -> KeyAlgorithm {
    match (oid, curve) {
        (ML_DSA_44, _) => KeyAlgorithm::MlDsa44,
        (ML_DSA_65, _) => KeyAlgorithm::MlDsa65,
        (ML_DSA_87, _) => KeyAlgorithm::MlDsa87,
        ("1.2.840.10045.2.1", Some("1.2.840.10045.3.1.7")) => KeyAlgorithm::EcdsaP256,
        ("1.2.840.10045.2.1", Some("1.3.132.0.34")) => KeyAlgorithm::EcdsaP384,
        ("1.2.840.10045.2.1", Some("1.3.132.0.35")) => KeyAlgorithm::EcdsaP521,
        ("1.3.101.112", _) => KeyAlgorithm::Ed25519,
        ("1.2.840.113549.1.1.1" | "1.2.840.113549.1.1.10", _) => KeyAlgorithm::Rsa,
        (other, curve) => KeyAlgorithm::Other(match curve {
            Some(curve) => format!("{other} ({curve})"),
            None => other.to_owned(),
        }),
    }
}

fn signature_algorithm(oid: &str) -> SignatureAlgorithm {
    match oid {
        ML_DSA_44 => SignatureAlgorithm::MlDsa44,
        ML_DSA_65 => SignatureAlgorithm::MlDsa65,
        ML_DSA_87 => SignatureAlgorithm::MlDsa87,
        "1.2.840.10045.4.3.2" => SignatureAlgorithm::EcdsaSha256,
        "1.2.840.10045.4.3.3" => SignatureAlgorithm::EcdsaSha384,
        "1.2.840.10045.4.3.4" => SignatureAlgorithm::EcdsaSha512,
        "1.3.101.112" => SignatureAlgorithm::Ed25519,
        "1.2.840.113549.1.1.11" | "1.2.840.113549.1.1.12" | "1.2.840.113549.1.1.13" => {
            SignatureAlgorithm::RsaPkcs1
        }
        "1.2.840.113549.1.1.10" => SignatureAlgorithm::RsaPss,
        other => SignatureAlgorithm::Other(other.to_owned()),
    }
}

/// Reads a DER certificate.
pub fn inspect(der: &[u8]) -> Result<CertificateInfo, CertError> {
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| CertError::Parse(e.to_string()))?;
    let spki = cert.public_key();
    let curve = spki
        .algorithm
        .parameters
        .as_ref()
        .and_then(|p| p.as_oid().ok())
        .map(|oid| oid.to_id_string());
    let key = key_algorithm(&spki.algorithm.algorithm.to_id_string(), curve.as_deref());
    let signature = signature_algorithm(&cert.signature_algorithm.algorithm.to_id_string());

    let mut ip_addresses = Vec::new();
    let mut dns_names = Vec::new();
    let mut uris = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            match name {
                GeneralName::IPAddress(bytes) => match bytes.len() {
                    4 => {
                        let octets: [u8; 4] = [bytes[0], bytes[1], bytes[2], bytes[3]];
                        ip_addresses.push(IpAddr::from(octets));
                    }
                    16 => {
                        let mut octets = [0u8; 16];
                        octets.copy_from_slice(bytes);
                        ip_addresses.push(IpAddr::from(octets));
                    }
                    _ => {}
                },
                GeneralName::DNSName(name) => dns_names.push((*name).to_owned()),
                GeneralName::URI(uri) => uris.push((*uri).to_owned()),
                _ => {}
            }
        }
    }
    let (server_auth, client_auth) = match cert.extended_key_usage() {
        Ok(Some(eku)) => (eku.value.server_auth, eku.value.client_auth),
        _ => (true, true),
    };

    Ok(CertificateInfo {
        subject: cert.subject().to_string(),
        key,
        signature,
        is_ca: cert.is_ca(),
        ip_addresses,
        dns_names,
        not_before: cert.validity().not_before.timestamp(),
        not_after: cert.validity().not_after.timestamp(),
        server_auth,
        client_auth,
        serial: cert.tbs_certificate.serial.to_bytes_be(),
        uris,
    })
}

/// A certificate's DER SubjectPublicKeyInfo.
pub fn spki(der: &[u8]) -> Result<Vec<u8>, CertError> {
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| CertError::Parse(e.to_string()))?;
    Ok(cert.public_key().raw.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_certificates() {
        assert!(inspect(b"not a certificate").is_err());
    }

    #[test]
    fn names_classical_algorithms() {
        assert_eq!(
            key_algorithm("1.2.840.10045.2.1", Some("1.3.132.0.34")),
            KeyAlgorithm::EcdsaP384
        );
        assert_eq!(
            signature_algorithm("1.2.840.10045.4.3.3"),
            SignatureAlgorithm::EcdsaSha384
        );
        assert_eq!(
            key_algorithm("1.2.3.4", None),
            KeyAlgorithm::Other("1.2.3.4".into())
        );
    }
}
