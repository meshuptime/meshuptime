//! RFC 9457 Problem Details (ADR-0010). Problems never carry SQL, internal errors or secrets.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;

pub const PROBLEM_CONTENT_TYPE: &str = "application/problem+json";

/// `Retry-After` when a node refuses an event stream: slots free as clients disconnect.
const STREAMS_RETRY_AFTER_SECS: u64 = 10;

/// One failed validation rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct FieldError {
    /// Dotted path of the offending field, e.g. `check.url`.
    pub path: String,
    pub message: String,
}

/// A value of the request that another resource already holds (codes `slug-taken` and
/// `domain-taken`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ProblemConflict {
    /// Where the value is in the request: `slug`, or `domains.N`.
    pub path: String,
    /// The value, as it is stored (a domain lowercase, without a trailing dot).
    pub value: String,
}

/// RFC 9457 problem details with meshuptime extensions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Problem {
    /// `urn:meshuptime:problem:<code>`
    #[serde(rename = "type")]
    pub type_uri: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Stable machine-readable error code.
    pub code: String,
    /// Correlates with the `x-request-id` response header and server logs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Validation failures (code `validation-failed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<FieldError>>,
    /// Resource whose state is unknown (code `write-outcome-unknown`): check it before retrying.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    /// Every value of the request that another resource holds (codes `slug-taken` and
    /// `domain-taken`), in request order; `detail` names the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<Vec<ProblemConflict>>,
    /// Sent as the `Retry-After` header (not part of the body).
    #[serde(skip)]
    pub retry_after_secs: Option<u64>,
}

impl Problem {
    pub fn new(status: StatusCode, code: &str, title: &str) -> Self {
        Problem {
            type_uri: format!("urn:meshuptime:problem:{code}"),
            title: title.to_string(),
            status: status.as_u16(),
            detail: None,
            code: code.to_string(),
            request_id: None,
            errors: None,
            resource_id: None,
            conflicts: None,
            retry_after_secs: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Generic problem for a status produced outside our handlers (router 404/405, limits).
    pub fn for_status(status: StatusCode) -> Self {
        let (code, title) = match status.as_u16() {
            400 => ("invalid-request", "Invalid request"),
            401 => ("unauthorized", "Authentication required"),
            404 => ("not-found", "Not found"),
            405 => ("method-not-allowed", "Method not allowed"),
            408 => ("timeout", "Request timed out"),
            413 => ("payload-too-large", "Payload too large"),
            415 => ("unsupported-media-type", "Unsupported media type"),
            422 => ("validation-failed", "Validation failed"),
            429 => ("too-many-requests", "Too many requests"),
            503 => ("unavailable", "Service unavailable"),
            s if s >= 500 => ("internal", "Internal error"),
            _ => ("client-error", "Request rejected"),
        };
        Problem::new(status, code, title)
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = serde_json::to_vec(&self).unwrap_or_default();
        let mut resp = (status, body).into_response();
        let headers = resp.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROBLEM_CONTENT_TYPE),
        );
        if let Some(secs) = self.retry_after_secs {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(secs.max(1)));
        } else if status == StatusCode::SERVICE_UNAVAILABLE {
            headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        if status == StatusCode::UNAUTHORIZED {
            headers.insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"meshuptime\""),
            );
        }
        resp.extensions_mut().insert(self);
        resp
    }
}

