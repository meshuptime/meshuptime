//! User administration: `users:read` to read, `users:write` to change.
//!
//! - Creating a user or an enrollment link mints a credential, so it needs a browser session or
//!   the bootstrap token (an API token gets 403 `session-required`), signed in within the last
//!   15 minutes.
//! - Role and status changes, deletion and passkey removal need a recent session too.
//! - Profile edits do not.

use super::auth::{audit_context, no_store};
use super::page_limit;
use crate::cursor::{decode_user, encode_user};
use crate::dto::account::{PasskeyDto, PasskeyList};
use crate::dto::user::{
    EnrollmentDto, NewUserRequest, UserCreatedResponse, UserDto, UserListQuery, UserPage,
    UserPatchRequest,
};
use crate::extract::{ApiJson, ApiPath, ApiPath2, ApiQuery, idempotency_key};
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::{NewUser, RequestContext, UserPatch};
use meshuptime_domain::auth::Profile;
use meshuptime_domain::ids::{PasskeyId, UserId};

pub const USERS_ROUTE: &str = "/api/v1/users";

/// List users.
#[utoipa::path(
    get,
    path = "/api/v1/users",
    tag = "users",
    description = "In id order. Deleted users are left out unless `include_deleted=true`; a page can \
then be shorter than `limit`.",
    params(UserListQuery),
    responses(
        (status = 200, description = "A page of users", body = UserPage),
        (status = 400, description = "Invalid cursor or limit", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:read`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_users(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(q): ApiQuery<UserListQuery>,
) -> Result<Json<UserPage>, ApiError> {
    let after = q.cursor.as_deref().map(decode_user).transpose()?;
    let limit = page_limit(q.limit)?;
    let (users, next) = state
        .users
        .list_users(&auth.principal, after, limit, q.include_deleted)
        .await?;
    Ok(Json(UserPage {
        items: users.iter().map(UserDto::from).collect(),
        next_cursor: next.as_deref().map(encode_user),
    }))
}

/// Create a user and a one-time enrollment link.
#[utoipa::path(
    post,
    path = "/api/v1/users",
    tag = "users",
    description = "Needs `users:write` and a browser session (or the bootstrap token) signed in within \
the last 15 minutes. The response carries an enrollment token, shown once (`Cache-Control: \
no-store`): the new user opens the enrollment link and registers a passkey. Send an \
`Idempotency-Key` to make retries safe: a replay returns the user with status 200, \
`Idempotent-Replayed: true` and no token.",
    params(("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters")),
    request_body(content = NewUserRequest, content_type = "application/json"),
    responses(
        (status = 201, description = "Created", body = UserCreatedResponse,
            headers(("Location" = String, description = "URL of the user"))),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = UserCreatedResponse,
            headers(("Idempotent-Replayed" = String, description = "`true`"), ("Location" = String, description = "URL of the user"))),
        (status = 400, description = "Malformed JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:write`, a browser session (`session-required`) signed in recently (`reauthentication-required`), or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Username taken", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid username, role or profile", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_user(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewUserRequest>,
) -> Result<Response, ApiError> {
    let request = RequestContext {
        principal: auth.principal.actor_id(),
        node_id: state.node_id,
        idempotency_key: idempotency_key(&headers)?,
        method: "POST",
        route: USERS_ROUTE,
    };
    let created = state
        .users
        .create_user(
            &auth.principal,
            NewUser {
                username: body.username,
                role: body.role.into(),
                profile: Profile {
                    display_name: body.display_name,
                    email: body.email,
                },
            },
            &request,
            &audit_context(&headers),
        )
        .await?;
    let status = if created.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let mut resp = (
        status,
        Json(UserCreatedResponse {
            user: UserDto::from(&created.user),
            enrollment: created.enrollment.as_ref().map(EnrollmentDto::from),
        }),
    )
        .into_response();
    if let Ok(location) = HeaderValue::from_str(&format!("{USERS_ROUTE}/{}", created.user.id)) {
        resp.headers_mut().insert(header::LOCATION, location);
    }
    if !created.created {
        resp.headers_mut()
            .insert("idempotent-replayed", HeaderValue::from_static("true"));
    }
    Ok(no_store(resp))
}

/// Get a user.
#[utoipa::path(
    get,
    path = "/api/v1/users/{id}",
    tag = "users",
    description = "A deleted user is still returned, with status `deleted` and no personal data.",
    params(("id" = uuid::Uuid, Path, description = "User id")),
    responses(
        (status = 200, description = "The user", body = UserDto),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:read`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such user", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_user(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(id): ApiPath<UserId>,
) -> Result<Json<UserDto>, ApiError> {
    let user = state.users.get_user(&auth.principal, id).await?;
    Ok(Json(UserDto::from(&user)))
}

/// Change a user's role, status or profile.
#[utoipa::path(
    patch,
    path = "/api/v1/users/{id}",
    tag = "users",
    description = "Only the fields sent change; `null` clears `display_name` or `email`. Changing \
`role` or `status` needs a session signed in within the last 15 minutes. Disabling a user signs \
them out everywhere and revokes their API tokens and enrollment links. The last active \
administrator cannot be demoted or disabled (409 `last-admin`).",
    params(("id" = uuid::Uuid, Path, description = "User id")),
    request_body(content = UserPatchRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "The updated user", body = UserDto),
        (status = 400, description = "Malformed id or JSON", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:write`, a recent sign-in (`reauthentication-required`), or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such user", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "It would leave no active administrator", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "The user is deleted", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Unknown field or invalid value", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn update_user(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<UserId>,
    ApiJson(body): ApiJson<UserPatchRequest>,
) -> Result<Json<UserDto>, ApiError> {
    let patch = UserPatch {
        role: body.role.map(Into::into),
        status: body.status.map(Into::into),
        profile: None,
        display_name: body.display_name,
        email: body.email,
    };
    let user = state
        .users
        .update_user(&auth.principal, id, patch, &audit_context(&headers))
        .await?;
    Ok(Json(UserDto::from(&user)))
}

/// Delete a user for good.
#[utoipa::path(
    delete,
    path = "/api/v1/users/{id}",
    tag = "users",
    description = "Needs a session signed in within the last 15 minutes. Revokes every credential, \
erases the username and profile, and keeps the user id (so audit entries still resolve). Deleting \
twice is a no-op. The last active administrator cannot be deleted (409 `last-admin`).",
    params(("id" = uuid::Uuid, Path, description = "User id")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:write`, a recent sign-in, or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such user", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The last active administrator", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn delete_user(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<UserId>,
) -> Result<StatusCode, ApiError> {
    state
        .users
        .delete_user(&auth.principal, id, &audit_context(&headers))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Issue a new enrollment link (recovery, or another device).
#[utoipa::path(
    post,
    path = "/api/v1/users/{id}/enrollments",
    operation_id = "create_user_enrollment",
    tag = "users",
    description = "Needs `users:write` and a browser session (or the bootstrap token) signed in within \
the last 15 minutes. Earlier unused links for the user stop working. The token is shown once.",
    params(("id" = uuid::Uuid, Path, description = "User id")),
    responses(
        (status = 201, description = "Issued", body = EnrollmentDto),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:write`, a browser session (`session-required`) signed in recently, or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such user", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "The user is deleted", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_enrollment(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<UserId>,
) -> Result<Response, ApiError> {
    let issued = state
        .users
        .issue_enrollment(&auth.principal, id, &audit_context(&headers))
        .await?;
    Ok(no_store(
        (StatusCode::CREATED, Json(EnrollmentDto::from(&issued))).into_response(),
    ))
}

/// A user's passkeys.
#[utoipa::path(
    get,
    path = "/api/v1/users/{id}/passkeys",
    tag = "users",
    params(("id" = uuid::Uuid, Path, description = "User id")),
    responses(
        (status = 200, description = "The user's passkeys", body = PasskeyList),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:read`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such user", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_user_passkeys(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(id): ApiPath<UserId>,
) -> Result<Json<PasskeyList>, ApiError> {
    state.users.get_user(&auth.principal, id).await?;
    let passkeys = state.auth.user_passkeys(&auth.principal, id).await?;
    Ok(Json(PasskeyList {
        items: passkeys.iter().map(PasskeyDto::from).collect(),
    }))
}

/// Remove one of a user's passkeys (lost-device recovery; the last one may go too).
#[utoipa::path(
    delete,
    path = "/api/v1/users/{id}/passkeys/{passkey_id}",
    tag = "users",
    description = "Needs `users:write` and a session signed in within the last 15 minutes. Issue a new \
enrollment link so the user can register a replacement.",
    params(
        ("id" = uuid::Uuid, Path, description = "User id"),
        ("passkey_id" = uuid::Uuid, Path, description = "Passkey id"),
    ),
    responses(
        (status = 204, description = "Removed"),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:write`, a recent sign-in, or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such passkey for the user", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn delete_user_passkey(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath2(id, passkey_id): ApiPath2<UserId, PasskeyId>,
) -> Result<StatusCode, ApiError> {
    state
        .auth
        .delete_passkey(&auth.principal, id, passkey_id, &audit_context(&headers))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sign a user out everywhere.
#[utoipa::path(
    post,
    path = "/api/v1/users/{id}/sessions/revoke",
    tag = "users",
    description = "Ends every browser session of the user, on every node once it replicates. API \
tokens are not affected.",
    params(("id" = uuid::Uuid, Path, description = "User id")),
    responses(
        (status = 204, description = "Signed out everywhere"),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `users:write`, or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such user", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn revoke_user_sessions(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<UserId>,
) -> Result<StatusCode, ApiError> {
    state
        .auth
        .revoke_sessions(&auth.principal, id, &audit_context(&headers))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
