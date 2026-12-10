use super::{context, page_limit};
use crate::dto::incidents::{
    IncidentDetailResponse, IncidentNote, IncidentOpen, IncidentPage, IncidentResponse,
    IncidentSummaryQuery, IncidentSummaryResponse, IncidentUpdateWrite, ListIncidentsQuery,
};
use crate::extract::{ApiJson, ApiPath, ApiQuery, OptionalJson};
use crate::{ApiError, AppState, Auth, Problem, cursor};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::{IncidentCreated, IncidentDetail};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::{IncidentId, MonitorId};

pub const INCIDENTS_ROUTE: &str = "/api/v1/incidents";
pub const INCIDENT_UPDATES_ROUTE: &str = "/api/v1/incidents/{id}/updates";
pub const INCIDENT_ACKNOWLEDGE_ROUTE: &str = "/api/v1/incidents/{id}/acknowledge";
pub const INCIDENT_RESOLVE_ROUTE: &str = "/api/v1/incidents/{id}/resolve";
pub const INCIDENT_REOPEN_ROUTE: &str = "/api/v1/incidents/{id}/reopen";

pub(super) fn detail_response(
    state: &AppState,
    detail: &IncidentDetail,
) -> Json<IncidentDetailResponse> {
    Json(IncidentDetailResponse::new(detail, state.clock.now()))
}

/// 201 for a new incident, 200 with `Idempotent-Replayed` for a keyed replay; `Location`
/// names where the incident can be read.
pub(super) fn created_response(state: &AppState, created: &IncidentCreated) -> Response {
    let status = if created.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let mut resp = (status, detail_response(state, &created.detail)).into_response();
    let id = created.detail.identity.incident_id;
    if let Ok(location) = HeaderValue::from_str(&format!("{INCIDENTS_ROUTE}/{id}")) {
        resp.headers_mut().insert(header::LOCATION, location);
    }
    if !created.created {
        resp.headers_mut()
            .insert("idempotent-replayed", HeaderValue::from_static("true"));
    }
    resp
}

/// Open a manual incident.
#[utoipa::path(
    post,
    path = "/api/v1/incidents",
    tag = "incidents",
    description = "Opens a manual incident that names the affected monitors. The write is durable on this \
node when the response is sent and replicates to other nodes asynchronously; until then they return 404 \
for it. Send an `Idempotency-Key` to make retries safe: a retry with the same key and body returns the \
original incident with status 200 and `Idempotent-Replayed: true`, on any node that has received it.",
    params(("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters")),
    request_body(content = IncidentOpen, content_type = "application/json"),
    responses(
        (status = 201, description = "Opened", body = IncidentDetailResponse,
            headers(("Location" = String, description = "URL of the incident"))),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = IncidentDetailResponse,
            headers(("Idempotent-Replayed" = String, description = "`true`"), ("Location" = String, description = "URL of the incident"))),
        (status = 400, description = "Malformed JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid incident (including a monitor that does not exist), or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn open_incident(
    auth: Auth,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<IncidentOpen>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::IncidentsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", INCIDENTS_ROUTE)?;
    let created = state.incidents.open_manual(&ctx, body.into()).await?;
    Ok(created_response(&state, &created))
}

