//! The audit log (`audit:read`): who did what to users and credentials, newest first.

use super::page_limit;
use crate::cursor::{decode_audit, encode_audit};
use crate::dto::audit::{AuditEventDto, AuditPage};
use crate::dto::user::PageQuery;
use crate::extract::ApiQuery;
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;

/// Read the audit log.
#[utoipa::path(
    get,
    path = "/api/v1/audit-events",
    tag = "audit",
    description = "Newest first, by when each action happened. Entries are kept for 90 days. Each \
node records the actions it performed; entries from other nodes appear once they replicate. \
Each target carries a `label`, its current name resolved when the log is read, so it is absent \
once the target is gone or was erased; `actor_label` is the current username of a `user:<id>` \
actor. Labels follow the read rules of the rest of the API: usernames (targets, actors, a \
session's user) and passkey names need `users:read`, token names need `tokens:read`; with \
`audit:read` alone events carry ids only. A label lookup that fails leaves the page without \
labels rather than failing it.",
    params(crate::dto::user::PageQuery),
    responses(
        (status = 200, description = "A page of events", body = AuditPage),
        (status = 400, description = "Invalid cursor or limit", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `audit:read`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_audit(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(q): ApiQuery<PageQuery>,
) -> Result<Json<AuditPage>, ApiError> {
    let before = q.cursor.as_deref().map(decode_audit).transpose()?;
    let limit = page_limit(q.limit)?;
    let (events, next) = state
        .users
        .list_audit(&auth.principal, before, limit)
        .await?;
    let labels = state.users.audit_labels(&auth.principal, &events).await?;
    Ok(Json(AuditPage {
        items: events
            .iter()
            .map(|e| AuditEventDto::new(e, &labels))
            .collect(),
        next_cursor: next.as_ref().map(encode_audit),
    }))
}
