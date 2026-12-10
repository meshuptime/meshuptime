use super::context;
use super::incidents::{created_response, detail_response};
use crate::dto::incidents::IncidentDetailResponse;
use crate::dto::maintenance::MaintenanceWrite;
use crate::extract::{ApiJson, ApiPath};
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::IncidentId;

pub const MAINTENANCE_ROUTE: &str = "/api/v1/maintenance";
pub const MAINTENANCE_ITEM_ROUTE: &str = "/api/v1/maintenance/{id}";
pub const MAINTENANCE_CANCEL_ROUTE: &str = "/api/v1/maintenance/{id}/cancel";

/// Schedule a maintenance window.
#[utoipa::path(
    post,
    path = "/api/v1/maintenance",
    tag = "maintenance",
    description = "Schedules a maintenance window for monitors: while it is in progress their health reads \
as maintenance and they open no automatic incidents. A window is an \
incident of kind `maintenance`: read it, and list windows, through `/api/v1/incidents` \
(`kind=maintenance`). The write is durable on this node when the response is sent and replicates to \
other nodes asynchronously; until then they return 404 for it. Send an `Idempotency-Key` to make \
retries safe: a retry with the same key and body returns the original window with status 200 and \
`Idempotent-Replayed: true`, on any node that has received it.",
    params(("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters")),
    request_body(content = MaintenanceWrite, content_type = "application/json"),
    responses(
        (status = 201, description = "Scheduled", body = IncidentDetailResponse,
            headers(("Location" = String, description = "URL of the window as an incident"))),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = IncidentDetailResponse,
            headers(("Idempotent-Replayed" = String, description = "`true`"), ("Location" = String, description = "URL of the window as an incident"))),
        (status = 400, description = "Malformed JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid window (times, length, a monitor that does not exist), or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn schedule_maintenance(
    auth: Auth,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<MaintenanceWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::IncidentsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", MAINTENANCE_ROUTE)?;
    let created = state
        .incidents
        .schedule_maintenance(&ctx, body.into())
        .await?;
    Ok(created_response(&state, &created))
}

/// Reschedule a maintenance window.
#[utoipa::path(
    put,
    path = "/api/v1/maintenance/{id}",
    tag = "maintenance",
    description = "Replaces the window's title, monitors, times and message. Only a window that is scheduled or \
in progress can change; one that has ended or was cancelled cannot (`maintenance-ended`). The write is \
durable on this node when the response is sent and replicates asynchronously. An `Idempotency-Key` \
makes a retry return the window without a second change.",
    params(
        ("id" = uuid::Uuid, Path, description = "Maintenance window id (an incident id)"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    request_body(content = MaintenanceWrite, content_type = "application/json"),
    responses(
        (status = 200, description = "The rescheduled window", body = IncidentDetailResponse),
        (status = 400, description = "Malformed id, JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Not a maintenance window (`not-maintenance`), or it has ended or was cancelled (`maintenance-ended`)", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid window (times, length, a monitor that does not exist), or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn reschedule_maintenance(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<IncidentId>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<MaintenanceWrite>,
) -> Result<Json<IncidentDetailResponse>, ApiError> {
    let principal = auth.require(Scope::IncidentsWrite)?;
    let ctx = context(&state, principal, &headers, "PUT", MAINTENANCE_ITEM_ROUTE)?;
    let detail = state.incidents.reschedule(&ctx, id, body.into()).await?;
    Ok(detail_response(&state, &detail))
}

/// Cancel a maintenance window.
#[utoipa::path(
    post,
    path = "/api/v1/maintenance/{id}/cancel",
    tag = "maintenance",
    description = "Cancels a window that is scheduled or in progress: its monitors go back to reporting their \
real health at once. A window that has ended or was cancelled cannot be cancelled (`maintenance-ended`). \
The write is durable on this node when the response is sent and replicates asynchronously.",
    params(
        ("id" = uuid::Uuid, Path, description = "Maintenance window id (an incident id)"),
        ("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters"),
    ),
    responses(
        (status = 200, description = "The cancelled window", body = IncidentDetailResponse),
        (status = 400, description = "Malformed id or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `incidents:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Not a maintenance window (`not-maintenance`), or it has ended or was cancelled (`maintenance-ended`)", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Idempotency-Key reused with another request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn cancel_maintenance(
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
        MAINTENANCE_CANCEL_ROUTE,
    )?;
    let detail = state.incidents.cancel(&ctx, id).await?;
    Ok(detail_response(&state, &detail))
}