/// Every error an API handler can return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    Unauthorized,
    NotFound,
    Gone,
    InvalidRequest(String),
    Validation(Vec<FieldError>),
    PayloadTooLarge,
    UnsupportedMediaType,
    PreconditionFailed,
    IdempotencyKeyReused,
    SpecUnsupported,
    StorageUnavailable,
    WriteOutcomeUnknown {
        resource_id: Option<String>,
    },
    Overloaded,
    /// A write kept losing a race with other writers of the same document.
    Busy,
    /// The node serves as many event streams as it may.
    TooManyStreams,
    /// The caller holds as many event streams as it may on this node.
    TooManyCallerStreams,
    Timeout,
    Internal,
    /// The principal lacks `scope`.
    Forbidden {
        scope: String,
    },
    /// A cookie-authenticated state change without a valid `X-CSRF-Token`.
    CsrfFailed,
    /// Account actions need a browser session, not an API or bootstrap token.
    SessionRequired,
    /// First-run setup without a usable bootstrap token: none, or a wrong, malformed or revoked
    /// one (one answer for all). Only `POST /api/v1/setup` answers this instead of
    /// `unauthorized`.
    BootstrapInvalid,
    /// First-run setup called with another credential (a session, an API or cluster token).
    BootstrapRequired,
    /// The session is too old for a sensitive action; sign in again.
    ReauthenticationRequired,
    RateLimited {
        retry_after_secs: u64,
    },
    SignInFailed,
    EnrollmentInvalid,
    CeremonyExpired,
    PasskeysNotConfigured,
    /// 409 with a stable code: `username-taken`, `last-admin`, `slug-taken` …, and for some a
    /// detail naming what clashed.
    Conflict {
        code: &'static str,
        title: &'static str,
        detail: Option<String>,
        /// The clashing values, for the `conflicts` extension (empty: none sent).
        conflicts: Vec<ProblemConflict>,
    },
    LimitReached {
        detail: String,
    },
    UserDeleted,
    /// The operation does not apply here (409 `not-applicable`), with why.
    NotApplicable {
        detail: String,
    },
}

