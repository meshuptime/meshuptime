//! First-run setup (`POST /api/v1/setup`).

use super::user::{EnrollmentDto, UserDto};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The first administrator to create (or to resume, when setup already created them).
#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupRequest {
    /// 3–64 characters: lowercase letters, digits, `.`, `_` and `-`.
    pub username: String,
    /// Ignored when setup resumes an administrator it already created.
    pub display_name: Option<String>,
}

/// The administrator and their enrollment link: the same shapes `POST /api/v1/users` returns,
/// with the link always present.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct SetupResponse {
    pub user: UserDto,
    /// Shown once (`Cache-Control: no-store`). Finishing it registers the administrator's
    /// passkey and revokes the bootstrap token that called setup.
    pub enrollment: EnrollmentDto,
}
