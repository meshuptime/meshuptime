use crate::dto::system::{
    HealthResponse, MeshSummary, MonitoringStatus, MonitoringSummary, OverallStatus,
    ProcessSummary, ReadinessDto, SystemResponse, TransportResponse,
};
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use meshuptime_application::{Clock, SystemClock};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::liveness::Liveness;

fn uptime_seconds(state: &AppState) -> u64 {
    let ms = SystemClock
        .now()
        .0
        .saturating_sub(state.system.started_at.0);
    u64::try_from(ms / 1000).unwrap_or(0)
}

/// Versions and identity of this node.
#[utoipa::path(
    get,
    path = "/api/v1/system",
    tag = "system",
    responses(
        (status = 200, description = "System information", body = SystemResponse),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `system:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_system(
    auth: Auth,
    State(state): State<AppState>,
) -> Result<Json<SystemResponse>, ApiError> {
    auth.require(Scope::SystemRead)?;
    let s = &state.system;
    Ok(Json(SystemResponse {
        node_id: state.node_id.as_uuid(),
        cluster_id: s.cluster_id,
        node_name: s.node_name.clone(),
        region: s.region.clone(),
        app_version: s.app_version.clone(),
        git_sha: s.git_sha.clone(),
        schema_version: s.schema_version,
        corrosion_version: s.corrosion_pin.clone(),
        mesh_mode: s.mesh_mode.clone(),
        started_at: s.started_at.to_rfc3339(),
        uptime_seconds: uptime_seconds(&state),
    }))
}

/// Detailed health of this node.
#[utoipa::path(
    get,
    path = "/api/v1/system/health",
    tag = "system",
    description = "Readiness inputs, mesh summary and replication signals for operators. Readiness \
never depends on reaching peers; see `/readyz` for the probe endpoint.",
    responses(
        (status = 200, description = "Health details", body = HealthResponse),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `system:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_health(
    auth: Auth,
    State(state): State<AppState>,
) -> Result<Json<HealthResponse>, ApiError> {
    auth.require(Scope::SystemRead)?;
    let readiness = state.readiness.readiness();
    let mesh = state.mesh.mesh_view();
    let count = |l: Liveness| mesh.peers.iter().filter(|p| p.liveness == l).count();
    Ok(Json(HealthResponse {
        status: if readiness.ready {
            OverallStatus::Ok
        } else {
            OverallStatus::Degraded
        },
        process: ProcessSummary {
            uptime_seconds: uptime_seconds(&state),
        },
        readiness: ReadinessDto::from(readiness),
        mesh: MeshSummary {
            peers: mesh.peers.len(),
            alive: count(Liveness::Alive),
            suspect: count(Liveness::Suspect),
            down: count(Liveness::Down),
            unknown: count(Liveness::Unknown),
            left: count(Liveness::Left),
            local_isolated: mesh.local_isolated,
        },
        replication: mesh.transport.as_ref().map(TransportResponse::from),
        monitoring: MonitoringSummary {
            status: if state.monitoring.runs_checks() {
                MonitoringStatus::Running
            } else {
                MonitoringStatus::NotRunning
            },
        },
    }))
}
