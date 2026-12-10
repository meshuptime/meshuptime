//! Monitor health, this node's history and heartbeats.

use super::page_limit;
use crate::dto::health::{
    HealthPageQuery, HeartbeatTokenResponse, MonitorHealthPage, MonitorHealthResponse,
    MonitorScheduleResponse, ObservationPage, ObservationQuery, ObservationResponse, PingResponse,
    UptimeQuery, UptimeResponse,
};
use crate::dto::rfc3339;
use crate::extract::{ApiPath, ApiQuery};
use crate::{ApiError, AppState, Auth, Problem, cursor};
use axum::Json;
use axum::extract::{Path, State};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::MonitorId;
use meshuptime_domain::time::TimestampMs;

/// A monitor's health.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/{id}/health",
    tag = "monitors",
    description = "Health as this node computes it from every probe node's latest verdict, the \
monitor's health policy and this node's view of its peers. Verdicts that are stale, about another \
revision, from nodes this node sees as down, or from probes that could not check do not count; \
`unknown` says why when nothing counts. Two nodes with different views can briefly disagree.",
    params(("id" = uuid::Uuid, Path, description = "Monitor id")),
    responses(
        (status = 200, description = "Health", body = MonitorHealthResponse),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such monitor on this node", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn monitor_health(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
) -> Result<Json<MonitorHealthResponse>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    Ok(Json(MonitorHealthResponse::from(
        &state.monitoring.health(id).await?,
    )))
}

/// Where a monitor's checks run.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/{id}/schedule",
    tag = "monitors",
    description = "Which nodes can run the monitor (best first), and who owns the current check \
window and the next three, as this node sees the mesh. `round_robin` hands consecutive windows to \
consecutive nodes in the rank; `single` always uses the first. Other modes list the assigned nodes \
and no owner. Until `settled` is true this node is still learning which peers are alive, and the \
rank may be short. `last_run` is the newest run, which decides health for one-runner modes. Two \
nodes with different views can briefly disagree.",
    params(("id" = uuid::Uuid, Path, description = "Monitor id")),
    responses(
        (status = 200, description = "The schedule", body = MonitorScheduleResponse),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such monitor on this node", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_monitor_schedule(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
) -> Result<Json<MonitorScheduleResponse>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    Ok(Json(MonitorScheduleResponse::from(
        &state.monitoring.schedule(id).await?,
    )))
}

