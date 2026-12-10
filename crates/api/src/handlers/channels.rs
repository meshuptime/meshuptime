use super::{context, page_limit};
use crate::dto::channels::{
    ChannelPage, ChannelResponse, ChannelWrite, ListChannelsQuery, NotificationQueued,
};
use crate::extract::{ApiJson, ApiPath, ApiQuery, if_match_id};
use crate::{ApiError, AppState, Auth, Problem, cursor};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::ChannelView;
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};

pub const CHANNELS_ROUTE: &str = "/api/v1/notification-channels";
pub const CHANNEL_ROUTE: &str = "/api/v1/notification-channels/{id}";
pub const CHANNEL_TEST_ROUTE: &str = "/api/v1/notification-channels/{id}/test";

fn channel_response(status: StatusCode, view: &ChannelView) -> Response {
    let mut resp = (status, Json(ChannelResponse::from(view))).into_response();
    if let Ok(tag) = HeaderValue::from_str(&format!("\"{}\"", view.etag)) {
        resp.headers_mut().insert(header::ETAG, tag);
    }
    resp
}

fn replayed(resp: &mut Response) {
    resp.headers_mut()
        .insert("idempotent-replayed", HeaderValue::from_static("true"));
}

/// Create a notification channel.
#[utoipa::path(
    post,
    path = "/api/v1/notification-channels",
    tag = "notification-channels",
    description = "Creates a channel: where notifications about incidents go, and which monitors and events \
it hears about. Secrets are never sent through the API: a Slack or Discord channel names its webhook \
URL by `url_ref`, a signed webhook names its signing secret by `secret_ref`, and each node that can \
deliver the channel holds the secret in a local file configured under `notifications.secrets` (see \
`deliverable_by`). The write is durable on this node when the response is sent and replicates to other \
nodes asynchronously; until then they return 404 for it. Send an `Idempotency-Key` to make retries \
safe: a retry with the same key and body returns the original channel with status 200 and \
`Idempotent-Replayed: true`, on any node that has received it.",
    params(("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters")),
    request_body(content = ChannelWrite, content_type = "application/json"),
    responses(
        (status = 201, description = "Created", body = ChannelResponse,
            headers(("Location" = String, description = "URL of the channel"), ("ETag" = String, description = "Quoted id of the current version"))),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = ChannelResponse,
            headers(("Idempotent-Replayed" = String, description = "`true`"), ("Location" = String, description = "URL of the channel"), ("ETag" = String, description = "Quoted id of the current version"))),
        (status = 400, description = "Malformed JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid channel, or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_channel(
    auth: Auth,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ChannelWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::NotificationsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", CHANNELS_ROUTE)?;
    let created = state.channels.create(&ctx, body.into()).await?;
    let mut resp = channel_response(
        if created.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        &created.view,
    );
    if let Ok(location) = HeaderValue::from_str(&format!("{CHANNELS_ROUTE}/{}", created.view.id)) {
        resp.headers_mut().insert(header::LOCATION, location);
    }
    if !created.created {
        replayed(&mut resp);
    }
    Ok(resp)
}

