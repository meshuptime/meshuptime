//! Product endpoints (`/api/v1`).

pub mod account;
pub mod announcements;
pub mod audit;
pub mod auth;
pub mod channels;
pub mod events;
pub mod health;
pub mod incidents;
pub mod maintenance;
pub mod mesh;
pub mod monitors;
pub mod nodes;
pub mod notifications;
pub mod setup;
pub mod status_pages;
pub mod system;
pub mod tokens;
pub mod users;

use crate::dto::monitor::api_path;
use crate::extract::idempotency_key;
use crate::{ApiError, AppState, FieldError};
use axum::http::HeaderMap;
use meshuptime_application::{AppError, RequestContext};
use meshuptime_domain::ids::PrincipalId;

/// The context of a write: who, on which node, and the request's `Idempotency-Key`.
pub(crate) fn context(
    state: &AppState,
    principal: PrincipalId,
    headers: &HeaderMap,
    method: &'static str,
    route: &'static str,
) -> Result<RequestContext, ApiError> {
    Ok(RequestContext {
        principal,
        node_id: state.node_id,
        idempotency_key: idempotency_key(headers)?,
        method,
        route,
    })
}

impl From<AppError> for ApiError {
    fn from(e: AppError) -> Self {
        match e {
            AppError::NotFound => ApiError::NotFound,
            AppError::Deleted { .. } => ApiError::Gone,
            AppError::Validation(violations) => ApiError::Validation(
                violations
                    .0
                    .into_iter()
                    .map(|v| FieldError {
                        path: api_path(&v.path),
                        message: v.message,
                    })
                    .collect(),
            ),
            AppError::PreconditionFailed { .. } | AppError::EtagMismatch { .. } => {
                ApiError::PreconditionFailed
            }
            AppError::IdempotencyKeyReused => ApiError::IdempotencyKeyReused,
            AppError::Unsupported { .. } => ApiError::SpecUnsupported,
            AppError::StorageUnavailable => ApiError::StorageUnavailable,
            AppError::WriteOutcomeUnknown { resource_id } => ApiError::WriteOutcomeUnknown {
                resource_id: Some(resource_id),
            },
            AppError::Unauthenticated => ApiError::Unauthorized,
            AppError::Forbidden { scope } => ApiError::Forbidden {
                scope: scope.to_string(),
            },
            AppError::SessionRequired => ApiError::SessionRequired,
            AppError::BootstrapRequired => ApiError::BootstrapRequired,
            AppError::ReauthenticationRequired => ApiError::ReauthenticationRequired,
            AppError::LimitReached { what, limit } => ApiError::LimitReached {
                detail: format!("at most {limit} {what}"),
            },
            AppError::Conflict { code } => ApiError::Conflict {
                code,
                title: conflict_title(code),
                detail: None,
                conflicts: Vec::new(),
            },
            AppError::ConflictDetail {
                code,
                detail,
                conflicts,
            } => ApiError::Conflict {
                code,
                title: conflict_title(code),
                detail: Some(detail),
                conflicts: conflicts
                    .into_iter()
                    .map(|c| crate::ProblemConflict {
                        path: c.path,
                        value: c.value,
                    })
                    .collect(),
            },
            AppError::InvalidRequest(detail) => ApiError::InvalidRequest(detail),
            AppError::UserDeleted => ApiError::UserDeleted,
            AppError::NotApplicable(detail) => ApiError::NotApplicable { detail },
            AppError::InvalidInput { field, message } => ApiError::Validation(vec![FieldError {
                path: field.to_string(),
                message,
            }]),
            AppError::SignInFailed => ApiError::SignInFailed,
            AppError::EnrollmentInvalid => ApiError::EnrollmentInvalid,
            AppError::CeremonyExpired => ApiError::CeremonyExpired,
            AppError::PasskeysNotConfigured => ApiError::PasskeysNotConfigured,
            AppError::Overloaded => ApiError::Overloaded,
            AppError::Busy => ApiError::Busy,
            AppError::Internal(message) => {
                // Logged for operators; the client only sees `internal`.
                tracing::error!(error = %message, "internal error");
                ApiError::Internal
            }
        }
    }
}

/// The title of a 409 with a stable code.
fn conflict_title(code: &str) -> &'static str {
    match code {
        "username-taken" => "Username taken",
        "setup-complete" => "Setup complete",
        "last-admin" => "Last administrator",
        "last-passkey" => "Last passkey",
        "incident-merged" => "Incident merged",
        "incident-not-open" => "Incident not open",
        "incident-not-resolved" => "Incident not resolved",
        "not-applicable-to-maintenance" => "Not applicable to maintenance",
        "not-maintenance" => "Not a maintenance window",
        "maintenance-ended" => "Maintenance ended",
        "notification-not-failed" => "Notification not failed",
        "slug-taken" => "Slug taken",
        "domain-taken" => "Domain taken",
        "announcement-not-live" => "Announcement not live",
        _ => "Conflict",
    }
}

/// Page size for list endpoints: 1–200, default 50.
pub(crate) fn page_limit(limit: Option<u32>) -> Result<u32, ApiError> {
    match limit {
        None => Ok(50),
        Some(n @ 1..=200) => Ok(n),
        Some(_) => Err(ApiError::InvalidRequest(
            "limit must be between 1 and 200".into(),
        )),
    }
}
