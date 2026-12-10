//! Process liveness and readiness (spec §25, ADR-0014). Public: booleans only.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
pub use meshuptime_application::ReadinessProvider;
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct LiveResponse {
    /// Always `ok` while the process can serve requests.
    pub status: &'static str,
}

#[derive(Serialize, ToSchema)]
pub struct ReadyResponse {
    pub ready: bool,
    pub local_read_ok: bool,
    pub local_write_ok: bool,
    pub schema_ok: bool,
    /// False only while a fresh node waits for its initial sync.
    pub warmup_complete: bool,
}

/// Liveness: the process is up and serving. Never load-shed.
#[utoipa::path(get, path = "/livez", tag = "health", responses((status = 200, description = "Process is alive", body = LiveResponse)))]
pub async fn livez() -> Json<LiveResponse> {
    Json(LiveResponse { status: "ok" })
}

/// Readiness for load balancers. Depends only on this node's local storage, schema and
/// warm-up; a network partition never makes an otherwise healthy node unready.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "health",
    responses(
        (status = 200, description = "Ready to serve traffic", body = ReadyResponse),
        (status = 503, description = "Not ready", body = ReadyResponse)
    )
)]
pub async fn readyz(
    State(readiness): State<Arc<dyn ReadinessProvider>>,
) -> (StatusCode, Json<ReadyResponse>) {
    let r = readiness.readiness();
    let status = if r.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(ReadyResponse {
            ready: r.ready,
            local_read_ok: r.local_read_ok,
            local_write_ok: r.local_write_ok,
            schema_ok: r.schema_ok,
            warmup_complete: r.warmup.allows_ready(),
        }),
    )
}