/// List incidents.
#[utoipa::path(
    get,
    path = "/api/v1/incidents",
    tag = "incidents",
    description = "Lists incidents from this node's replica, by opening time then id: oldest first by \
default, or `order=newest`. A cursor works only with the `order` it came from. Recent writes on other \
nodes may not be visible yet. By default only open incidents (provisional or open, automatic incidents \
that duplicate another are left out); use `state` for resolved ones or all, `kind=maintenance` for \
maintenance windows, `phase` for windows in given phases now (all lifecycles unless `state` is given), and `include_merged` to see merged \
duplicates. A maintenance window counts as resolved once its phase is `completed` or `cancelled`, \
which `state`, `lifecycle` and `resolved_at` all follow. Follow `next_cursor` until it is absent; a \
page can be shorter than `limit` only on the last page.",
    params(ListIncidentsQuery),
    responses(
        (status = 200, description = "A page of incidents", body = IncidentPage),
        (status = 400, description = "Invalid limit, cursor or filter", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_incidents(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ListIncidentsQuery>,
) -> Result<Json<IncidentPage>, ApiError> {
    auth.require(Scope::IncidentsRead)?;
    let limit = page_limit(query.limit)?;
    let order = query.order();
    let after = query
        .cursor
        .as_deref()
        .map(|c| cursor::decode_incident(c, order))
        .transpose()?;
    let filter = query.filter()?;
    let (page, next) = state
        .incidents
        .list(filter, after, limit as usize)
        .ok_or_else(|| {
            // Only a cursor issued before cursors carried the opening time gets here, and
            // waiting does not make it placeable on this node.
            ApiError::InvalidRequest(
                "this cursor names an incident this node doesn't hold; restart the listing".into(),
            )
        })?;
    let now = state.clock.now();
    Ok(Json(IncidentPage {
        items: page
            .iter()
            .map(|i| IncidentResponse::new(&i.identity, &i.state, i.message.as_deref(), now))
            .collect(),
        next_cursor: next.as_ref().map(|id| cursor::encode_incident(id, order)),
    }))
}

/// Count incidents.
#[utoipa::path(
    get,
    path = "/api/v1/incidents/summary",
    tag = "incidents",
    description = "Counts for an incident header, from this node's replica as of now: `open.total` is \
the number of incidents `GET /incidents` returns by default (provisional or open; merged duplicates \
left out; a maintenance window counts until it has ended or was cancelled), and `open.by_impact` splits \
it by impact, counting incidents without one (automatic incidents no update gave an impact, and \
maintenance windows) as `none`; `open.by_kind` splits it into `auto`, `manual` and `maintenance`. \
`maintenance` counts windows that have not started or are in progress. \
With `monitor`, only incidents of or naming that monitor are counted.",
    params(IncidentSummaryQuery),
    responses(
        (status = 200, description = "The counts", body = IncidentSummaryResponse),
        (status = 400, description = "Malformed monitor id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn incident_summary(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<IncidentSummaryQuery>,
) -> Result<Json<IncidentSummaryResponse>, ApiError> {
    auth.require(Scope::IncidentsRead)?;
    let summary = state
        .incidents
        .summary(query.monitor.map(MonitorId::from_uuid));
    Ok(Json(summary.into()))
}

/// Get an incident.
#[utoipa::path(
    get,
    path = "/api/v1/incidents/{id}",
    tag = "incidents",
    description = "Returns the incident and its events (oldest first) as this node currently sees them. \
Another node may briefly show fewer events or 404 until replication catches up. A merged duplicate \
shows `merged_into`.",
    params(("id" = uuid::Uuid, Path, description = "Incident id")),
    responses(
        (status = 200, description = "The incident", body = IncidentDetailResponse),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_incident(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<IncidentId>,
) -> Result<Json<IncidentDetailResponse>, ApiError> {
    auth.require(Scope::IncidentsRead)?;
    let detail = state.incidents.get(id)?;
    Ok(detail_response(&state, &detail))
}

/// Post an update on an incident.
#[utoipa::path(
    post,
    path = "/api/v1/incidents/{id}/updates",
    tag = "incidents",
    description = "Appends a status update (and optionally a new impact or set of affected monitors) to a \
manual or automatic incident. The write is durable on this node when the response is sent and \
replicates asynchronously. An `Idempotency-Key` makes a retry return the incident without a second \
update. Updates are not carried over when an incident is merged into another.",
    params(
        ("id" = uuid::Uuid, Path, description = "Incident id"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    request_body(content = IncidentUpdateWrite, content_type = "application/json"),
    responses(
        (status = 200, description = "The incident with the update", body = IncidentDetailResponse),
        (status = 400, description = "Malformed id, JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The incident was merged into another (`incident-merged`)", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid update (including a monitor that does not exist), or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn post_update(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<IncidentId>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<IncidentUpdateWrite>,
) -> Result<Json<IncidentDetailResponse>, ApiError> {
    let principal = auth.require(Scope::IncidentsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", INCIDENT_UPDATES_ROUTE)?;
    let detail = state.incidents.post_update(&ctx, id, body.into()).await?;
    Ok(detail_response(&state, &detail))
}

/// Acknowledge an incident.
#[utoipa::path(
    post,
    path = "/api/v1/incidents/{id}/acknowledge",
    tag = "incidents",
    description = "Records that you are looking at an open (or provisional) manual or automatic incident. \
The write is durable on this node when the response is sent and replicates asynchronously. \
Acknowledging again is allowed and keeps the latest acknowledgement. Maintenance windows cannot be \
acknowledged.",
    params(
        ("id" = uuid::Uuid, Path, description = "Incident id"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    responses(
        (status = 200, description = "The incident, acknowledged", body = IncidentDetailResponse),
        (status = 400, description = "Malformed id or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Merged (`incident-merged`), already resolved (`incident-not-open`) or a maintenance window (`not-applicable-to-maintenance`)", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Idempotency-Key reused with another request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn acknowledge_incident(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<IncidentId>,
    headers: HeaderMap,
) -> Result<Json<IncidentDetailResponse>, ApiError> {
    let principal = auth.require(Scope::IncidentsWrite)?;
    let ctx = context(
        &state,
        principal,
        &headers,
        "POST",
        INCIDENT_ACKNOWLEDGE_ROUTE,
    )?;
    let detail = state.incidents.acknowledge(&ctx, id).await?;
    Ok(detail_response(&state, &detail))
}

/// Resolve an incident.
#[utoipa::path(
    post,
    path = "/api/v1/incidents/{id}/resolve",
    tag = "incidents",
    description = "Resolves an open (or provisional) manual or automatic incident, with an optional note. \
The body may be left out entirely. The write is durable on this node when the response is sent and \
replicates asynchronously. A resolved automatic incident can be reopened, and the monitor's owner \
reopens it by itself if the outage returns within the reopen window.",
    params(
        ("id" = uuid::Uuid, Path, description = "Incident id"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    request_body(content = Option<IncidentNote>, content_type = "application/json"),
    responses(
        (status = 200, description = "The incident, resolved", body = IncidentDetailResponse),
        (status = 400, description = "Malformed id, JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Merged (`incident-merged`), already resolved (`incident-not-open`) or a maintenance window (`not-applicable-to-maintenance`)", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid note, or Idempotency-Key reused with another request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn resolve_incident(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<IncidentId>,
    headers: HeaderMap,
    OptionalJson(note): OptionalJson<IncidentNote>,
) -> Result<Json<IncidentDetailResponse>, ApiError> {
    let principal = auth.require(Scope::IncidentsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", INCIDENT_RESOLVE_ROUTE)?;
    let detail = state.incidents.resolve(&ctx, id, note.message).await?;
    Ok(detail_response(&state, &detail))
}

/// Reopen a resolved incident.
#[utoipa::path(
    post,
    path = "/api/v1/incidents/{id}/reopen",
    tag = "incidents",
    description = "Reopens a resolved manual or automatic incident, with an optional note. The body may be \
left out entirely. The write is durable on this node when the response is sent and replicates \
asynchronously. Maintenance windows cannot be reopened (schedule a new one).",
    params(
        ("id" = uuid::Uuid, Path, description = "Incident id"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    request_body(content = Option<IncidentNote>, content_type = "application/json"),
    responses(
        (status = 200, description = "The incident, open again", body = IncidentDetailResponse),
        (status = 400, description = "Malformed id, JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Merged (`incident-merged`), not resolved (`incident-not-resolved`) or a maintenance window (`not-applicable-to-maintenance`)", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid note, or Idempotency-Key reused with another request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn reopen_incident(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<IncidentId>,
    headers: HeaderMap,
    OptionalJson(note): OptionalJson<IncidentNote>,
) -> Result<Json<IncidentDetailResponse>, ApiError> {
    let principal = auth.require(Scope::IncidentsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", INCIDENT_REOPEN_ROUTE)?;
    let detail = state.incidents.reopen(&ctx, id, note.message).await?;
    Ok(detail_response(&state, &detail))
}
