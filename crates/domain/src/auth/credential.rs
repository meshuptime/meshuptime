//! Credentials (sessions, API tokens, enrollment and bootstrap tokens) and registered
//! passkeys. Only hashes and public keys are stored: no plaintext secret ever reaches
//! Corrosion.

use super::{AuthDomainError, Scope};
use crate::ids::{CredentialId, NodeId, PasskeyId, PrincipalId, UserId};
use crate::time::TimestampMs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

pub const MAX_TOKEN_NAME_CHARS: usize = 64;
pub const MAX_API_TOKENS_PER_USER: usize = 50;
/// Install-level tokens, across the whole cluster.
pub const MAX_CLUSTER_TOKENS: usize = 100;
pub const MAX_PASSKEYS_PER_USER: usize = 20;
pub const MAX_TOKEN_EXPIRY_DAYS: u32 = 3650;
/// 256 bytes of WebAuthn credential id, base64url without padding.
pub const MAX_CREDENTIAL_ID_B64_CHARS: usize = 344;
pub const MAX_PASSKEY_JSON_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    Session,
    ApiToken,
    Enrollment,
    /// An install-level API token with no owning user.
    ClusterToken,
    /// The operator's setup token: no owner, no scopes, no expiry; it authenticates as the
    /// bootstrap principal. Revoked by marking `revoked_at`, never deleted.
    Bootstrap,
}

impl CredentialKind {
    pub const ALL: [CredentialKind; 5] = [
        CredentialKind::Session,
        CredentialKind::ApiToken,
        CredentialKind::Enrollment,
        CredentialKind::ClusterToken,
        CredentialKind::Bootstrap,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            CredentialKind::Session => "session",
            CredentialKind::ApiToken => "api_token",
            CredentialKind::Enrollment => "enrollment",
            CredentialKind::ClusterToken => "cluster_token",
            CredentialKind::Bootstrap => "bootstrap",
        }
    }

    /// The token string prefix (`mus_…`, `mut_…`, `mue_…`, `muc_…`, `mub_…`).
    pub const fn prefix(self) -> &'static str {
        match self {
            CredentialKind::Session => "mus",
            CredentialKind::ApiToken => "mut",
            CredentialKind::Enrollment => "mue",
            CredentialKind::ClusterToken => "muc",
            CredentialKind::Bootstrap => "mub",
        }
    }

    pub fn parse(s: &str) -> Result<CredentialKind, AuthDomainError> {
        CredentialKind::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or(AuthDomainError::InvalidCredential(
                "unknown credential kind",
            ))
    }
}

/// Lowercase hex SHA-256 of a whole token string.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TokenHash(String);

impl TokenHash {
    pub fn parse(s: &str) -> Result<TokenHash, AuthDomainError> {
        if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(TokenHash(s.to_string()))
        } else {
            Err(AuthDomainError::InvalidCredential(
                "secret_hash must be 64 lowercase hex characters",
            ))
        }
    }

    /// From a raw SHA-256 digest (always valid).
    pub fn from_digest(digest: [u8; 32]) -> TokenHash {
        TokenHash(hex::encode(digest))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A stored credential. Written once; revoking, logging out and consuming delete the row,
/// except for a bootstrap credential: revoking marks it (`revoked_at`) and nothing deletes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialRecord {
    pub credential_id: CredentialId,
    /// The owning user; `None` only for cluster tokens and bootstrap credentials.
    pub user_id: Option<UserId>,
    pub kind: CredentialKind,
    pub name: String,
    pub secret_hash: TokenHash,
    pub scopes: Vec<Scope>,
    pub created_at: TimestampMs,
    pub expires_at: Option<TimestampMs>,
    /// When it was revoked by marking. On one node a later revoke keeps the first timestamp;
    /// concurrent revokes on two nodes converge on the larger. Only bootstrap credentials are
    /// revoked this way, and the tombstone is the mark row (stored apart from the credential).
    pub revoked_at: Option<TimestampMs>,
    /// Enrollment rows only: the bootstrap credential to revoke when this enrollment finishes.
    pub retires: Option<CredentialId>,
    pub created_by_node: NodeId,
    pub created_by: PrincipalId,
}

