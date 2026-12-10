use super::{context, page_limit};
use crate::dto::monitor::{
    HistoryQuery, ListMonitorsQuery, MonitorPage, MonitorResponse, MonitorSummaryResponse,
    MonitorWrite, RevisionPage, RevisionResponse,
};
use crate::extract::{ApiJson, ApiPath, ApiQuery, if_match};
use crate::{ApiError, AppState, Auth, Problem, cursor};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::{MonitorFilter, MonitorView};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::MonitorId;
use meshuptime_domain::monitor::MonitorType;

pub const MONITORS_ROUTE: &str = "/api/v1/monitors";
pub const MONITOR_ROUTE: &str = "/api/v1/monitors/{id}";

fn etag(view: &MonitorView) -> Option<HeaderValue> {
    HeaderValue::from_str(&format!("\"{}\"", view.head.revision_id)).ok()
}

fn monitor_response(status: StatusCode, view: &MonitorView) -> Response {
    let mut resp = (status, Json(MonitorResponse::from(view))).into_response();
    if let Some(tag) = etag(view) {
        resp.headers_mut().insert(header::ETAG, tag);
    }
    resp
}

/// Create a monitor.
#[utoipa::path(
    post,
    path = "/api/v1/monitors",
    tag = "monitors",
    description = "Creates a monitor on the receiving node. The write is durable on this node when the \
response is sent and replicates to other nodes asynchronously; until then they return 404 for it. \
Send an `Idempotency-Key` to make retries safe: a retry with the same key and body returns the original \
monitor with status 200 and `Idempotent-Replayed: true`, on any node that has received it.",
    params(("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters")),
    request_body(content = MonitorWrite, content_type = "application/json"),
    responses(
        (status = 201, description = "Created", body = MonitorResponse,
            headers(("Location" = String, description = "URL of the monitor"), ("ETag" = String, description = "Quoted current revision id"))),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = MonitorResponse,
            headers(("Idempotent-Replayed" = String, description = "`true`"), ("Location" = String, description = "URL of the monitor"))),
        (status = 400, description = "Malformed JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid configuration, or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_monitor(
    auth: Auth,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<MonitorWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::MonitorsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", MONITORS_ROUTE)?;
    let (view, created) = state.monitors.create(ctx, body.into()).await?;
    let mut resp = monitor_response(
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        &view,
    );
    if let Ok(location) =
        HeaderValue::from_str(&format!("{MONITORS_ROUTE}/{}", view.identity.monitor_id))
    {
        resp.headers_mut().insert(header::LOCATION, location);
    }
    if !created {
        resp.headers_mut()
            .insert("idempotent-replayed", HeaderValue::from_static("true"));
    }
    Ok(resp)
}

/// Count monitors.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/summary",
    tag = "monitors",
    description = "Counts over the live monitors (deleted ones excluded) from this node's replica, in one \
pass: how many there are, how many are enabled or disabled, how many have conflicting revisions, how \
many of each type, and how many are in each health state (the same computation as the health \
endpoints, as of now). A monitor whose head a newer build wrote has no readable spec: it counts in \
`total` and `by_health` (and in `conflicted` if it has conflicting revisions), not in `enabled`, \
`disabled` or `by_type`.",
    responses(
        (status = 200, description = "The counts", body = MonitorSummaryResponse),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn monitors_summary(
    auth: Auth,
    State(state): State<AppState>,
) -> Result<Json<MonitorSummaryResponse>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    let summary = state.monitoring.summary().await?;
    Ok(Json(MonitorSummaryResponse::from(&summary)))
}