/// List notification channels.
#[utoipa::path(
    get,
    path = "/api/v1/notification-channels",
    tag = "notification-channels",
    description = "Lists live channels in id order from this node's replica; recent writes on other nodes may \
not be visible yet. Follow `next_cursor` until it is absent.",
    params(ListChannelsQuery),
    responses(
        (status = 200, description = "A page of channels", body = ChannelPage),
        (status = 400, description = "Invalid limit or cursor", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_channels(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ListChannelsQuery>,
) -> Result<Json<ChannelPage>, ApiError> {
    auth.require(Scope::NotificationsRead)?;
    let limit = page_limit(query.limit)?;
    let after = query
        .cursor
        .as_deref()
        .map(cursor::decode_channel)
        .transpose()?;
    let (views, next) = state.channels.list(after, limit as usize).await?;
    Ok(Json(ChannelPage {
        items: views.iter().map(ChannelResponse::from).collect(),
        next_cursor: next.as_ref().map(cursor::encode_channel),
    }))
}

/// Get a notification channel.
#[utoipa::path(
    get,
    path = "/api/v1/notification-channels/{id}",
    tag = "notification-channels",
    description = "Returns the channel as this node currently sees it. Another node may briefly show an older \
version or 404 until replication catches up.",
    params(("id" = uuid::Uuid, Path, description = "Channel id")),
    responses(
        (status = 200, description = "The channel", body = ChannelResponse,
            headers(("ETag" = String, description = "Quoted id of the current version, for If-Match"))),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_channel(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
) -> Result<Response, ApiError> {
    auth.require(Scope::NotificationsRead)?;
    let view = state.channels.get(id).await?;
    Ok(channel_response(StatusCode::OK, &view))
}

/// Replace a notification channel.
#[utoipa::path(
    put,
    path = "/api/v1/notification-channels/{id}",
    tag = "notification-channels",
    description = "Replaces the channel's configuration with a new version. `If-Match` is checked against this \
node's current version only: two nodes can accept concurrent edits, and every node then converges on the \
newer one. The write is durable on this node when the response is sent and replicates asynchronously.",
    params(
        ("id" = uuid::Uuid, Path, description = "Channel id"),
        ("If-Match" = Option<String>, Header, description = "Quoted id from ETag, or `*`"),
    ),
    request_body(content = ChannelWrite, content_type = "application/json"),
    responses(
        (status = 200, description = "Updated", body = ChannelResponse,
            headers(("ETag" = String, description = "Quoted id of the current version"))),
        (status = 400, description = "Malformed id, JSON or If-Match", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current version", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid channel", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn replace_channel(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ChannelWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::NotificationsWrite)?;
    let expected = if_match_id::<ConfigDocEventId>(&headers)?;
    let ctx = context(&state, principal, &headers, "PUT", CHANNEL_ROUTE)?;
    let view = state
        .channels
        .replace(&ctx, id, body.into(), expected)
        .await?;
    Ok(channel_response(StatusCode::OK, &view))
}

/// Delete a notification channel.
#[utoipa::path(
    delete,
    path = "/api/v1/notification-channels/{id}",
    tag = "notification-channels",
    description = "Deletes the channel for good (its id is never reused). Notifications already queued for it \
are still listed. The write is durable on this node when the response is sent and replicates \
asynchronously.",
    params(
        ("id" = uuid::Uuid, Path, description = "Channel id"),
        ("If-Match" = Option<String>, Header, description = "Quoted id from ETag, or `*`"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "Malformed id or If-Match", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or already deleted", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current version", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn delete_channel(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let principal = auth.require(Scope::NotificationsWrite)?;
    let expected = if_match_id::<ConfigDocEventId>(&headers)?;
    let ctx = context(&state, principal, &headers, "DELETE", CHANNEL_ROUTE)?;
    state.channels.delete(&ctx, id, expected).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send a test notification.
#[utoipa::path(
    post,
    path = "/api/v1/notification-channels/{id}/test",
    tag = "notification-channels",
    description = "Queues a test notification for the channel; a node that can deliver the channel sends it like \
any other notification. Follow it in `GET /api/v1/notifications?on=test`: a channel no node \
can deliver (see `deliverable_by`) leaves it pending. The write is \
durable on this node when the response is sent and replicates asynchronously. With an \
`Idempotency-Key`, a retry queues nothing new and answers 200 with `Idempotent-Replayed: true`.",
    params(
        ("id" = uuid::Uuid, Path, description = "Channel id"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    responses(
        (status = 201, description = "Queued", body = NotificationQueued),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = NotificationQueued,
            headers(("Idempotent-Replayed" = String, description = "`true`"))),
        (status = 400, description = "Malformed id or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn test_channel(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::NotificationsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", CHANNEL_TEST_ROUTE)?;
    let queued = state.channels.test(&ctx, id).await?;
    let mut resp = (
        if queued.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(NotificationQueued {
            notification_id: queued.id.to_string(),
        }),
    )
        .into_response();
    if !queued.created {
        replayed(&mut resp);
    }
    Ok(resp)
}
