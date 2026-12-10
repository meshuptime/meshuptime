//! Users as the API shows them.

use super::rfc3339;
use meshuptime_application::{EnrollmentIssued, UserView};
use meshuptime_domain::auth::{Role, UserStatus};
use secrecy::ExposeSecret;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Install-wide role: `viewer` reads, `editor` also manages monitors, `admin` manages users,
/// tokens and the audit log too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleDto {
    Admin,
    Editor,
    Viewer,
}

impl From<Role> for RoleDto {
    fn from(r: Role) -> Self {
        match r {
            Role::Admin => RoleDto::Admin,
            Role::Editor => RoleDto::Editor,
            Role::Viewer => RoleDto::Viewer,
        }
    }
}

impl From<RoleDto> for Role {
    fn from(r: RoleDto) -> Self {
        match r {
            RoleDto::Admin => Role::Admin,
            RoleDto::Editor => Role::Editor,
            RoleDto::Viewer => Role::Viewer,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum UserStatusDto {
    Active,
    Disabled,
    Deleted,
}

impl From<UserStatus> for UserStatusDto {
    fn from(s: UserStatus) -> Self {
        match s {
            UserStatus::Active => UserStatusDto::Active,
            UserStatus::Disabled => UserStatusDto::Disabled,
            UserStatus::Deleted => UserStatusDto::Deleted,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct UserDto {
    pub id: Uuid,
    /// Absent once the user is deleted (deletion erases personal data).
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub email: Option<String>,
    /// Absent only for a corrupt or partially replicated user.
    pub role: Option<RoleDto>,
    pub status: UserStatusDto,
    pub created_at: String,
}

impl From<&UserView> for UserDto {
    fn from(v: &UserView) -> Self {
        UserDto {
            id: v.id.as_uuid(),
            username: v.username.as_ref().map(|u| u.as_str().to_string()),
            display_name: v.display_name.clone(),
            email: v.email.clone(),
            role: v.role.map(RoleDto::from),
            status: v.status.into(),
            created_at: rfc3339(v.created_at),
        }
    }
}

/// `POST /api/v1/users`.
#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewUserRequest {
    /// 3–64 characters: lowercase letters, digits, `.`, `_` and `-`.
    pub username: String,
    pub role: RoleDto,
    pub display_name: Option<String>,
    pub email: Option<String>,
}

/// A status an administrator can set (deletion is `DELETE /api/v1/users/{id}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SettableStatusDto {
    Active,
    Disabled,
}

impl From<SettableStatusDto> for UserStatus {
    fn from(s: SettableStatusDto) -> Self {
        match s {
            SettableStatusDto::Active => UserStatus::Active,
            SettableStatusDto::Disabled => UserStatus::Disabled,
        }
    }
}

/// Present-and-null deserializes to `Some(None)`, absent to `None` (with `#[serde(default)]`).
fn nullable<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

/// `PATCH /api/v1/users/{id}`: only the fields present change; `null` clears a profile field.
#[derive(Clone, Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UserPatchRequest {
    pub role: Option<RoleDto>,
    pub status: Option<SettableStatusDto>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable)]
    pub display_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>, nullable)]
    pub email: Option<Option<String>>,
}

/// A one-time enrollment link for registering a passkey.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct EnrollmentDto {
    /// Shown once (`Cache-Control: no-store`); only its hash is stored.
    pub token: String,
    pub expires_at: String,
}

impl From<&EnrollmentIssued> for EnrollmentDto {
    fn from(e: &EnrollmentIssued) -> Self {
        EnrollmentDto {
            token: e.token.expose_secret().to_string(),
            expires_at: rfc3339(e.expires_at),
        }
    }
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct UserCreatedResponse {
    pub user: UserDto,
    /// Absent on an `Idempotency-Key` replay (the token was shown once).
    pub enrollment: Option<EnrollmentDto>,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct UserPage {
    pub items: Vec<UserDto>,
    /// Pass as `cursor` for the next page; absent on the last one.
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct UserListQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
    /// Include deleted users (default false).
    #[serde(default)]
    pub include_deleted: bool,
}

/// `cursor` and `limit` for the other admin listings.
#[derive(Clone, Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}
