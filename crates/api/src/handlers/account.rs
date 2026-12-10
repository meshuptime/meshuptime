//! The signed-in user's own passkeys, API tokens and sessions. Every route needs a browser
//! session (an API token or the bootstrap token gets 403 `session-required`).

use super::auth::{audit_context, no_store};
use crate::cookies;
use crate::dto::account::{
    NewTokenRequest, PasskeyDto, PasskeyList, PasskeyRegisterFinish, TokenCreated, TokenDto,
    TokenList,
};
use crate::dto::auth::CeremonyResponse;
use crate::extract::{ApiJson, ApiPath};
use crate::limits::check;
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::NewToken;
use meshuptime_domain::ids::{CredentialId, PasskeyId};
use std::time::Instant;

const REGISTER: &str = "/api/v1/account/passkeys/register";

/// Your passkeys.
#[utoipa::path(
    get,
    path = "/api/v1/account/passkeys",
    tag = "account",
    responses(
        (status = 200, description = "Your passkeys", body = PasskeyList),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn list_passkeys(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<PasskeyList>, ApiError> {
    let user = auth.principal.require_session()?;
    let items = state.auth.list_passkeys(user.user_id).await?;
    Ok(Json(PasskeyList {
        items: items.iter().map(PasskeyDto::from).collect(),
    }))
}

/// Start adding a passkey to your account.
#[utoipa::path(
    post,
    path = "/api/v1/account/passkeys/register/start",
    tag = "account",
    description = "Needs a session created in the last 15 minutes (otherwise 403 \
`reauthentication-required`: sign in again). Finish on the same node within 5 minutes.",
    responses(
        (status = 200, description = "Ceremony started", body = CeremonyResponse),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a recent browser session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Passkey limit reached", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many attempts", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Passkeys not configured", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn register_start(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<CeremonyResponse>, ApiError> {
    let user = auth.principal.require_session()?;
    check(
        &state.limiters.register,
        &user.user_id.to_string(),
        REGISTER,
    )?;
    let c = state
        .auth
        .start_passkey_registration(user, Instant::now())
        .await?;
    Ok(Json(CeremonyResponse {
        ceremony_id: c.ceremony_id,
        options: c.options,
    }))
}

/// Finish adding a passkey.
#[utoipa::path(
    post,
    path = "/api/v1/account/passkeys/register/finish",
    tag = "account",
    request_body(content = PasskeyRegisterFinish, content_type = "application/json"),
    responses(
        (status = 201, description = "Passkey added", body = PasskeyDto),
        (status = 400, description = "Ceremony expired, used, or started on another node", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Passkey limit reached", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name, or the credential could not be verified or is already registered", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many attempts", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn register_finish(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasskeyRegisterFinish>,
) -> Result<Response, ApiError> {
    let user = auth.principal.require_session()?;
    check(
        &state.limiters.register,
        &user.user_id.to_string(),
        REGISTER,
    )?;
    let view = state
        .auth
        .finish_passkey_registration(
            user,
            &body.ceremony_id,
            &body.credential,
            &body.name,
            &audit_context(&headers),
            Instant::now(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(PasskeyDto::from(&view))).into_response())
}

/// Remove one of your passkeys (not the last one).
#[utoipa::path(
    delete,
    path = "/api/v1/account/passkeys/{id}",
    tag = "account",
    description = "Needs a recent session. Other nodes stop accepting the passkey once the deletion \
replicates.",
    params(("id" = uuid::Uuid, Path, description = "Passkey id")),
    responses(
        (status = 204, description = "Removed"),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a recent browser session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such passkey on your account", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "It is your last passkey", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn delete_passkey(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<PasskeyId>,
) -> Result<StatusCode, ApiError> {
    let user = auth.principal.require_session()?;
    state
        .auth
        .delete_passkey(&auth.principal, user.user_id, id, &audit_context(&headers))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Your API tokens (never the secrets).
#[utoipa::path(
    get,
    path = "/api/v1/account/tokens",
    operation_id = "list_account_tokens",
    tag = "account",
    responses(
        (status = 200, description = "Your API tokens", body = TokenList),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn list_tokens(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<TokenList>, ApiError> {
    let user = auth.principal.require_session()?;
    let tokens = state.auth.list_tokens(user.user_id).await?;
    Ok(Json(TokenList {
        items: tokens.iter().map(TokenDto::from).collect(),
    }))
}

/// Create an API token.
#[utoipa::path(
    post,
    path = "/api/v1/account/tokens",
    operation_id = "create_account_token",
    tag = "account",
    description = "Needs a session created in the last 15 minutes. Every scope must be within your \
role; the token can never do more than your current role allows. The secret is returned once \
(`Cache-Control: no-store`); only its hash is stored.",
    request_body(content = NewTokenRequest, content_type = "application/json"),
    responses(
        (status = 201, description = "Created; store `token` now", body = TokenCreated),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "A scope beyond your role, not a recent browser session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Token limit reached", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name, scopes or expiry", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn create_token(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewTokenRequest>,
) -> Result<Response, ApiError> {
    let user = auth.principal.require_session()?;
    let (view, secret) = state
        .auth
        .create_token(
            user,
            NewToken {
                name: body.name,
                scopes: body.scopes.into_iter().map(Into::into).collect(),
                expires_in_days: body.expires_in_days,
            },
            &audit_context(&headers),
        )
        .await?;
    let created = TokenCreated::new(&view, &secret);
    Ok(no_store(
        (StatusCode::CREATED, Json(created)).into_response(),
    ))
}

/// Revoke one of your API tokens.
#[utoipa::path(
    delete,
    path = "/api/v1/account/tokens/{id}",
    tag = "account",
    description = "Other nodes stop accepting the token once the deletion replicates.",
    params(("id" = uuid::Uuid, Path, description = "Token id")),
    responses(
        (status = 204, description = "Revoked"),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such token of yours", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn delete_token(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<CredentialId>,
) -> Result<StatusCode, ApiError> {
    let user = auth.principal.require_session()?;
    state
        .auth
        .revoke_token(
            &auth.principal,
            Some(user.user_id),
            id,
            &audit_context(&headers),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sign out everywhere.
#[utoipa::path(
    post,
    path = "/api/v1/account/sessions/revoke",
    tag = "account",
    description = "Ends every session of your account, this one included. API tokens are not \
affected. Other nodes follow once the change replicates.",
    responses(
        (status = 204, description = "Signed out everywhere",
            headers(("Set-Cookie" = String, description = "Clears the session cookie"))),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn revoke_sessions(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = auth.principal.require_session()?;
    state
        .auth
        .revoke_sessions(&auth.principal, user.user_id, &audit_context(&headers))
        .await?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        cookies::clear(state.auth_http.cookie_name(), state.auth_http.cookie_secure),
    );
    Ok(resp)
}