impl CredentialRecord {
    pub fn is_expired(&self, now: TimestampMs) -> bool {
        self.expires_at.is_some_and(|t| t <= now)
    }

    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

fn name_ok(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_TOKEN_NAME_CHARS
        && !name.chars().any(char::is_control)
}

/// API and cluster tokens: a name, distinct scopes, optional expiry. Sessions and enrollment tokens:
/// no scopes and a mandatory expiry. Bootstrap credentials: a name, no scopes (they hold every
/// permission) and never an expiry, so no compaction selects them. Every expiry is after
/// creation. Every credential has an owner except cluster tokens and bootstrap credentials,
/// which have none. Only an enrollment names a credential it retires, and only a bootstrap
/// credential carries a revocation mark (other kinds are revoked by deleting them).
pub fn validate_credential(c: &CredentialRecord) -> Result<(), AuthDomainError> {
    let invalid = |m| Err(AuthDomainError::InvalidCredential(m));
    if c.expires_at.is_some_and(|t| t <= c.created_at) {
        return invalid("expires_at must be after created_at");
    }
    match (c.kind, c.user_id.is_some()) {
        (CredentialKind::ClusterToken, true) => return invalid("a cluster token has no owner"),
        (CredentialKind::Bootstrap, true) => {
            return invalid("a bootstrap credential has no owner");
        }
        (CredentialKind::ClusterToken | CredentialKind::Bootstrap, false) => {}
        (_, false) => return invalid("this credential needs an owner"),
        (_, true) => {}
    }
    if c.retires.is_some() && c.kind != CredentialKind::Enrollment {
        return invalid("only an enrollment retires a credential");
    }
    if c.revoked_at.is_some() && c.kind != CredentialKind::Bootstrap {
        return invalid("only a bootstrap credential is revoked by marking");
    }
    match c.kind {
        CredentialKind::ApiToken | CredentialKind::ClusterToken => {
            if !name_ok(&c.name) {
                return invalid("a token needs a name of 1-64 characters");
            }
            if c.scopes.is_empty() {
                return invalid("a token needs at least one scope");
            }
            if c.scopes.iter().collect::<BTreeSet<_>>().len() != c.scopes.len() {
                return invalid("scopes must be distinct");
            }
        }
        CredentialKind::Bootstrap => {
            if !name_ok(&c.name) {
                return invalid("a bootstrap credential needs a name of 1-64 characters");
            }
            if !c.scopes.is_empty() {
                return invalid("a bootstrap credential has no scopes: it holds every permission");
            }
            if c.expires_at.is_some() {
                return invalid("a bootstrap credential never expires");
            }
        }
        CredentialKind::Session | CredentialKind::Enrollment => {
            if !c.name.is_empty() {
                return invalid("sessions and enrollment tokens have no name");
            }
            if !c.scopes.is_empty() {
                return invalid("only API tokens carry scopes");
            }
            if c.expires_at.is_none() {
                return invalid("sessions and enrollment tokens must expire");
            }
        }
    }
    Ok(())
}

/// A registered WebAuthn credential: public key material only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeyRecord {
    pub passkey_id: PasskeyId,
    pub user_id: UserId,
    /// The WebAuthn credential id, base64url without padding.
    pub credential_id: String,
    pub name: String,
    /// The serialized `webauthn-rs` passkey (public key, counter at registration, flags).
    pub passkey_json: String,
    pub created_at: TimestampMs,
    pub created_by_node: NodeId,
}

