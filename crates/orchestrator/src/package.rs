//! Enrollment packages: the one artifact a new node needs to join the mesh.
//!
//! Encoded as `mupkg1.<base64url(JSON)>.<checksum>`, where the checksum (16 hex digits of
//! SHA-256 over the JSON) catches a truncated or mistyped package. A package carries a
//! one-time secret and the CA the joining node will trust: deliver it like a password, over a
//! channel you trust, and keep the file private (mode 0600).

use crate::MemberRole;
use crate::state::write_atomic;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use meshuptime_domain::ids::NodeId;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::fmt;
use std::path::Path;
use uuid::Uuid;

pub const PACKAGE_PREFIX: &str = "mupkg1.";
pub const PACKAGE_VERSION: u32 = 1;
const TOKEN_PREFIX: &str = "mun_";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PackageError {
    #[error("not an enrollment package (expected `{PACKAGE_PREFIX}…`)")]
    Format,
    #[error("the enrollment package is damaged (checksum mismatch); copy it again")]
    Checksum,
    #[error("enrollment package version {0} is not supported")]
    Version(u32),
    #[error("the enrollment package is malformed: {0}")]
    Malformed(String),
    #[error("{0}")]
    Io(String),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub version: u32,
    pub cluster_id: Uuid,
    pub enrollment_id: Uuid,
    /// The one-time secret, `mun_<enrollment id hex>_<43 base64url>`; only its SHA-256 is
    /// stored by the mesh.
    pub token: String,
    /// The trust bundle the joining node starts with (PEM).
    pub ca_pem: String,
    /// Enrollment endpoints (`host:port`) of authorized members, tried in order.
    pub endpoints: Vec<String>,
    pub name: String,
    pub role: MemberRole,
    /// Set when the package re-enrolls an existing node identity (after its certificate
    /// expired, for example).
    pub node_id: Option<NodeId>,
    pub expires_at_ms: i64,
    pub policy_version: u32,
}

impl fmt::Debug for Package {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Package")
            .field("cluster_id", &self.cluster_id)
            .field("enrollment_id", &self.enrollment_id)
            .field("token", &"<redacted>")
            .field("endpoints", &self.endpoints)
            .field("name", &self.name)
            .field("role", &self.role)
            .field("node_id", &self.node_id)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

fn checksum(json: &[u8]) -> String {
    hex::encode(&Sha256::digest(json)[..8])
}

impl Package {
    pub fn encode(&self) -> String {
        // Serializing a struct of strings, numbers and enums cannot fail.
        let json = serde_json::to_vec(self).unwrap_or_default();
        format!(
            "{PACKAGE_PREFIX}{}.{}",
            URL_SAFE_NO_PAD.encode(&json),
            checksum(&json)
        )
    }

    pub fn decode(text: &str) -> Result<Package, PackageError> {
        let body = text
            .trim()
            .strip_prefix(PACKAGE_PREFIX)
            .ok_or(PackageError::Format)?;
        let (encoded, sum) = body.rsplit_once('.').ok_or(PackageError::Format)?;
        let json = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| PackageError::Checksum)?;
        if checksum(&json) != sum {
            return Err(PackageError::Checksum);
        }
        let value: serde_json::Value =
            serde_json::from_slice(&json).map_err(|e| PackageError::Malformed(e.to_string()))?;
        let version = value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if version != u64::from(PACKAGE_VERSION) {
            return Err(PackageError::Version(
                u32::try_from(version).unwrap_or(u32::MAX),
            ));
        }
        let package: Package =
            serde_json::from_value(value).map_err(|e| PackageError::Malformed(e.to_string()))?;
        if token_enrollment_id(&package.token) != Some(package.enrollment_id) {
            return Err(PackageError::Malformed(
                "the token does not belong to this enrollment".into(),
            ));
        }
        if package.endpoints.is_empty() {
            return Err(PackageError::Malformed("no enrollment endpoints".into()));
        }
        Ok(package)
    }

    /// Writes the encoded package, mode 0600.
    pub fn write(&self, path: &Path) -> Result<(), PackageError> {
        let mut text = self.encode();
        text.push('\n');
        write_atomic(path, text.as_bytes(), 0o600)
            .map_err(|e| PackageError::Io(format!("{}: {e}", path.display())))
    }

