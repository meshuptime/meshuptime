//! The peer protocol: a narrow, typed, versioned exchange between authenticated members, and,
//! for enrollment only, a node that has no certificate yet.
//!
//! It supplements Corrosion with identity, hints and credentials. It never carries
//! application data and never replicates state: Corrosion's SWIM and sync do that.
//!
//! Every message carries `protocol`. Within a version, unknown fields are ignored so a newer
//! build can add optional information; a different version is refused.

use crate::MemberRole;
use crate::state::{Endpoints, PeerHint};
use meshuptime_domain::ids::NodeId;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

pub const PROTOCOL_VERSION: u32 = 1;
/// Hints a hello may carry; more are ignored.
pub const MAX_HELLO_PEERS: usize = 32;

/// Request paths. `/peer/…` is served only with mutual TLS; `/enroll/…` only on the
/// enrollment listener, where the client has no certificate yet.
pub mod paths {
    pub const HELLO: &str = "/peer/v1/hello";
    pub const RENEW: &str = "/peer/v1/certificates";
    pub const CRL: &str = "/peer/v1/crl";
    /// An enrollment relayed by a member that is not an authority.
    pub const RELAY: &str = "/peer/v1/enrollments";
    pub const ENROLL: &str = "/enroll/v1/join";
    /// A one-time package for a node that presents the join token (enrollment listener).
    pub const PACKAGES: &str = "/enroll/v1/packages";
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error(
        "peer protocol version {found} is not supported (this build speaks {PROTOCOL_VERSION})"
    )]
    Version { found: u32 },
}

pub fn check_version(found: u32) -> Result<(), ProtocolError> {
    if found == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ProtocolError::Version { found })
    }
}

/// What a member says about itself, answered to any verified member.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub cluster_id: Uuid,
    pub node_id: NodeId,
    pub name: String,
    pub role: MemberRole,
    pub region: String,
    pub zone: Option<String>,
    pub endpoints: Endpoints,
    pub ready: bool,
    pub authority: bool,
    pub credential_generation: u64,
    pub policy_version: u32,
    pub app_version: String,
    pub crl_number: Option<u64>,
    /// Members this node verified recently. Hints only: the receiver verifies each one itself
    /// before trusting its addresses.
    #[serde(default)]
    pub peers: Vec<PeerHint>,
}

/// A node holding the join token asks for an enrollment package bound to its own node id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRequest {
    pub protocol: u32,
    pub name: String,
    pub node_id: NodeId,
}

/// The encoded enrollment package (`mupkg1.…`); a secret, never logged.
#[derive(Clone, Serialize, Deserialize)]
pub struct PackageResponse {
    pub package: String,
}

/// A joining node asks for its first certificate.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollRequest {
    pub protocol: u32,
    pub enrollment_id: Uuid,
    pub token: String,
    pub node_id: NodeId,
    /// The node's own ML-DSA-65 public key: a DER SubjectPublicKeyInfo, base64.
    pub public_key: String,
    pub name: String,
    pub region: String,
    pub zone: Option<String>,
    pub endpoints: Endpoints,
    pub policy_version: u32,
}

impl fmt::Debug for EnrollRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollRequest")
            .field("enrollment_id", &self.enrollment_id)
            .field("token", &"<redacted>")
            .field("node_id", &self.node_id)
            .field("name", &self.name)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

/// Credentials an authority issued.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issued {
    pub certificate_pem: String,
    /// The trust bundle (PEM).
    pub ca_pem: String,
    pub crl_pem: Option<String>,
    pub crl_number: Option<u64>,
    pub credential_generation: u64,
    /// Unix seconds.
    pub not_after: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollResponse {
    pub protocol: u32,
    pub cluster_id: Uuid,
    pub node_id: NodeId,
    pub name: String,
    pub role: MemberRole,
    pub policy_version: u32,
    pub issued: Issued,
    /// Authorized full members to bootstrap Corrosion from.
    pub bootstrap: Vec<PeerHint>,
}

/// A member renews its certificate, possibly for new addresses; only its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewRequest {
    pub protocol: u32,
    pub public_key: String,
    pub endpoints: Endpoints,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewResponse {
    pub protocol: u32,
    pub issued: Issued,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrlResponse {
    pub protocol: u32,
    pub crl_pem: Option<String>,
    pub crl_number: Option<u64>,
}

/// An error answer. `code` is stable; `message` is for people.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerProblem {
    pub protocol: u32,
    pub code: String,
    pub message: String,
}

impl PeerProblem {
    pub fn new(code: &str, message: impl Into<String>) -> PeerProblem {
        PeerProblem {
            protocol: PROTOCOL_VERSION,
            code: code.to_string(),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Hello {
        Hello {
            protocol: PROTOCOL_VERSION,
            cluster_id: Uuid::now_v7(),
            node_id: NodeId::from_uuid(Uuid::now_v7()),
            name: "node-a".into(),
            role: MemberRole::Full,
            region: "eu".into(),
            zone: None,
            endpoints: Endpoints::default(),
            ready: true,
            authority: false,
            credential_generation: 1,
            policy_version: 1,
            app_version: "0.1.0".into(),
            crl_number: None,
            peers: vec![],
        }
    }

    #[test]
    fn protocol_rejects_other_versions() {
        assert_eq!(check_version(PROTOCOL_VERSION), Ok(()));
        assert_eq!(check_version(2), Err(ProtocolError::Version { found: 2 }));
        assert_eq!(check_version(0), Err(ProtocolError::Version { found: 0 }));
    }

    #[test]
    fn hello_ignores_unknown_fields_within_a_version() {
        let mut value = serde_json::to_value(hello()).unwrap();
        value["added_by_a_newer_build"] = serde_json::json!({"x": 1});
        value.as_object_mut().unwrap().remove("peers");
        let parsed: Hello = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.peers, vec![]);
        assert_eq!(parsed.name, "node-a");
    }

    #[test]
    fn enroll_request_debug_redacts_the_token() {
        let request = EnrollRequest {
            protocol: PROTOCOL_VERSION,
            enrollment_id: Uuid::now_v7(),
            token: "mun_secret".into(),
            node_id: NodeId::from_uuid(Uuid::now_v7()),
            public_key: String::new(),
            name: "node-b".into(),
            region: "eu".into(),
            zone: None,
            endpoints: Endpoints::default(),
            policy_version: 1,
        };
        assert!(!format!("{request:?}").contains("mun_secret"));
    }
}
