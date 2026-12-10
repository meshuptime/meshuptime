//! Mesh membership records (ADR-0017): who was enrolled, which certificates were issued to
//! whom, who is revoked, each authority's revocation list, one-time enrollment secrets, and
//! where members say they can be reached.
//!
//! Every row has one writer (ADR-0004): the authority that enrolled a member or issued a
//! certificate, the node that created an enrollment, the authority that consumed it, the node
//! that describes its own endpoints. Revocations are insert-only and permanent, so any admin
//! node may write one: concurrent revocations of the same node only differ in who and when.

use crate::ids::NodeId;
use crate::time::TimestampMs;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What a member does. Only `full` members hold a Corrosion replica.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeshRole {
    Full,
    Api,
    Worker,
}

impl MeshRole {
    pub fn as_str(self) -> &'static str {
        match self {
            MeshRole::Full => "full",
            MeshRole::Api => "api",
            MeshRole::Worker => "worker",
        }
    }

    pub fn parse(s: &str) -> Option<MeshRole> {
        match s {
            "full" => Some(MeshRole::Full),
            "api" => Some(MeshRole::Api),
            "worker" => Some(MeshRole::Worker),
            _ => None,
        }
    }

    /// Whether the member runs a Corrosion replica.
    pub fn replicates(self) -> bool {
        self == MeshRole::Full
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{field}: {message}")]
pub struct MembershipError {
    pub field: &'static str,
    pub message: String,
}

fn invalid(field: &'static str, message: impl Into<String>) -> MembershipError {
    MembershipError {
        field,
        message: message.into(),
    }
}

/// Largest stored revocation list (PEM).
pub const MAX_CRL_PEM_BYTES: usize = 64 * 1024;
/// Largest stored endpoints document (JSON).
pub const MAX_ENDPOINTS_JSON_BYTES: usize = 2048;

/// A member's enrollment; written once by the authority that enrolled it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberRecord {
    pub node_id: NodeId,
    pub cluster_id: Uuid,
    pub name: String,
    pub role: MeshRole,
    pub enrollment_id: Uuid,
    pub enrolled_at: TimestampMs,
    pub enrolled_by: NodeId,
}

/// A certificate an authority issued; written once by that authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertificateRecord {
    /// Lowercase hex, big-endian, no leading zero byte.
    pub serial: String,
    pub node_id: NodeId,
    pub generation: u64,
    pub not_before: TimestampMs,
    pub not_after: TimestampMs,
    pub issued_by: NodeId,
}

/// A permanent revocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevocationRecord {
    pub node_id: NodeId,
    pub revoked_at: TimestampMs,
    pub revoked_by: NodeId,
    pub reason: String,
}

/// An authority's newest revocation list; that authority is the row's only writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrlRecord {
    pub authority_id: NodeId,
    pub number: u64,
    pub crl_pem: String,
    pub revoked_count: u32,
    pub issued_at: TimestampMs,
}

/// A one-time enrollment secret: only its SHA-256 is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentRecord {
    pub enrollment_id: Uuid,
    /// SHA-256 of the token, lowercase hex.
    pub token_hash: String,
    pub name: String,
    pub role: MeshRole,
    /// Set when the enrollment re-enrolls an existing node identity.
    pub node_id: Option<NodeId>,
    pub expires_at: TimestampMs,
    pub created_at: TimestampMs,
    pub created_by: NodeId,
}

/// An enrollment's consumption; written once by the authority that accepted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollmentUse {
    pub enrollment_id: Uuid,
    pub node_id: NodeId,
    pub used_at: TimestampMs,
    pub used_by: NodeId,
}

/// Where a member says it can be reached; written only by that member. Hints only: every
/// connection re-verifies the peer's certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointRecord {
    pub node_id: NodeId,
    /// A JSON object of endpoint names to addresses.
    pub endpoints_json: String,
    pub region: String,
    pub zone: String,
    pub updated_at: TimestampMs,
}

/// A member or node name: 1–64 characters, no control characters.
pub fn validate_name(field: &'static str, name: &str) -> Result<(), MembershipError> {
    if name.is_empty() || name.chars().count() > 64 {
        return Err(invalid(field, "must be 1–64 characters"));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid(field, "must not contain control characters"));
    }
    Ok(())
}