pub fn validate_passkey(p: &PasskeyRecord) -> Result<(), AuthDomainError> {
    let invalid = |m| Err(AuthDomainError::InvalidPasskey(m));
    let id = &p.credential_id;
    if id.is_empty()
        || id.len() > MAX_CREDENTIAL_ID_B64_CHARS
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return invalid("credential_id must be 1-344 base64url characters");
    }
    if !name_ok(&p.name) {
        return invalid("name must be 1-64 characters");
    }
    if p.passkey_json.len() > MAX_PASSKEY_JSON_BYTES
        || !serde_json::from_str::<serde_json::Value>(&p.passkey_json).is_ok_and(|v| v.is_object())
    {
        return invalid("passkey_json must be a JSON object of at most 2048 bytes");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scope;
    use crate::ids::{CredentialId, NodeId, PasskeyId, PrincipalId, UserId};
    use crate::time::TimestampMs;
    use uuid::Uuid;

    fn token() -> CredentialRecord {
        CredentialRecord {
            credential_id: CredentialId::from_uuid(Uuid::from_u128(1)),
            user_id: Some(UserId::from_uuid(Uuid::from_u128(2))),
            kind: CredentialKind::ApiToken,
            name: "ci".into(),
            secret_hash: TokenHash::parse(&"a".repeat(64)).unwrap(),
            scopes: vec![Scope::MonitorsRead],
            created_at: TimestampMs(1_000),
            expires_at: None,
            revoked_at: None,
            retires: None,
            created_by_node: NodeId::from_uuid(Uuid::from_u128(3)),
            created_by: PrincipalId::new("user:x").unwrap(),
        }
    }

    fn session() -> CredentialRecord {
        CredentialRecord {
            kind: CredentialKind::Session,
            name: String::new(),
            scopes: vec![],
            expires_at: Some(TimestampMs(2_000)),
            ..token()
        }
    }

    #[test]
    fn credential_validation_table() {
        assert!(validate_credential(&token()).is_ok());
        assert!(validate_credential(&session()).is_ok());
        let bad = [
            CredentialRecord {
                scopes: vec![],
                ..token()
            },
            CredentialRecord {
                scopes: vec![Scope::MonitorsRead, Scope::MonitorsRead],
                ..token()
            },
            CredentialRecord {
                name: String::new(),
                ..token()
            },
            CredentialRecord {
                name: "x".repeat(65),
                ..token()
            },
            CredentialRecord {
                name: "bad\u{7}".into(),
                ..token()
            },
            CredentialRecord {
                expires_at: Some(TimestampMs(1_000)),
                ..token()
            },
            CredentialRecord {
                scopes: vec![Scope::MonitorsRead],
                ..session()
            },
            CredentialRecord {
                expires_at: None,
                ..session()
            },
            CredentialRecord {
                expires_at: Some(TimestampMs(999)),
                ..session()
            },
            CredentialRecord {
                name: "x".repeat(65),
                ..session()
            },
        ];
        for (i, c) in bad.iter().enumerate() {
            assert!(validate_credential(c).is_err(), "case {i}");
        }
    }

    #[test]
    fn cluster_token_rules() {
        let cluster = || CredentialRecord {
            kind: CredentialKind::ClusterToken,
            user_id: None,
            ..token()
        };
        assert!(validate_credential(&cluster()).is_ok());
        let err = |c: CredentialRecord| validate_credential(&c).unwrap_err().to_string();
        let owned = CredentialRecord {
            user_id: Some(UserId::from_uuid(Uuid::from_u128(2))),
            ..cluster()
        };
        assert!(err(owned).contains("a cluster token has no owner"));
        let unowned_pat = CredentialRecord {
            user_id: None,
            ..token()
        };
        assert!(err(unowned_pat).contains("needs an owner"));
        for c in [
            CredentialRecord {
                user_id: None,
                ..session()
            },
            CredentialRecord {
                kind: CredentialKind::Enrollment,
                user_id: None,
                ..session()
            },
        ] {
            assert!(err(c).contains("needs an owner"));
        }
        for c in [
            CredentialRecord {
                scopes: vec![],
                ..cluster()
            },
            CredentialRecord {
                name: String::new(),
                ..cluster()
            },
            CredentialRecord {
                scopes: vec![Scope::MonitorsRead, Scope::MonitorsRead],
                ..cluster()
            },
        ] {
            assert!(validate_credential(&c).is_err());
        }
        assert_eq!(CredentialKind::ClusterToken.as_str(), "cluster_token");
        assert_eq!(CredentialKind::ClusterToken.prefix(), "muc");
        assert_eq!(
            CredentialKind::parse("cluster_token").unwrap(),
            CredentialKind::ClusterToken
        );
    }

    fn bootstrap() -> CredentialRecord {
        CredentialRecord {
            kind: CredentialKind::Bootstrap,
            user_id: None,
            name: "bootstrap".into(),
            scopes: vec![],
            created_at: TimestampMs(0),
            created_by_node: NodeId::from_uuid(Uuid::nil()),
            created_by: PrincipalId::bootstrap(),
            ..token()
        }
    }

    #[test]
    fn bootstrap_rules() {
        assert!(validate_credential(&bootstrap()).is_ok());
        assert!(
            validate_credential(&CredentialRecord {
                revoked_at: Some(TimestampMs(5_000)),
                ..bootstrap()
            })
            .is_ok(),
            "a revoked bootstrap row is still a valid row"
        );
        let err = |c: CredentialRecord| validate_credential(&c).unwrap_err().to_string();
        assert!(
            err(CredentialRecord {
                user_id: Some(UserId::from_uuid(Uuid::from_u128(2))),
                ..bootstrap()
            })
            .contains("a bootstrap credential has no owner")
        );
        assert!(
            err(CredentialRecord {
                expires_at: Some(TimestampMs(9_000)),
                ..bootstrap()
            })
            .contains("never expires")
        );
        assert!(
            err(CredentialRecord {
                scopes: vec![Scope::MonitorsRead],
                ..bootstrap()
            })
            .contains("no scopes")
        );
        for name in [String::new(), "x".repeat(65), "bad\u{7}".into()] {
            assert!(
                validate_credential(&CredentialRecord {
                    name,
                    ..bootstrap()
                })
                .is_err()
            );
        }
        assert_eq!(CredentialKind::Bootstrap.as_str(), "bootstrap");
        assert_eq!(CredentialKind::Bootstrap.prefix(), "mub");
        assert!(CredentialKind::ALL.contains(&CredentialKind::Bootstrap));
        assert_eq!(
            CredentialKind::parse("bootstrap").unwrap(),
            CredentialKind::Bootstrap
        );
    }

    #[test]
    fn only_enrollments_retire_a_credential() {
        let retires = Some(CredentialId::from_uuid(Uuid::from_u128(9)));
        let enrollment = CredentialRecord {
            kind: CredentialKind::Enrollment,
            retires,
            ..session()
        };
        assert!(validate_credential(&enrollment).is_ok());
        for c in [
            CredentialRecord { retires, ..token() },
            CredentialRecord {
                retires,
                ..session()
            },
            CredentialRecord {
                retires,
                ..bootstrap()
            },
        ] {
            assert!(
                validate_credential(&c)
                    .unwrap_err()
                    .to_string()
                    .contains("only an enrollment retires"),
                "{:?}",
                c.kind
            );
        }
    }

    #[test]
    fn only_bootstrap_credentials_are_revoked_by_marking() {
        let revoked_at = Some(TimestampMs(5_000));
        for c in [
            CredentialRecord {
                revoked_at,
                ..token()
            },
            CredentialRecord {
                revoked_at,
                ..session()
            },
            CredentialRecord {
                kind: CredentialKind::ClusterToken,
                user_id: None,
                revoked_at,
                ..token()
            },
        ] {
            assert!(
                validate_credential(&c)
                    .unwrap_err()
                    .to_string()
                    .contains("only a bootstrap credential is revoked by marking"),
                "{:?}",
                c.kind
            );
        }
    }

    #[test]
    fn is_revoked_reads_the_mark() {
        assert!(!bootstrap().is_revoked());
        assert!(
            CredentialRecord {
                revoked_at: Some(TimestampMs(5_000)),
                ..bootstrap()
            }
            .is_revoked()
        );
    }

    #[test]
    fn is_expired_boundary() {
        let s = session();
        assert!(!s.is_expired(TimestampMs(1_999)));
        assert!(s.is_expired(TimestampMs(2_000)));
        assert!(!token().is_expired(TimestampMs(i64::MAX)));
    }

    #[test]
    fn kinds_and_hashes_parse() {
        for k in [
            CredentialKind::Session,
            CredentialKind::ApiToken,
            CredentialKind::Enrollment,
        ] {
            assert_eq!(CredentialKind::parse(k.as_str()).unwrap(), k);
        }
        assert_eq!(CredentialKind::ApiToken.prefix(), "mut");
        assert_eq!(CredentialKind::Session.prefix(), "mus");
        assert_eq!(CredentialKind::Enrollment.prefix(), "mue");
        assert!(CredentialKind::parse("password").is_err());
        assert!(TokenHash::parse(&"A".repeat(64)).is_err());
        assert!(TokenHash::parse(&"a".repeat(63)).is_err());
    }

    fn passkey() -> PasskeyRecord {
        PasskeyRecord {
            passkey_id: PasskeyId::from_uuid(Uuid::from_u128(4)),
            user_id: UserId::from_uuid(Uuid::from_u128(2)),
            credential_id: "AbC-_9".into(),
            name: "MacBook".into(),
            passkey_json: r#"{"cred":{}}"#.into(),
            created_at: TimestampMs(1),
            created_by_node: NodeId::from_uuid(Uuid::from_u128(3)),
        }
    }

    #[test]
    fn passkey_validation_table() {
        assert!(validate_passkey(&passkey()).is_ok());
        assert!(
            validate_passkey(&PasskeyRecord {
                credential_id: "a".repeat(MAX_CREDENTIAL_ID_B64_CHARS),
                passkey_json: format!("{{\"k\":\"{}\"}}", "x".repeat(MAX_PASSKEY_JSON_BYTES - 8)),
                ..passkey()
            })
            .is_ok()
        );
        let bad = [
            PasskeyRecord {
                credential_id: "AbC=".into(),
                ..passkey()
            },
            PasskeyRecord {
                credential_id: String::new(),
                ..passkey()
            },
            PasskeyRecord {
                credential_id: "a+b/".into(),
                ..passkey()
            },
            PasskeyRecord {
                credential_id: "a".repeat(MAX_CREDENTIAL_ID_B64_CHARS + 1),
                ..passkey()
            },
            PasskeyRecord {
                name: String::new(),
                ..passkey()
            },
            PasskeyRecord {
                name: "n".repeat(65),
                ..passkey()
            },
            PasskeyRecord {
                passkey_json: "[]".into(),
                ..passkey()
            },
            PasskeyRecord {
                passkey_json: "not json".into(),
                ..passkey()
            },
            PasskeyRecord {
                passkey_json: format!("{{\"k\":\"{}\"}}", "x".repeat(MAX_PASSKEY_JSON_BYTES)),
                ..passkey()
            },
        ];
        for (i, p) in bad.iter().enumerate() {
            assert!(validate_passkey(p).is_err(), "case {i}");
        }
    }
}
