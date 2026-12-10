//! First-run setup without a CLI: the bootstrap token creates the first administrator and an
//! enrollment link that, once finished, revokes that token (design 2026-12-07, § 3 and § 4).

use super::auth::{audit_context, no_store};
use super::users::USERS_ROUTE;
use crate::client_ip::ClientIp;
use crate::dto::setup::{SetupRequest, SetupResponse};
use crate::dto::user::{EnrollmentDto, UserDto};
use crate::extract::ApiJson;
use crate::limits::{check, rate_key};
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::{AppError, Principal};

pub const SETUP_ROUTE: &str = "/api/v1/setup";

/// The caller of `POST /api/v1/setup`, for this route only.
///
/// - The client address's rate limit is checked first, so every guess at the token counts and
///   a flood never reaches storage.
/// - Then the credential is read as [`Auth`] reads it. No credential, or one that does not
///   authenticate (wrong, malformed or revoked), is 401 `bootstrap-invalid`, a code the console
///   shows on its token field; every other route keeps its generic 401 `unauthorized`.
/// - A storage outage stays a 503, and a credential that authenticates is passed on whatever its
///   kind: the setup service refuses anything but the bootstrap token with 403.
pub struct SetupCaller(pub Principal);

impl FromRequestParts<AppState> for SetupCaller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let Ok(ClientIp(ip)) = ClientIp::from_request_parts(parts, state).await;
        check(&state.limiters.setup, &rate_key(ip), SETUP_ROUTE)?;
        match Auth::from_request_parts(parts, state).await {
            Ok(auth) if matches!(auth.principal, Principal::Anonymous) => {
                Err(ApiError::BootstrapInvalid)
            }
            Ok(auth) => Ok(SetupCaller(auth.principal)),
            Err(ApiError::Unauthorized) => Err(ApiError::BootstrapInvalid),
            Err(e) => Err(e),
        }
    }
}

/// Create the first administrator with the bootstrap token.
#[utoipa::path(
    post,
    path = "/api/v1/setup",
    tag = "auth",
    description = "First-run setup, open until any user has a passkey (`setup_required` in \
`GET /api/v1/auth/config`; this node's replica decides). Only the bootstrap token may call it: \
send it as `Authorization: Bearer <token>`. Creates an administrator and a one-time enrollment \
link, shown once (`Cache-Control: no-store`); finishing the link registers their passkey and \
revokes the bootstrap token that called setup (only that one). Calling again with the same \
username, while the administrator setup created still has no passkey, issues a fresh link (the \
earlier one stops working) and leaves the account as it is, so a failed passkey ceremony or a \
reloaded page resumes. Rate-limited per client address, before the token is checked.",
    request_body(content = SetupRequest, content_type = "application/json"),
    responses(
        (status = 201, description = "The administrator and their enrollment link", body = SetupResponse,
            headers(("Location" = String, description = "URL of the user"))),
        (status = 400, description = "Malformed JSON", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "`bootstrap-invalid`: no bootstrap token, or a wrong, malformed or revoked one", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Another kind of credential (a browser session, a personal or cluster token), or a session without `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`setup-complete`: a passkey exists, sign in instead (the CLI recovers a lost administrator); `username-taken`: the username belongs to a user setup did not create, or to one that is no longer an active administrator", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid username or display name", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many attempts from this address", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []))
)]
pub async fn setup(
    State(state): State<AppState>,
    SetupCaller(principal): SetupCaller,
    headers: HeaderMap,
    ApiJson(body): ApiJson<SetupRequest>,
) -> Result<Response, ApiError> {
    let out = state
        .setup
        .setup(
            &principal,
            &body.username,
            body.display_name.as_deref(),
            &audit_context(&headers),
        )
        .await
        .map_err(|e| match e {
            AppError::Unauthenticated => ApiError::BootstrapInvalid,
            e => ApiError::from(e),
        })?;
    let mut resp = (
        StatusCode::CREATED,
        Json(SetupResponse {
            user: UserDto::from(&out.user),
            enrollment: EnrollmentDto::from(&out.enrollment),
        }),
    )
        .into_response();
    if let Ok(location) = HeaderValue::from_str(&format!("{USERS_ROUTE}/{}", out.user.id)) {
        resp.headers_mut().insert(header::LOCATION, location);
    }
    Ok(no_store(resp))
}
