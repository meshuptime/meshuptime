//! Accounts and access control.
//! Pure types: scopes and roles, users and their events, credentials, passkeys, audit records.

mod audit;
mod credential;
mod scope;
mod state;
mod user;

pub use audit::{
    AuditAction, AuditEvent, AuditTargetKind, MAX_AUDIT_DETAILS_BYTES, validate_audit,
};
pub use credential::{
    CredentialKind, CredentialRecord, MAX_API_TOKENS_PER_USER, MAX_CLUSTER_TOKENS,
    MAX_CREDENTIAL_ID_B64_CHARS, MAX_PASSKEY_JSON_BYTES, MAX_PASSKEYS_PER_USER,
    MAX_TOKEN_EXPIRY_DAYS, MAX_TOKEN_NAME_CHARS, PasskeyRecord, TokenHash, validate_credential,
    validate_passkey,
};
pub use scope::{Access, PermissionSet, Resource, Role, Scope};
pub use state::{UserChange, UserEvent, UserIdentity, UserState, next_user_clock};
pub use user::{Profile, UserStatus, Username};

/// A value that breaks an auth domain rule (from a request or from a replicated row).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthDomainError {
    #[error("unknown scope {0:?}")]
    InvalidScope(String),
    #[error("unknown role {0:?}")]
    InvalidRole(String),
    #[error("unknown user status {0:?}")]
    InvalidStatus(String),
    #[error("invalid username: {0}")]
    InvalidUsername(&'static str),
    #[error("invalid profile: {0}")]
    InvalidProfile(&'static str),
    #[error("invalid user event: {0}")]
    InvalidEvent(String),
    #[error("invalid credential: {0}")]
    InvalidCredential(&'static str),
    #[error("invalid passkey: {0}")]
    InvalidPasskey(&'static str),
    #[error("invalid audit event: {0}")]
    InvalidAudit(&'static str),
}
