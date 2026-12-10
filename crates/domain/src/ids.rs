//! Typed identifiers. Every identifier that crosses a crate boundary has its own type
//! so the compiler stops a node id being passed where a monitor id is expected (spec §11).

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("invalid UUID: {0:?}")]
    InvalidUuid(String),
    #[error("invalid {kind}: expected {expected}")]
    InvalidFormat {
        kind: &'static str,
        expected: &'static str,
    },
}

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            pub const fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }

            pub const fn as_uuid(&self) -> Uuid {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            fn from_str(s: &str) -> Result<Self, IdError> {
                Uuid::parse_str(s)
                    .map(Self)
                    .map_err(|_| IdError::InvalidUuid(s.to_string()))
            }
        }
    };
}

uuid_id!(
    /// Identity of a monitor; immutable for the monitor's lifetime.
    MonitorId
);
uuid_id!(
    /// Identity of one immutable monitor revision.
    RevisionId
);
uuid_id!(
    /// Stable application identity of a node (persisted in the node's data dir).
    NodeId
);
uuid_id!(
    /// Identity of one process start of a node; changes on every restart.
    BootId
);
uuid_id!(
    /// Identity of a user account (also its WebAuthn user handle; opaque, no personal data).
    UserId
);
uuid_id!(
    /// Identity of one immutable user event (role, status, profile or cutoff change).
    UserEventId
);
uuid_id!(
    /// Identity of a session, API token or enrollment token (embedded in the token string).
    CredentialId
);
uuid_id!(
    /// Identity of a registered passkey (not the WebAuthn credential id).
    PasskeyId
);
uuid_id!(
    /// Identity of one audit event.
    AuditEventId
);
uuid_id!(
    /// Identity of an incident (automatic, manual or maintenance); immutable.
    IncidentId
);
uuid_id!(
    /// Identity of one immutable incident event.
    IncidentEventId
);

uuid_id!(
    /// Identity of a config document (a notification channel or a status page); immutable.
    ConfigDocId
);
uuid_id!(
    /// Identity of one immutable config document event.
    ConfigDocEventId
);
uuid_id!(
    /// Identity of one delivery attempt of a notification.
    AttemptId
);

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

