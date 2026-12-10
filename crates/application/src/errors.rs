use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::RevisionId;
use meshuptime_domain::monitor::SpecViolations;
use meshuptime_storage::StorageError;

/// Outcomes the API maps to Problem Details. `Internal` carries a log message only: it may
/// contain storage detail (SQL text) and must never be sent to clients.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("not found")]
    NotFound,
    #[error("monitor deleted (revision {revision})")]
    Deleted { revision: RevisionId },
    #[error(transparent)]
    Validation(SpecViolations),
    #[error("precondition failed; the current revision is {current}")]
    PreconditionFailed { current: RevisionId },
    /// An `If-Match` that is not the document's current ETag (a replicated config document,
    /// whose ETag is an event id rather than a monitor revision). Maps to the same 412.
    #[error("precondition failed; the current etag is {current}")]
    EtagMismatch { current: String },
    #[error("idempotency key already used for a different request")]
    IdempotencyKeyReused,
    #[error("monitor is managed by a newer build (spec version {spec_version})")]
    Unsupported { spec_version: u32 },
    #[error("storage unavailable")]
    StorageUnavailable,
    #[error("write outcome unknown for {resource_id}")]
    WriteOutcomeUnknown { resource_id: String },
    #[error("internal error: {0}")]
    Internal(String),
    /// No credential, or one that does not authenticate (the reason is logged, not returned).
    #[error("authentication required")]
    Unauthenticated,
    #[error("missing permission {scope}")]
    Forbidden { scope: Scope },
    /// The action needs a browser session (not an API token or the bootstrap token).
    #[error("a browser session is required")]
    SessionRequired,
    /// The action is the bootstrap token's alone (first-run setup); another credential asked.
    #[error("only the bootstrap token may do this")]
    BootstrapRequired,
    /// The action needs a session created within the recent-authentication window.
    #[error("sign in again to continue")]
    ReauthenticationRequired,
    /// The operation does not apply to this resource or node (a heartbeat token for a monitor
    /// that is not a heartbeat; local history on a node that does not check).
    #[error("{0}")]
    NotApplicable(String),
    #[error("{what} limit of {limit} reached")]
    LimitReached { what: &'static str, limit: usize },
    /// A state conflict with a stable machine-readable code (`username-taken`, `last-admin`,
    /// `last-passkey`).
    #[error("conflict: {code}")]
    Conflict { code: &'static str },
    /// A conflict whose detail names what clashed (`slug-taken`: the slug), and every value of
    /// the request that clashes, by path. Both are built from the request's own values, never
    /// from storage errors.
    #[error("conflict: {code}: {detail}")]
    ConflictDetail {
        code: &'static str,
        detail: String,
        conflicts: Vec<ConflictItem>,
    },
    /// A request the service can tell is malformed (a cursor from another listing): 400, with
    /// this fixed message.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("user deleted")]
    UserDeleted,
    #[error("invalid {field}: {message}")]
    InvalidInput {
        field: &'static str,
        message: String,
    },
    /// Any sign-in failure; the reason is logged, never returned.
    #[error("sign-in failed")]
    SignInFailed,
    /// Unknown, used, expired or unusable enrollment token (one answer for all).
    #[error("enrollment invalid")]
    EnrollmentInvalid,
    /// The WebAuthn ceremony is unknown on this node, already used, or expired.
    #[error("ceremony expired")]
    CeremonyExpired,
    #[error("passkeys are not configured")]
    PasskeysNotConfigured,
    #[error("overloaded")]
    Overloaded,
    /// A write kept losing a race with other writers of the same document; retry.
    #[error("busy")]
    Busy,
}

/// A value of a request that another resource already holds: its path in the request
/// (`slug`, `domains.1`) and the value (normalized as stored).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictItem {
    pub path: String,
    pub value: String,
}

/// A failed read.
pub(crate) fn read_error(e: StorageError) -> AppError {
    match e {
        StorageError::Unavailable(m)
        | StorageError::SchemaIncompatible(m)
        | StorageError::AmbiguousWrite(m) => {
            tracing::warn!(error = %m, "storage read failed");
            AppError::StorageUnavailable
        }
        StorageError::Rejected(m) | StorageError::Internal(m) => AppError::Internal(m),
    }
}

/// A failed write to `resource`: an unknown outcome names the resource so the client can check.
pub(crate) fn write_error(e: StorageError, resource: impl std::fmt::Display) -> AppError {
    match e {
        StorageError::AmbiguousWrite(m) => {
            tracing::warn!(error = %m, resource = %resource, "storage write outcome unknown");
            AppError::WriteOutcomeUnknown {
                resource_id: resource.to_string(),
            }
        }
        other => read_error(other),
    }
}
