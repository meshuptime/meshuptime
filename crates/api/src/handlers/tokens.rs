//! Every API token, for administrators (`tokens:read` / `tokens:write`): personal tokens and
//! cluster tokens (no owning user). Owners manage their own under `/api/v1/account/tokens`.

use super::auth::{audit_context, no_store};
use super::page_limit;
use crate::cursor::{decode_token_list, encode_token};
use crate::dto::account::{
    AdminTokenDto, AdminTokenPage, NewTokenRequest, TokenCreated, TokenListQuery,
};
use crate::extract::{ApiJson, ApiPath, ApiQuery};
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use meshuptime_application::{NewToken, TokenKind};
use meshuptime_domain::ids::CredentialId;

/// List tokens: personal, cluster and bootstrap (never the secrets).
#[utoipa::path(
    get,
    path = "/api/v1/tokens",
    operation_id = "list_tokens",
    tag = "tokens",
    description = "Without `kind`, cluster tokens come first, then bootstrap tokens (revoked ones are \
not listed), then personal ones. Each personal token \
names its owner in `user_label`: the owner's current username, resolved when the list is read. It is \
present only when the caller also holds `users:read`, and absent once the user is deleted.",
    params(TokenListQuery),
    responses(
        (status = 200, description = "A page of tokens", body = AdminTokenPage),
        (status = 400, description = "Invalid kind, cursor or limit", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `tokens:read`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_tokens(
    State(state): State<AppState>,
    auth: Auth,
    ApiQuery(q): ApiQuery<TokenListQuery>,
) -> Result<Json<AdminTokenPage>, ApiError> {
    let kind = q.kind.map(TokenKind::from);
    let after = q
        .cursor
        .as_deref()
        .map(|c| decode_token_list(c, kind))
        .transpose()?;
    let limit = page_limit(q.limit)?;
    let (tokens, next) = state
        .users
        .admin_list_tokens(&auth.principal, kind, after, limit)
        .await?;
    let owners = state
        .users
        .token_owner_labels(&auth.principal, &tokens)
        .await?;
    Ok(Json(AdminTokenPage {
        items: tokens
            .iter()
            .map(|t| AdminTokenDto::new(t, t.user_id.and_then(|u| owners.get(&u).cloned())))
            .collect(),
        next_cursor: next.as_deref().map(encode_token),
    }))
}

/// Mint a cluster token.
#[utoipa::path(
    post,
    path = "/api/v1/tokens",
    operation_id = "create_cluster_token",
    tag = "tokens",
    description = "A cluster token has no owning user and exactly the scopes requested, each of \
which must be within your own. Needs `tokens:write` and a browser session created in the last 15 \
minutes (or the bootstrap token); an API token cannot mint. The secret (`muc_…`) is returned \
once (`Cache-Control: no-store`); only its hash is stored.",
    request_body(content = NewTokenRequest, content_type = "application/json"),
    responses(
        (status = 201, description = "Created; store `token` now", body = TokenCreated),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `tokens:write` and a recent browser session, a scope beyond your own, or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Cluster token limit reached", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name, scopes or expiry", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_cluster_token(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewTokenRequest>,
) -> Result<Response, ApiError> {
    let (view, secret) = state
        .auth
        .create_cluster_token(
            &auth.principal,
            NewToken {
                name: body.name,
                scopes: body.scopes.into_iter().map(Into::into).collect(),
                expires_in_days: body.expires_in_days,
            },
            &audit_context(&headers),
        )
        .await?;
    Ok(no_store(
        (StatusCode::CREATED, Json(TokenCreated::new(&view, &secret))).into_response(),
    ))
}

/// One API token's metadata.
#[utoipa::path(
    get,
    path = "/api/v1/tokens/{id}",
    operation_id = "get_token",
    tag = "tokens",
    params(("id" = uuid::Uuid, Path, description = "Token id")),
    responses(
        (status = 200, description = "The token", body = AdminTokenDto),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `tokens:read`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such token", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_token(
    State(state): State<AppState>,
    auth: Auth,
    ApiPath(id): ApiPath<CredentialId>,
) -> Result<Json<AdminTokenDto>, ApiError> {
    let token = state.users.admin_get_token(&auth.principal, id).await?;
    let owners = state
        .users
        .token_owner_labels(&auth.principal, std::slice::from_ref(&token))
        .await?;
    let owner = token.user_id.and_then(|u| owners.get(&u).cloned());
    Ok(Json(AdminTokenDto::new(&token, owner)))
}

/// Revoke any token: personal, cluster or bootstrap.
#[utoipa::path(
    delete,
    path = "/api/v1/tokens/{id}",
    tag = "tokens",
    description = "The token stops working on this node at once, and on other nodes once the \
revocation replicates. A bootstrap token is marked revoked, not deleted, so it cannot come back; \
revoking one that is already revoked answers 404. The bootstrap token may revoke itself.",
    params(("id" = uuid::Uuid, Path, description = "Token id")),
    responses(
        (status = 204, description = "Revoked"),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Not authenticated", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Needs `tokens:write`, or `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such token", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn revoke_token(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<CredentialId>,
) -> Result<StatusCode, ApiError> {
    state
        .auth
        .revoke_token(&auth.principal, None, id, &audit_context(&headers))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
