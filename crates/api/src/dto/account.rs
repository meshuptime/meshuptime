//! The signed-in user's passkeys and API tokens.

use super::rfc3339;
use meshuptime_application::{PasskeyView, TokenKind, TokenView};
use meshuptime_domain::auth::Scope;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// A permission: `<resource>:read` or `<resource>:write` (write implies read).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum ScopeDto {
    #[serde(rename = "monitors:read")]
    MonitorsRead,
    #[serde(rename = "monitors:write")]
    MonitorsWrite,
    #[serde(rename = "nodes:read")]
    NodesRead,
    #[serde(rename = "mesh:read")]
    MeshRead,
    #[serde(rename = "mesh:write")]
    MeshWrite,
    #[serde(rename = "system:read")]
    SystemRead,
    #[serde(rename = "users:read")]
    UsersRead,
    #[serde(rename = "users:write")]
    UsersWrite,
    #[serde(rename = "tokens:read")]
    TokensRead,
    #[serde(rename = "tokens:write")]
    TokensWrite,
    #[serde(rename = "audit:read")]
    AuditRead,
    #[serde(rename = "incidents:read")]
    IncidentsRead,
    #[serde(rename = "incidents:write")]
    IncidentsWrite,
    #[serde(rename = "notifications:read")]
    NotificationsRead,
    #[serde(rename = "notifications:write")]
    NotificationsWrite,
    #[serde(rename = "status_pages:read")]
    StatusPagesRead,
    #[serde(rename = "status_pages:write")]
    StatusPagesWrite,
    #[serde(rename = "announcements:read")]
    AnnouncementsRead,
    #[serde(rename = "announcements:write")]
    AnnouncementsWrite,
}

impl From<ScopeDto> for Scope {
    fn from(s: ScopeDto) -> Self {
        match s {
            ScopeDto::MonitorsRead => Scope::MonitorsRead,
            ScopeDto::MonitorsWrite => Scope::MonitorsWrite,
            ScopeDto::NodesRead => Scope::NodesRead,
            ScopeDto::MeshRead => Scope::MeshRead,
            ScopeDto::MeshWrite => Scope::MeshWrite,
            ScopeDto::SystemRead => Scope::SystemRead,
            ScopeDto::UsersRead => Scope::UsersRead,
            ScopeDto::UsersWrite => Scope::UsersWrite,
            ScopeDto::TokensRead => Scope::TokensRead,
            ScopeDto::TokensWrite => Scope::TokensWrite,
            ScopeDto::AuditRead => Scope::AuditRead,
            ScopeDto::IncidentsRead => Scope::IncidentsRead,
            ScopeDto::IncidentsWrite => Scope::IncidentsWrite,
            ScopeDto::NotificationsRead => Scope::NotificationsRead,
            ScopeDto::NotificationsWrite => Scope::NotificationsWrite,
            ScopeDto::StatusPagesRead => Scope::StatusPagesRead,
            ScopeDto::StatusPagesWrite => Scope::StatusPagesWrite,
            ScopeDto::AnnouncementsRead => Scope::AnnouncementsRead,
            ScopeDto::AnnouncementsWrite => Scope::AnnouncementsWrite,
        }
    }
}

