//! Sign-in, enrollment and session bodies. WebAuthn options and credentials pass through as
//! the JSON browsers produce (`PublicKeyCredential.toJSON()`), so they are free-form objects.

use super::user::UserDto;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct AuthConfigResponse {
    pub passkeys: PasskeysInfo,
    /// First-run setup is open: no user of any role has a passkey on this node's replica. It
    /// stays true while the first administrator exists but has not enrolled a passkey, and turns
    /// false as soon as anyone has one. While it is true, `POST /api/v1/setup` with the
    /// bootstrap token creates the first administrator.
    pub setup_required: bool,
    /// Name of the session cookie this node sets.
    pub session_cookie: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct PasskeysInfo {
    pub enabled: bool,
    /// The WebAuthn relying-party id (absent when passkeys are not configured).
    pub rp_id: Option<String>,
}

/// Start of a WebAuthn ceremony. Finish it on the same node within 5 minutes.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct CeremonyResponse {
    pub ceremony_id: String,
    /// `{"publicKey": …}` options for `navigator.credentials.create()` / `.get()` (sign-in
    /// options carry `mediation: "conditional"` for passkey autofill).
    #[schema(value_type = Object)]
    pub options: Value,
}

#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LoginFinishRequest {
    #[schema(max_length = 64)]
    pub ceremony_id: String,
    /// The assertion from `navigator.credentials.get()`, as JSON.
    #[schema(value_type = Object)]
    pub credential: Value,
}

#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentStartRequest {
    /// The one-time enrollment token (`mue_…`) from an administrator or the CLI.
    #[schema(max_length = 128)]
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct EnrollmentStartResponse {
    pub ceremony_id: String,
    #[schema(value_type = Object)]
    pub options: Value,
    pub user: EnrollingUser,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct EnrollingUser {
    pub username: Option<String>,
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentFinishRequest {
    #[schema(max_length = 64)]
    pub ceremony_id: String,
    /// The new credential from `navigator.credentials.create()`, as JSON.
    #[schema(value_type = Object)]
    pub credential: Value,
    /// A label for the passkey, such as the device name.
    #[schema(min_length = 1, max_length = 64)]
    pub passkey_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    User,
    Bootstrap,
    Cli,
    /// A cluster token (no user).
    Token,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Session,
    ApiToken,
    BootstrapToken,
    ClusterToken,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct PrincipalDto {
    pub kind: PrincipalKind,
    /// The signed-in user (absent for the bootstrap token).
    pub user: Option<UserDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct SessionResponse {
    pub principal: PrincipalDto,
    pub via: AuthMethod,
    /// Effective scopes (for an API token: its scopes capped by the owner's current role).
    pub permissions: Vec<String>,
    /// Send as `X-CSRF-Token` on cookie-authenticated requests other than GET/HEAD/OPTIONS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub csrf_token: Option<String>,
    /// When the session ends (sessions only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The session or token id; for a bootstrap token, the bootstrap credential's id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<Uuid>,
}
