//! The administrative audit log (spec §22). Events are append-only, written in the same
//! transaction as the change they record, and never carry secrets or personal data (only
//! ids, roles, scopes, statuses, field names and a cluster token's name, which belongs to no
//! one: ADR-0022).

use super::AuthDomainError;
use crate::ids::{AuditEventId, NodeId, PrincipalId};
use crate::time::TimestampMs;
use serde_json::{Map, Value};

pub const MAX_AUDIT_DETAILS_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuditAction {
    UserCreated,
    UserUpdated,
    UserDeleted,
    EnrollmentCreated,
    PasskeyRegistered,
    PasskeyRemoved,
    SessionCreated,
    SessionEnded,
    SessionsRevoked,
    TokenCreated,
    TokenRevoked,
}

impl AuditAction {
    pub const ALL: [AuditAction; 11] = [
        AuditAction::UserCreated,
        AuditAction::UserUpdated,
        AuditAction::UserDeleted,
        AuditAction::EnrollmentCreated,
        AuditAction::PasskeyRegistered,
        AuditAction::PasskeyRemoved,
        AuditAction::SessionCreated,
        AuditAction::SessionEnded,
        AuditAction::SessionsRevoked,
        AuditAction::TokenCreated,
        AuditAction::TokenRevoked,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            AuditAction::UserCreated => "user.created",
            AuditAction::UserUpdated => "user.updated",
            AuditAction::UserDeleted => "user.deleted",
            AuditAction::EnrollmentCreated => "enrollment.created",
            AuditAction::PasskeyRegistered => "passkey.registered",
            AuditAction::PasskeyRemoved => "passkey.removed",
            AuditAction::SessionCreated => "session.created",
            AuditAction::SessionEnded => "session.ended",
            AuditAction::SessionsRevoked => "sessions.revoked",
            AuditAction::TokenCreated => "token.created",
            AuditAction::TokenRevoked => "token.revoked",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuditTargetKind {
    User,
    Credential,
    Passkey,
}

impl AuditTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            AuditTargetKind::User => "user",
            AuditTargetKind::Credential => "credential",
            AuditTargetKind::Passkey => "passkey",
        }
    }
}

/// One audit record. `action` and `target_kind` are plain validated strings so events
/// written by a newer build still display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEvent {
    pub event_id: AuditEventId,
    pub occurred_at: TimestampMs,
    pub node_id: NodeId,
    pub actor: PrincipalId,
    pub action: String,
    pub target_kind: String,
    pub target_id: String,
    pub details: Map<String, Value>,
    pub request_id: Option<String>,
}

impl AuditEvent {
    pub fn new(
        event_id: AuditEventId,
        occurred_at: TimestampMs,
        node_id: NodeId,
        actor: PrincipalId,
        action: AuditAction,
        target: (AuditTargetKind, String),
    ) -> AuditEvent {
        AuditEvent {
            event_id,
            occurred_at,
            node_id,
            actor,
            action: action.as_str().to_string(),
            target_kind: target.0.as_str().to_string(),
            target_id: target.1,
            details: Map::new(),
            request_id: None,
        }
    }

    #[must_use]
    pub fn with_details(mut self, details: Map<String, Value>) -> AuditEvent {
        self.details = details;
        self
    }

    #[must_use]
    pub fn with_request_id(mut self, request_id: Option<String>) -> AuditEvent {
        self.request_id = request_id;
        self
    }

    /// The stored `details` column.
    pub fn details_json(&self) -> String {
        serde_json::to_string(&self.details).unwrap_or_else(|_| "{}".to_string())
    }
}

fn visible_ascii(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn action_ok(action: &str) -> bool {
    let mut parts = action.split('.');
    let first_ok = parts
        .next()
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()));
    let rest: Vec<&str> = parts.collect();
    action.len() <= 64
        && first_ok
        && !rest.is_empty()
        && rest
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
}

pub fn validate_audit(e: &AuditEvent) -> Result<(), AuthDomainError> {
    let invalid = |m| Err(AuthDomainError::InvalidAudit(m));
    if !action_ok(&e.action) {
        return invalid("action must look like noun.verb");
    }
    if e.target_kind.is_empty()
        || e.target_kind.len() > 32
        || !e
            .target_kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        return invalid("target_kind must be 1-32 of [a-z_]");
    }
    if !visible_ascii(&e.target_id, 64) {
        return invalid("target_id must be 1-64 visible ASCII characters");
    }
    if e.details_json().len() > MAX_AUDIT_DETAILS_BYTES {
        return invalid("details must serialize to at most 512 bytes");
    }
    if let Some(r) = &e.request_id
        && !visible_ascii(r, 128)
    {
        return invalid("request_id must be 1-128 visible ASCII characters");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{AuditEventId, NodeId, PrincipalId};
    use crate::time::TimestampMs;
    use serde_json::{Map, Value, json};
    use uuid::Uuid;

    fn event() -> AuditEvent {
        AuditEvent::new(
            AuditEventId::from_uuid(Uuid::from_u128(1)),
            TimestampMs(5),
            NodeId::from_uuid(Uuid::from_u128(2)),
            PrincipalId::new("user:abc").unwrap(),
            AuditAction::TokenCreated,
            (
                AuditTargetKind::Credential,
                "0190f3a0-5b6c-7d8e-9f00-112233445566".into(),
            ),
        )
    }

    #[test]
    fn audit_validation_table() {
        assert!(validate_audit(&event()).is_ok());
        let mut big = Map::new();
        big.insert(
            "k".into(),
            Value::String("x".repeat(MAX_AUDIT_DETAILS_BYTES)),
        );
        let bad = [
            event().with_details(big),
            AuditEvent {
                action: "User.Created".into(),
                ..event()
            },
            AuditEvent {
                action: "user".into(),
                ..event()
            },
            AuditEvent {
                target_kind: "Credential".into(),
                ..event()
            },
            AuditEvent {
                target_id: String::new(),
                ..event()
            },
            AuditEvent {
                target_id: "a b".into(),
                ..event()
            },
            event().with_request_id(Some("has space".into())),
            event().with_request_id(Some("r".repeat(129))),
        ];
        for (i, e) in bad.iter().enumerate() {
            assert!(validate_audit(e).is_err(), "case {i}");
        }
        let mut small = Map::new();
        small.insert("scopes".into(), json!(["monitors:read"]));
        assert!(
            validate_audit(
                &event()
                    .with_details(small)
                    .with_request_id(Some("req-1".into()))
            )
            .is_ok()
        );
    }

    #[test]
    fn every_action_name_is_valid() {
        for a in AuditAction::ALL {
            let e = AuditEvent {
                action: a.as_str().into(),
                ..event()
            };
            assert!(validate_audit(&e).is_ok(), "{}", a.as_str());
        }
        assert_eq!(AuditAction::UserCreated.as_str(), "user.created");
        assert_eq!(AuditAction::SessionsRevoked.as_str(), "sessions.revoked");
        assert_eq!(AuditTargetKind::Passkey.as_str(), "passkey");
    }
}