impl From<Scope> for ScopeDto {
    fn from(s: Scope) -> Self {
        match s {
            Scope::MonitorsRead => ScopeDto::MonitorsRead,
            Scope::MonitorsWrite => ScopeDto::MonitorsWrite,
            Scope::NodesRead => ScopeDto::NodesRead,
            Scope::MeshRead => ScopeDto::MeshRead,
            Scope::MeshWrite => ScopeDto::MeshWrite,
            Scope::SystemRead => ScopeDto::SystemRead,
            Scope::UsersRead => ScopeDto::UsersRead,
            Scope::UsersWrite => ScopeDto::UsersWrite,
            Scope::TokensRead => ScopeDto::TokensRead,
            Scope::TokensWrite => ScopeDto::TokensWrite,
            Scope::AuditRead => ScopeDto::AuditRead,
            Scope::IncidentsRead => ScopeDto::IncidentsRead,
            Scope::IncidentsWrite => ScopeDto::IncidentsWrite,
            Scope::NotificationsRead => ScopeDto::NotificationsRead,
            Scope::NotificationsWrite => ScopeDto::NotificationsWrite,
            Scope::StatusPagesRead => ScopeDto::StatusPagesRead,
            Scope::StatusPagesWrite => ScopeDto::StatusPagesWrite,
            Scope::AnnouncementsRead => ScopeDto::AnnouncementsRead,
            Scope::AnnouncementsWrite => ScopeDto::AnnouncementsWrite,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct PasskeyDto {
    pub id: Uuid,
    pub name: String,
    pub created_at: String,
}

impl From<&PasskeyView> for PasskeyDto {
    fn from(p: &PasskeyView) -> Self {
        PasskeyDto {
            id: p.id.as_uuid(),
            name: p.name.clone(),
            created_at: rfc3339(p.created_at),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct PasskeyList {
    pub items: Vec<PasskeyDto>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasskeyRegisterFinish {
    #[schema(max_length = 64)]
    pub ceremony_id: String,
    /// The new credential from `navigator.credentials.create()`, as JSON.
    #[schema(value_type = Object)]
    pub credential: Value,
    #[schema(min_length = 1, max_length = 64)]
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct TokenDto {
    pub id: Uuid,
    pub name: String,
    pub scopes: Vec<ScopeDto>,
    pub created_at: String,
    /// Absent: the token never expires.
    pub expires_at: Option<String>,
    pub expired: bool,
}

impl From<&TokenView> for TokenDto {
    fn from(t: &TokenView) -> Self {
        TokenDto {
            id: t.id.as_uuid(),
            name: t.name.clone(),
            scopes: t.scopes.iter().copied().map(ScopeDto::from).collect(),
            created_at: rfc3339(t.created_at),
            expires_at: t.expires_at.map(rfc3339),
            expired: t.expired,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct TokenList {
    pub items: Vec<TokenDto>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewTokenRequest {
    #[schema(min_length = 1, max_length = 64)]
    pub name: String,
    /// At least one; each must be within your role.
    pub scopes: Vec<ScopeDto>,
    /// 1-3650 days; omit for a token that never expires.
    #[schema(minimum = 1, maximum = 3650)]
    pub expires_in_days: Option<u32>,
}

/// A new API token. `token` is shown only in this response; store it now.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct TokenCreated {
    pub token: String,
    pub id: Uuid,
    /// `personal` (owned by the user who made it) or `cluster` (no owner).
    pub kind: TokenKindDto,
    pub name: String,
    pub scopes: Vec<ScopeDto>,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub expired: bool,
}

impl TokenCreated {
    pub fn new(view: &TokenView, secret: &SecretString) -> Self {
        let info = TokenDto::from(view);
        TokenCreated {
            token: secret.expose_secret().to_string(),
            id: info.id,
            kind: view.kind.into(),
            name: info.name,
            scopes: info.scopes,
            created_at: info.created_at,
            expires_at: info.expires_at,
            expired: info.expired,
        }
    }
}

/// Which tokens: a user's personal access tokens, cluster tokens (no owning user) or the
/// operator's bootstrap tokens (no owning user).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenKindDto {
    Personal,
    Cluster,
    Bootstrap,
}

impl From<TokenKindDto> for TokenKind {
    fn from(k: TokenKindDto) -> Self {
        match k {
            TokenKindDto::Personal => TokenKind::Personal,
            TokenKindDto::Cluster => TokenKind::Cluster,
            TokenKindDto::Bootstrap => TokenKind::Bootstrap,
        }
    }
}

impl From<TokenKind> for TokenKindDto {
    fn from(k: TokenKind) -> Self {
        match k {
            TokenKind::Personal => TokenKindDto::Personal,
            TokenKind::Cluster => TokenKindDto::Cluster,
            TokenKind::Bootstrap => TokenKindDto::Bootstrap,
        }
    }
}

/// Query of `GET /api/v1/tokens`.
#[derive(Clone, Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct TokenListQuery {
    /// Only tokens of this kind. Without it, cluster tokens come first, then bootstrap tokens, then
    /// personal ones.
    pub kind: Option<TokenKindDto>,
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

/// An API token as an administrator sees it: metadata and owner, never the secret.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AdminTokenDto {
    pub id: Uuid,
    pub kind: TokenKindDto,
    /// The owning user; absent for cluster and bootstrap tokens.
    pub user_id: Option<Uuid>,
    /// The owner's current username, resolved when the list is read; present only when the
    /// caller also holds `users:read`; absent for cluster and bootstrap tokens and once the user
    /// is deleted (erased).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_label: Option<String>,
    /// Who minted it, e.g. `user:<id>`, `token:<id>` or `bootstrap-admin`.
    pub created_by: String,
    pub name: String,
    pub scopes: Vec<ScopeDto>,
    pub created_at: String,
    /// Absent: the token never expires.
    pub expires_at: Option<String>,
    pub expired: bool,
}

impl AdminTokenDto {
    pub fn new(t: &TokenView, user_label: Option<String>) -> Self {
        AdminTokenDto {
            id: t.id.as_uuid(),
            kind: t.kind.into(),
            user_id: t.user_id.map(|u| u.as_uuid()),
            user_label,
            created_by: t.created_by.to_string(),
            name: t.name.clone(),
            scopes: t.scopes.iter().copied().map(ScopeDto::from).collect(),
            created_at: rfc3339(t.created_at),
            expires_at: t.expires_at.map(rfc3339),
            expired: t.expired,
        }
    }
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AdminTokenPage {
    pub items: Vec<AdminTokenDto>,
    /// Pass as `cursor` for the next page; absent on the last one.
    pub next_cursor: Option<String>,
}