impl ApiError {
    pub fn to_problem(&self) -> Problem {
        use StatusCode as S;
        match self {
            ApiError::Unauthorized => Problem::new(S::UNAUTHORIZED, "unauthorized", "Authentication required")
                .with_detail("send `Authorization: Bearer <token>`"),
            ApiError::NotFound => Problem::new(S::NOT_FOUND, "not-found", "Not found"),
            ApiError::Gone => Problem::new(S::GONE, "monitor-deleted", "Monitor deleted"),
            ApiError::InvalidRequest(detail) => {
                Problem::new(S::BAD_REQUEST, "invalid-request", "Invalid request").with_detail(detail.clone())
            }
            ApiError::Validation(errors) => {
                let mut p = Problem::new(S::UNPROCESSABLE_ENTITY, "validation-failed", "Validation failed");
                p.errors = Some(errors.clone());
                p
            }
            ApiError::PayloadTooLarge => Problem::new(S::PAYLOAD_TOO_LARGE, "payload-too-large", "Payload too large"),
            ApiError::UnsupportedMediaType => Problem::new(S::UNSUPPORTED_MEDIA_TYPE, "unsupported-media-type", "Unsupported media type")
                .with_detail("send `Content-Type: application/json`"),
            ApiError::PreconditionFailed => Problem::new(S::PRECONDITION_FAILED, "precondition-failed", "Precondition failed")
                .with_detail("If-Match does not name this node's current revision"),
            ApiError::IdempotencyKeyReused => {
                Problem::new(S::UNPROCESSABLE_ENTITY, "idempotency-key-reused", "Idempotency key reused")
                    .with_detail("this Idempotency-Key was already used with a different request body")
            }
            ApiError::SpecUnsupported => Problem::new(S::CONFLICT, "spec-unsupported", "Monitor is read-only on this node")
                .with_detail("the current revision was written by a newer version; upgrade this node to modify it"),
            ApiError::StorageUnavailable => {
                Problem::new(S::SERVICE_UNAVAILABLE, "storage-unavailable", "Local storage unavailable")
            }
            ApiError::WriteOutcomeUnknown { resource_id } => {
                let mut p = Problem::new(S::SERVICE_UNAVAILABLE, "write-outcome-unknown", "Write outcome unknown")
                    .with_detail("the write may or may not have been applied; read the resource, or retry with the same Idempotency-Key");
                p.resource_id.clone_from(resource_id);
                p
            }
            ApiError::Overloaded => Problem::new(S::SERVICE_UNAVAILABLE, "overloaded", "Server overloaded"),
            ApiError::Busy => {
                let mut p = Problem::new(S::SERVICE_UNAVAILABLE, "document-busy", "Concurrent document writes")
                    .with_detail("other writes to this document kept landing first; retry");
                p.retry_after_secs = Some(1);
                p
            }
            ApiError::TooManyStreams => {
                // 429, not 503: proxies bench a node after a few 503s, for all its traffic.
                let mut p = Problem::new(S::TOO_MANY_REQUESTS, "too-many-streams", "Too many event streams")
                    .with_detail("this node serves as many event streams as it may; retry later or on another node");
                p.retry_after_secs = Some(STREAMS_RETRY_AFTER_SECS);
                p
            }
            ApiError::TooManyCallerStreams => {
                let mut p = Problem::new(S::TOO_MANY_REQUESTS, "too-many-streams", "Too many event streams")
                    .with_detail("this caller holds as many event streams as it may on this node; close one or retry later");
                p.retry_after_secs = Some(STREAMS_RETRY_AFTER_SECS);
                p
            }
            ApiError::Timeout => Problem::new(S::SERVICE_UNAVAILABLE, "timeout", "Request timed out"),
            ApiError::Internal => Problem::new(S::INTERNAL_SERVER_ERROR, "internal", "Internal error"),
            ApiError::Forbidden { scope } => Problem::new(S::FORBIDDEN, "forbidden", "Permission denied")
                .with_detail(format!("requires `{scope}`")),
            ApiError::CsrfFailed => Problem::new(S::FORBIDDEN, "csrf-failed", "CSRF check failed")
                .with_detail("send the session's CSRF token in `X-CSRF-Token` (from `GET /api/v1/auth/session`)"),
            ApiError::BootstrapInvalid => Problem::new(S::UNAUTHORIZED, "bootstrap-invalid", "Bootstrap token invalid")
                .with_detail("send the bootstrap token as `Authorization: Bearer <token>`; this one is missing, wrong or revoked"),
            ApiError::BootstrapRequired => Problem::new(S::FORBIDDEN, "forbidden", "Permission denied")
                .with_detail("only the bootstrap token may run first-run setup"),
            ApiError::SessionRequired => Problem::new(S::FORBIDDEN, "session-required", "Browser session required")
                .with_detail("this action needs a signed-in browser session, not an API or bootstrap token"),
            ApiError::ReauthenticationRequired => {
                Problem::new(S::FORBIDDEN, "reauthentication-required", "Sign in again")
                    .with_detail("this action needs a recent sign-in; sign in with your passkey and retry")
            }
            ApiError::RateLimited { retry_after_secs } => {
                let mut p = Problem::new(S::TOO_MANY_REQUESTS, "rate-limited", "Too many requests");
                p.retry_after_secs = Some(*retry_after_secs);
                p
            }
            ApiError::SignInFailed => Problem::new(S::UNAUTHORIZED, "sign-in-failed", "Sign-in failed"),
            ApiError::EnrollmentInvalid => Problem::new(S::BAD_REQUEST, "enrollment-invalid", "Enrollment link invalid")
                .with_detail("the enrollment token is unknown, expired or already used; ask an administrator for a new one"),
            ApiError::CeremonyExpired => Problem::new(S::BAD_REQUEST, "ceremony-expired", "Passkey request expired")
                .with_detail("start again: the request expired, was already used, or was started on another node"),
            ApiError::PasskeysNotConfigured => {
                Problem::new(S::SERVICE_UNAVAILABLE, "passkeys-not-configured", "Passkeys not configured")
                    .with_detail("set `auth.passkeys` (rp_id and origins) on this node")
            }
            ApiError::Conflict {
                code,
                title,
                detail,
                conflicts,
            } => {
                let mut p = Problem::new(S::CONFLICT, code, title);
                p.detail.clone_from(detail);
                p.conflicts = (!conflicts.is_empty()).then(|| conflicts.clone());
                p
            }
            ApiError::LimitReached { detail } => {
                Problem::new(S::CONFLICT, "limit-reached", "Limit reached").with_detail(detail.clone())
            }
            ApiError::UserDeleted => Problem::new(S::GONE, "user-deleted", "User deleted"),
            ApiError::NotApplicable { detail } => {
                Problem::new(S::CONFLICT, "not-applicable", "Not applicable").with_detail(detail.clone())
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        self.to_problem().into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_contention_is_distinct_from_node_overload() {
        let r = ApiError::Busy.into_response();
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(r.headers().get(header::RETRY_AFTER).unwrap(), "1");
        let p = ApiError::Busy.to_problem();
        assert_eq!(p.code, "document-busy");
    }
}