    pub fn read(path: &Path) -> Result<Package, PackageError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| PackageError::Io(format!("{}: {e}", path.display())))?;
        Package::decode(&text)
    }

    pub fn is_expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

/// A new one-time enrollment secret for `enrollment_id`.
pub fn new_token(enrollment_id: Uuid) -> String {
    let mut secret = [0u8; 32];
    rand::fill(&mut secret);
    format!(
        "{TOKEN_PREFIX}{}_{}",
        enrollment_id.simple(),
        URL_SAFE_NO_PAD.encode(secret)
    )
}

/// The enrollment a token names, when it is well formed.
pub fn token_enrollment_id(token: &str) -> Option<Uuid> {
    let rest = token.strip_prefix(TOKEN_PREFIX)?;
    let (id, secret) = rest.split_once('_')?;
    if id.len() != 32 || secret.len() != 43 {
        return None;
    }
    let id = Uuid::try_parse(id).ok()?;
    (id.simple().to_string() == rest[..32]).then_some(id)
}

/// The stored form of a token: SHA-256, hex.
pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Package {
        let enrollment_id = Uuid::now_v7();
        Package {
            version: PACKAGE_VERSION,
            cluster_id: Uuid::now_v7(),
            enrollment_id,
            token: new_token(enrollment_id),
            ca_pem: "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n".into(),
            endpoints: vec!["10.0.0.1:8791".into()],
            name: "node-b".into(),
            role: MemberRole::Full,
            node_id: None,
            expires_at_ms: 2_000,
            policy_version: 1,
        }
    }

    #[test]
    fn package_round_trips_through_text_and_a_private_file() {
        let package = sample();
        let text = package.encode();
        assert!(text.starts_with(PACKAGE_PREFIX));
        assert_eq!(Package::decode(&format!("  {text}\n")).unwrap(), package);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.package");
        package.write(&path).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(Package::read(&path).unwrap(), package);
        assert!(!format!("{package:?}").contains(&package.token));
        assert!(package.is_expired(2_000) && !package.is_expired(1_999));
    }

    #[test]
    fn damaged_foreign_or_future_packages_are_refused() {
        let text = sample().encode();
        assert_eq!(Package::decode("hello"), Err(PackageError::Format));
        // A changed character anywhere in the body breaks the checksum.
        let mut damaged = text.clone().into_bytes();
        let i = PACKAGE_PREFIX.len() + 10;
        damaged[i] = if damaged[i] == b'A' { b'B' } else { b'A' };
        assert_eq!(
            Package::decode(&String::from_utf8(damaged).unwrap()),
            Err(PackageError::Checksum)
        );
        assert_eq!(
            Package::decode(&text[..text.len() - 3]),
            Err(PackageError::Checksum)
        );

        let mut future = serde_json::to_value(sample()).unwrap();
        future["version"] = 2.into();
        let json = serde_json::to_vec(&future).unwrap();
        let encoded = format!(
            "{PACKAGE_PREFIX}{}.{}",
            URL_SAFE_NO_PAD.encode(&json),
            checksum(&json)
        );
        assert_eq!(Package::decode(&encoded), Err(PackageError::Version(2)));

        // A token for another enrollment is malformed.
        let mut mixed = sample();
        mixed.token = new_token(Uuid::now_v7());
        assert!(matches!(
            Package::decode(&mixed.encode()),
            Err(PackageError::Malformed(_))
        ));
    }

    #[test]
    fn tokens_name_their_enrollment_and_hash_stably() {
        let id = Uuid::now_v7();
        let token = new_token(id);
        assert!(token.starts_with("mun_"));
        assert_eq!(token_enrollment_id(&token), Some(id));
        assert_ne!(new_token(id), token);
        assert_eq!(token_hash(&token), token_hash(&token));
        assert_eq!(token_hash(&token).len(), 64);
        for bad in ["", "mun_", "mut_abc_def", &token[..token.len() - 1]] {
            assert_eq!(token_enrollment_id(bad), None, "{bad}");
        }
    }
}
