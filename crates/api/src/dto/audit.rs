//! The audit log as the API shows it.

use super::rfc3339;
use meshuptime_application::AuditLabels;
use meshuptime_domain::auth::AuditEvent;
use serde::Serialize;
use utoipa::ToSchema;

/// What an audited action acted on.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AuditTargetDto {
    /// `user`, `credential` (a token or a session) or `passkey`.
    pub kind: String,
    pub id: String,
    /// The target's current name, resolved when the log is read; absent once the target no
    /// longer exists or was erased. A user's is their username, a token's and a passkey's their
    /// name, and a session's its user's username (a session has no name of its own). Like the
    /// rest of the API, usernames and passkey names need `users:read` and token names need
    /// `tokens:read`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One audited action. Details never contain secrets or (after deletion) personal data.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AuditEventDto {
    pub id: String,
    pub occurred_at: String,
    /// The node that performed the action.
    pub node_id: String,
    /// `user:<id>`, `token:<id>` (a cluster token), `bootstrap-admin`, `cli` or `anonymous`.
    pub actor: String,
    /// The actor's current name, resolved when the log is read: a `user:<id>` actor's username
    /// (needs `users:read`) or a `token:<id>` actor's token name (needs `tokens:read`). Absent
    /// for `bootstrap-admin` and `cli`, once the user or token is gone or erased, and for callers
    /// without the scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_label: Option<String>,
    /// For example `user.created`, `token.revoked`. `token.created` and `token.revoked` of a
    /// cluster token record its `name` in `details`, so a revoked cluster token stays nameable.
    pub action: String,
    pub target: AuditTargetDto,
    #[schema(value_type = Object)]
    pub details: serde_json::Map<String, serde_json::Value>,
    /// The `X-Request-Id` of the request that performed the action.
    pub request_id: Option<String>,
}

impl AuditEventDto {
    pub fn new(e: &AuditEvent, labels: &AuditLabels) -> Self {
        AuditEventDto {
            id: e.event_id.to_string(),
            occurred_at: rfc3339(e.occurred_at),
            node_id: e.node_id.to_string(),
            actor: e.actor.to_string(),
            actor_label: labels.actor(e.actor.as_str()).map(str::to_string),
            action: e.action.clone(),
            target: AuditTargetDto {
                kind: e.target_kind.clone(),
                id: e.target_id.clone(),
                label: labels.get(&e.target_kind, &e.target_id).map(str::to_string),
            },
            details: e.details.clone(),
            request_id: e.request_id.clone(),
        }
    }
}

/// Newest first.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AuditPage {
    pub items: Vec<AuditEventDto>,
    /// Pass as `cursor` for the next (older) page; absent on the last one.
    pub next_cursor: Option<String>,
}