/// Health of every monitor.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/health",
    tag = "monitors",
    description = "Health of every live monitor in id order, computed as for a single monitor. \
Follow `next_cursor` until it is absent.",
    params(HealthPageQuery),
    responses(
        (status = 200, description = "A page of health", body = MonitorHealthPage),
        (status = 400, description = "Invalid limit or cursor", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn health_page(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<HealthPageQuery>,
) -> Result<Json<MonitorHealthPage>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    let limit = page_limit(query.limit)?;
    let after = query
        .cursor
        .as_deref()
        .map(cursor::decode_monitor)
        .transpose()?;
    let (items, next) = state.monitoring.health_page(after, limit).await?;
    Ok(Json(MonitorHealthPage {
        items: items.iter().map(MonitorHealthResponse::from).collect(),
        next_cursor: next.as_deref().map(cursor::encode_monitor),
    }))
}

/// This node's observations of a monitor.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/{id}/observations",
    tag = "monitors",
    description = "The checks this node made, newest first. Raw history is kept per node (7 days by \
default) and never replicated: ask another node for its own. 409 `not-applicable` when this node \
does not run checks.",
    params(("id" = uuid::Uuid, Path, description = "Monitor id"), ObservationQuery),
    responses(
        (status = 200, description = "A page of observations", body = ObservationPage),
        (status = 400, description = "Invalid id or limit", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such monitor on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "This node keeps no history", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn monitor_observations(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
    ApiQuery(query): ApiQuery<ObservationQuery>,
) -> Result<Json<ObservationPage>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    let limit = page_limit(query.limit)?;
    let limit_usize = usize::try_from(limit).unwrap_or(50);
    let items = state
        .monitoring
        .observations(id, query.before, limit_usize)
        .await?;
    let next_before = (items.len() == limit_usize)
        .then(|| items.last().map(|o| o.window_start_ms))
        .flatten();
    Ok(Json(ObservationPage {
        node_id: state.node_id.as_uuid(),
        items: items.iter().map(ObservationResponse::from).collect(),
        next_before,
    }))
}

/// This node's uptime of a monitor.
#[utoipa::path(
    get,
    path = "/api/v1/monitors/{id}/uptime",
    tag = "monitors",
    description = "Uptime from this node's checks over the last `hours` (whole hours, from hourly \
rollups kept 400 days by default). Probe errors never count. 409 `not-applicable` when this node \
does not run checks.",
    params(("id" = uuid::Uuid, Path, description = "Monitor id"), UptimeQuery),
    responses(
        (status = 200, description = "Uptime", body = UptimeResponse),
        (status = 400, description = "Invalid id or hours", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:read`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such monitor on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "This node keeps no history", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn monitor_uptime(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
    ApiQuery(query): ApiQuery<UptimeQuery>,
) -> Result<Json<UptimeResponse>, ApiError> {
    auth.require(Scope::MonitorsRead)?;
    let hours = query.hours.unwrap_or(24);
    if !(1..=9_600).contains(&hours) {
        return Err(ApiError::InvalidRequest(
            "hours must be between 1 and 9600".into(),
        ));
    }
    let since = state.monitoring.now_ms() - i64::from(hours) * 3_600_000;
    let uptime = state.monitoring.uptime(id, since).await?;
    Ok(Json(UptimeResponse {
        node_id: state.node_id.as_uuid(),
        since: rfc3339(TimestampMs(since)),
        up: uptime.up,
        down: uptime.down,
        probe_errors: uptime.probe_errors,
        ratio: uptime.ratio(),
        latency_avg_ms: uptime.latency_avg_ms(),
        latency_max_ms: uptime.latency_max_ms,
    }))
}

/// Issue a heartbeat monitor's ping token.
#[utoipa::path(
    post,
    path = "/api/v1/monitors/{id}/heartbeat-token",
    tag = "monitors",
    description = "Issues a new ping token for a heartbeat monitor and returns it once. The previous \
token stops working once this one replicates. 409 `not-applicable` for other monitor types.",
    params(("id" = uuid::Uuid, Path, description = "Monitor id")),
    responses(
        (status = 201, description = "The token (shown once)", body = HeartbeatTokenResponse),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `monitors:write`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No such monitor on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Not a heartbeat monitor", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn heartbeat_token(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<MonitorId>,
) -> Result<(axum::http::StatusCode, Json<HeartbeatTokenResponse>), ApiError> {
    auth.require(Scope::MonitorsWrite)?;
    let token = state.monitoring.issue_heartbeat_token(id).await?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(HeartbeatTokenResponse {
            ping_path: format!("/api/v1/heartbeats/{token}"),
            token,
        }),
    ))
}

async fn ping(
    state: &AppState,
    ip: std::net::IpAddr,
    token: &str,
) -> Result<Json<PingResponse>, ApiError> {
    crate::limits::check(
        &state.limiters.ping,
        &crate::limits::rate_key(ip),
        "heartbeat",
    )?;
    let monitor = state.monitoring.ping(token).await?;
    Ok(Json(PingResponse {
        monitor_id: monitor.as_uuid(),
    }))
}

/// Ping a heartbeat monitor.
#[utoipa::path(
    post,
    path = "/api/v1/heartbeats/{token}",
    tag = "monitors",
    description = "Records that the job a heartbeat monitor watches is alive. No other credential: \
the token is the secret. Any node accepts it.",
    params(("token" = String, Path, description = "The monitor's ping token")),
    responses(
        (status = 200, description = "Recorded", body = PingResponse),
        (status = 404, description = "Unknown or superseded token", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many pings from this address", body = Problem, content_type = "application/problem+json"),
    )
)]
pub async fn ping_post(
    State(state): State<AppState>,
    crate::client_ip::ClientIp(ip): crate::client_ip::ClientIp,
    Path(token): Path<String>,
) -> Result<Json<PingResponse>, ApiError> {
    ping(&state, ip, &token).await
}

/// Ping a heartbeat monitor (for clients that can only `GET`).
#[utoipa::path(
    get,
    path = "/api/v1/heartbeats/{token}",
    tag = "monitors",
    description = "The same as `POST`.",
    params(("token" = String, Path, description = "The monitor's ping token")),
    responses(
        (status = 200, description = "Recorded", body = PingResponse),
        (status = 404, description = "Unknown or superseded token", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many pings from this address", body = Problem, content_type = "application/problem+json"),
    )
)]
pub async fn ping_get(
    State(state): State<AppState>,
    crate::client_ip::ClientIp(ip): crate::client_ip::ClientIp,
    Path(token): Path<String>,
) -> Result<Json<PingResponse>, ApiError> {
    ping(&state, ip, &token).await
}