/// List monitors.
#[utoipa::path(
    get,
    path = "/api/v1/monitors",
    tag = "monitors",
    description = "Lists live monitors in id order from this node's replica. Recent writes on other \
nodes may not be visible yet. Follow `next_cursor` until it is absent; a page can be shorter than \
`limit` when filters match few monitors.",
    params(ListMonitorsQuery),
    responses(
        (status = 200, description = "A page of monitors", body = MonitorPage),
        (status = 400, description = "Invalid limit, cursor or filter", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_monitors(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ListMonitorsQuery>,
) -> Result<Json<MonitorPage>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    let limit = page_limit(query.limit)?;
    let after = query
        .cursor
        .as_deref()
        .map(cursor::decode_monitor)
        .transpose()?;
    let monitor_type = query
        .monitor_type
        .as_deref()
        .map(str::parse::<MonitorType>)
        .transpose()
        .map_err(|_| {
            ApiError::InvalidRequest("type must be one of http, tcp, dns, tls, heartbeat".into())
        })?;
    let filter = MonitorFilter {
        monitor_type,
        enabled: query.enabled,
    };
    let (views, next) = state.monitors.list(after, limit, filter).await?;
    Ok(Json(MonitorPage {
        items: views.iter().map(MonitorResponse::from).collect(),
        next_cursor: next.as_deref().map(cursor::encode_monitor),
    }))
}

/// Get a monitor.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/{id}",
    tag = "monitors",
    description = "Returns the monitor as this node currently sees it. Another node may briefly \
show an older revision or 404 until replication catches up. `conflicts` lists concurrent edits that \
lost to the current revision.",
    params(("id" = uuid::Uuid, Path, description = "Monitor id")),
    responses(
        (status = 200, description = "The monitor", body = MonitorResponse,
            headers(("ETag" = String, description = "Quoted current revision id, for If-Match"))),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "Deleted", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_monitor(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
) -> Result<Response, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    let view = state.monitors.get(id).await?;
    Ok(monitor_response(StatusCode::OK, &view))
}

/// Replace a monitor's configuration.
#[utoipa::path(
    put,
    path = "/api/v1/monitors/{id}",
    tag = "monitors",
    description = "Replaces the configuration with a new revision. `If-Match` is checked against this \
node's current revision only: two nodes can accept concurrent edits, and every node then converges on \
the same winner (the newer revision) and reports the other in `conflicts`. Sending the current \
configuration again changes nothing.",
    params(
        ("id" = uuid::Uuid, Path, description = "Monitor id"),
        ("If-Match" = Option<String>, Header, description = "Quoted revision id from ETag, or `*`"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    request_body(content = MonitorWrite, content_type = "application/json"),
    responses(
        (status = 200, description = "Updated", body = MonitorResponse,
            headers(("ETag" = String, description = "Quoted current revision id"))),
        (status = 400, description = "Malformed id, JSON, If-Match or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Current revision was written by a newer version; read-only here", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "Deleted", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current revision", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid configuration, or Idempotency-Key reused", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn update_monitor(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<MonitorWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::MonitorsWrite)?;
    let expected = if_match(&headers)?;
    let ctx = context(&state, principal, &headers, "PUT", MONITOR_ROUTE)?;
    let view = state
        .monitors
        .update(ctx, id, body.into(), expected)
        .await?;
    Ok(monitor_response(StatusCode::OK, &view))
}

/// Delete a monitor.
#[utoipa::path(
    delete,
    path = "/api/v1/monitors/{id}",
    tag = "monitors",
    description = "Deletes the monitor (a tombstone revision that replicates like an edit). Deleting \
a deleted monitor succeeds. A concurrent edit on another node never resurrects it unless that edit is \
newer than the delete.",
    params(
        ("id" = uuid::Uuid, Path, description = "Monitor id"),
        ("If-Match" = Option<String>, Header, description = "Quoted revision id from ETag, or `*`"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "Malformed id, If-Match or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Current revision was written by a newer version", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current revision", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Idempotency-Key reused", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn delete_monitor(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let principal = auth.require(Scope::MonitorsWrite)?;
    let expected = if_match(&headers)?;
    let ctx = context(&state, principal, &headers, "DELETE", MONITOR_ROUTE)?;
    state.monitors.delete(ctx, id, expected).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A monitor's revision history.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/{id}/revisions",
    tag = "monitors",
    description = "Revisions newest first, as replicated to this node. Old revisions are compacted \
(the newest 25 and anything younger than 30 days are kept).",
    params(("id" = uuid::Uuid, Path, description = "Monitor id"), HistoryQuery),
    responses(
        (status = 200, description = "A page of revisions", body = RevisionPage),
        (status = 400, description = "Malformed id, limit or cursor", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn monitor_history(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
    ApiQuery(query): ApiQuery<HistoryQuery>,
) -> Result<Json<RevisionPage>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    let limit = page_limit(query.limit)?;
    let before = query
        .cursor
        .as_deref()
        .map(cursor::decode_revision)
        .transpose()?;
    let (revisions, next) = state.monitors.history(id, before, limit).await?;
    Ok(Json(RevisionPage {
        items: revisions.iter().map(RevisionResponse::from).collect(),
        next_cursor: next.as_ref().map(cursor::encode_revision),
    }))
}