macro_rules! hex_id {
    ($(#[$meta:meta])* $name:ident, $len:expr, $kind:expr, $expected:expr) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(s: String) -> Result<Self, IdError> {
                Self::parse(&s)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl $name {
            fn check(s: &str) -> Result<Self, IdError> {
                if is_lower_hex(s, $len) {
                    Ok(Self(s.to_string()))
                } else {
                    Err(IdError::InvalidFormat { kind: $kind, expected: $expected })
                }
            }
        }
    };
}

hex_id!(
    /// Corrosion actor id (cr-sqlite site id) as 32 lowercase hex characters.
    ActorId, 32, "actor id", "32 hex characters"
);
hex_id!(
    /// SHA-256 (lowercase hex) of a monitor spec's canonical JSON.
    SpecHash, 64, "spec hash", "64 lowercase hex characters"
);
hex_id!(
    /// Stable operation id derived from an idempotency key (lowercase hex SHA-256).
    OperationId, 64, "operation id", "64 lowercase hex characters"
);

hex_id!(
    /// Deterministic notification id: the first 16 bytes of a SHA-256 as 32 lowercase hex characters.
    NotificationId, 32, "notification id", "32 lowercase hex characters"
);

impl NotificationId {
    pub fn parse(s: &str) -> Result<Self, IdError> {
        Self::check(s)
    }

    /// For hex digests computed inside this crate (always 32 lowercase hex chars).
    pub(crate) fn from_digest_hex(hex: String) -> Self {
        Self(hex)
    }
}

impl ActorId {
    /// Accepts any case (Corrosion reports upper or lower case) and normalizes to lowercase.
    pub fn parse(s: &str) -> Result<Self, IdError> {
        Self::check(&s.to_ascii_lowercase())
    }
}

impl SpecHash {
    pub fn parse(s: &str) -> Result<Self, IdError> {
        Self::check(s)
    }

    /// For hex digests computed inside this crate (always 64 lowercase hex chars).
    pub(crate) fn from_digest_hex(hex: String) -> Self {
        Self(hex)
    }
}

impl OperationId {
    pub fn parse(s: &str) -> Result<Self, IdError> {
        Self::check(s)
    }
}

/// The authenticated actor behind a request (e.g. `bootstrap-admin`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PrincipalId(String);

impl PrincipalId {
    /// Principals are generated by the auth layer (`bootstrap-admin`, `cli`, `user:<uuid>`),
    /// so the format is tight: it bounds every replicated row that records an author.
    pub const MAX_LEN: usize = 64;

    pub fn new(s: &str) -> Result<Self, IdError> {
        if s.is_empty() || s.len() > Self::MAX_LEN || !s.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            return Err(IdError::InvalidFormat {
                kind: "principal id",
                expected: "1-64 visible ASCII characters",
            });
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `user:<uuid>` (41 visible ASCII characters).
    pub fn for_user(user: UserId) -> PrincipalId {
        PrincipalId(format!("user:{user}"))
    }

    /// `token:<credential id>` (42 visible ASCII characters): a cluster token as the actor.
    pub fn token(id: CredentialId) -> PrincipalId {
        PrincipalId(format!("token:{id}"))
    }

    pub fn is_token(&self) -> bool {
        self.0.starts_with("token:")
    }

    /// The operator's bootstrap token.
    pub fn bootstrap() -> PrincipalId {
        PrincipalId("bootstrap-admin".to_string())
    }

    /// The operator CLI (`meshuptime users …`).
    pub fn cli() -> PrincipalId {
        PrincipalId("cli".to_string())
    }

    /// Rows the mesh writes on its own behalf (automatic incidents and their merges).
    pub fn system() -> PrincipalId {
        PrincipalId("system".to_string())
    }

    /// Recorded as the actor of unauthenticated actions (failed sign-in is never recorded).
    pub fn anonymous() -> PrincipalId {
        PrincipalId("anonymous".to_string())
    }
}

impl TryFrom<String> for PrincipalId {
    type Error = IdError;

    fn try_from(s: String) -> Result<Self, IdError> {
        Self::new(&s)
    }
}

impl From<PrincipalId> for String {
    fn from(p: PrincipalId) -> String {
        p.0
    }
}

impl fmt::Display for PrincipalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_lowercase_hyphenated() {
        let s = "0190f3a0-5b6c-7d8e-9f00-112233445566";
        assert_eq!(s.parse::<MonitorId>().unwrap().to_string(), s);
        assert!("NOT-A-UUID".parse::<MonitorId>().is_err());
    }

    #[test]
    fn uppercase_uuid_input_is_normalized_to_lowercase() {
        let id: NodeId = "0190F3A0-5B6C-7D8E-9F00-112233445566".parse().unwrap();
        assert_eq!(id.to_string(), "0190f3a0-5b6c-7d8e-9f00-112233445566");
    }

    #[test]
    fn ids_serialize_as_plain_strings() {
        let id: RevisionId = "0190f3a0-5b6c-7d8e-9f00-112233445566".parse().unwrap();
        assert_eq!(
            serde_json::to_string(&id).unwrap(),
            "\"0190f3a0-5b6c-7d8e-9f00-112233445566\""
        );
    }

    #[test]
    fn actor_id_requires_32_hex_and_is_lowercased() {
        let a = ActorId::parse("D5F143E7BA65421C938C850CE78FC9F2").unwrap();
        assert_eq!(a.as_str(), "d5f143e7ba65421c938c850ce78fc9f2");
        assert!(ActorId::parse("xyz").is_err());
        assert!(ActorId::parse("d5f143e7ba65421c938c850ce78fc9f").is_err()); // 31 chars
        assert!(ActorId::parse("g5f143e7ba65421c938c850ce78fc9f2").is_err()); // non-hex
    }

    #[test]
    fn spec_hash_and_operation_id_require_64_lowercase_hex() {
        let ok = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(SpecHash::parse(ok).is_ok());
        assert!(OperationId::parse(ok).is_ok());
        assert!(SpecHash::parse(&ok.to_uppercase()).is_err());
        assert!(OperationId::parse(&ok[..63]).is_err());
    }

    #[test]
    fn principal_id_rejects_empty_and_overlong() {
        assert!(PrincipalId::new("bootstrap-admin").is_ok());
        assert!(PrincipalId::new("").is_err());
        assert!(PrincipalId::new(&"p".repeat(64)).is_ok());
        assert!(PrincipalId::new(&"p".repeat(65)).is_err());
        assert!(PrincipalId::new("has space").is_err());
        assert!(PrincipalId::new("😀").is_err());
        let user = UserId::from_uuid(uuid::Uuid::from_u128(1));
        for p in [
            PrincipalId::for_user(user),
            PrincipalId::bootstrap(),
            PrincipalId::cli(),
            PrincipalId::anonymous(),
            PrincipalId::system(),
        ] {
            assert_eq!(PrincipalId::new(p.as_str()).unwrap(), p);
        }
        assert_eq!(
            PrincipalId::for_user(user).as_str(),
            "user:00000000-0000-0000-0000-000000000001"
        );
    }

    #[test]
    fn token_principal_format() {
        let id = CredentialId::from_uuid(uuid::Uuid::from_u128(0xabc));
        let p = PrincipalId::token(id);
        assert_eq!(p.as_str(), format!("token:{id}"));
        assert!(p.as_str().len() <= PrincipalId::MAX_LEN);
        assert!(p.is_token());
        assert!(!PrincipalId::for_user(UserId::from_uuid(uuid::Uuid::from_u128(1))).is_token());
        assert_eq!(PrincipalId::new(p.as_str()).unwrap(), p);
    }
}