fn positive(field: &'static str, t: TimestampMs) -> Result<(), MembershipError> {
    if t.0 > 0 {
        Ok(())
    } else {
        Err(invalid(field, "must be positive"))
    }
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn validate_member(r: &MemberRecord) -> Result<(), MembershipError> {
    validate_name("name", &r.name)?;
    positive("enrolled_at", r.enrolled_at)
}

pub fn validate_certificate(r: &CertificateRecord) -> Result<(), MembershipError> {
    let s = &r.serial;
    if s.is_empty()
        || s.len() > 40
        || !s.len().is_multiple_of(2)
        || !is_lower_hex(s)
        || s.starts_with("00")
    {
        return Err(invalid(
            "serial",
            "must be 1–20 bytes of lowercase hex without a leading zero byte",
        ));
    }
    positive("not_before", r.not_before)?;
    if r.not_after <= r.not_before {
        return Err(invalid("not_after", "must be after not_before"));
    }
    Ok(())
}

pub fn validate_revocation(r: &RevocationRecord) -> Result<(), MembershipError> {
    positive("revoked_at", r.revoked_at)?;
    if r.reason.chars().count() > 200 || r.reason.chars().any(char::is_control) {
        return Err(invalid(
            "reason",
            "at most 200 characters, no control characters",
        ));
    }
    Ok(())
}

pub fn validate_crl(r: &CrlRecord) -> Result<(), MembershipError> {
    if !r.crl_pem.starts_with("-----BEGIN X509 CRL-----") {
        return Err(invalid("crl_pem", "must be a PEM revocation list"));
    }
    if r.crl_pem.len() > MAX_CRL_PEM_BYTES {
        return Err(invalid("crl_pem", "too large"));
    }
    positive("issued_at", r.issued_at)
}

pub fn validate_enrollment(r: &EnrollmentRecord) -> Result<(), MembershipError> {
    if r.token_hash.len() != 64 || !is_lower_hex(&r.token_hash) {
        return Err(invalid("token_hash", "must be a lowercase hex SHA-256"));
    }
    validate_name("name", &r.name)?;
    positive("created_at", r.created_at)?;
    if r.expires_at <= r.created_at {
        return Err(invalid("expires_at", "must be after created_at"));
    }
    Ok(())
}

pub fn validate_enrollment_use(r: &EnrollmentUse) -> Result<(), MembershipError> {
    positive("used_at", r.used_at)
}

pub fn validate_endpoints(r: &EndpointRecord) -> Result<(), MembershipError> {
    if r.endpoints_json.len() > MAX_ENDPOINTS_JSON_BYTES {
        return Err(invalid("endpoints_json", "too large"));
    }
    match serde_json::from_str::<serde_json::Value>(&r.endpoints_json) {
        Ok(serde_json::Value::Object(_)) => {}
        _ => return Err(invalid("endpoints_json", "must be a JSON object")),
    }
    for (field, value) in [("region", &r.region), ("zone", &r.zone)] {
        if value.chars().count() > 64 || value.chars().any(char::is_control) {
            return Err(invalid(
                field,
                "at most 64 characters, no control characters",
            ));
        }
    }
    positive("updated_at", r.updated_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn roles_parse_and_only_full_replicates() {
        for role in [MeshRole::Full, MeshRole::Api, MeshRole::Worker] {
            assert_eq!(MeshRole::parse(role.as_str()), Some(role));
        }
        assert_eq!(MeshRole::parse("leader"), None);
        assert!(MeshRole::Full.replicates());
        assert!(!MeshRole::Api.replicates() && !MeshRole::Worker.replicates());
    }

    #[test]
    fn records_validate_their_fields() {
        let cert = CertificateRecord {
            serial: "4f01".into(),
            node_id: node(1),
            generation: 1,
            not_before: TimestampMs(1),
            not_after: TimestampMs(2),
            issued_by: node(2),
        };
        assert_eq!(validate_certificate(&cert), Ok(()));
        for serial in ["", "4F01", "00ff", "4f0", &"ab".repeat(21)] {
            let bad = CertificateRecord {
                serial: serial.into(),
                ..cert.clone()
            };
            assert!(validate_certificate(&bad).is_err(), "{serial:?}");
        }
        let enrollment = EnrollmentRecord {
            enrollment_id: Uuid::from_u128(9),
            token_hash: "a".repeat(64),
            name: "node-b".into(),
            role: MeshRole::Full,
            node_id: None,
            expires_at: TimestampMs(3),
            created_at: TimestampMs(2),
            created_by: node(1),
        };
        assert_eq!(validate_enrollment(&enrollment), Ok(()));
        assert!(
            validate_enrollment(&EnrollmentRecord {
                token_hash: "A".repeat(64),
                ..enrollment.clone()
            })
            .is_err()
        );
        assert!(
            validate_enrollment(&EnrollmentRecord {
                expires_at: TimestampMs(2),
                ..enrollment
            })
            .is_err()
        );
        let endpoints = EndpointRecord {
            node_id: node(1),
            endpoints_json: r#"{"peer":"10.0.0.1:8790"}"#.into(),
            region: "eu".into(),
            zone: String::new(),
            updated_at: TimestampMs(1),
        };
        assert_eq!(validate_endpoints(&endpoints), Ok(()));
        for json in ["[]", "{", &format!("{{\"x\":\"{}\"}}", "a".repeat(3000))] {
            assert!(
                validate_endpoints(&EndpointRecord {
                    endpoints_json: json.into(),
                    ..endpoints.clone()
                })
                .is_err()
            );
        }
        assert!(validate_name("name", "a\nb").is_err());
        assert!(validate_name("name", "").is_err());
        assert!(
            validate_crl(&CrlRecord {
                authority_id: node(1),
                number: 1,
                crl_pem: "nope".into(),
                revoked_count: 0,
                issued_at: TimestampMs(1),
            })
            .is_err()
        );
    }
}
