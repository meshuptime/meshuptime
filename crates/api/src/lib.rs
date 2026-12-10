//! HTTP API: routing, Problem Details, auth, middleware, OpenAPI + Scalar (ADR-0010).

mod auth;
mod client_ip;
mod cookies;
mod cursor;
mod docs;
pub mod dto;
mod extract;
mod handlers;
mod health;
mod limits;
mod middleware;
mod openapi;
mod problem;
mod router;
mod state;
mod streams;

pub use auth::{Auth, CSRF_HEADER, SESSION_COOKIE_DEV, SESSION_COOKIE_SECURE};
pub use client_ip::{ClientIp, resolve_client_ip};
pub use docs::{DOCS_CSP, SCALAR_SRI, SCALAR_VERSION};
pub use health::{LiveResponse, ReadinessProvider, ReadyResponse};
pub use limits::{AuthLimiters, rate_key};
pub use middleware::{HttpSettings, apply_middleware, with_limits};
pub use problem::{ApiError, FieldError, PROBLEM_CONTENT_TYPE, Problem, ProblemConflict};
pub use router::{MONITOR_BODY_LIMIT, NODE_HEADER, openapi_doc, openapi_json, router};
pub use state::{AppState, AuthHttpSettings, SystemInfo};
pub use streams::{EventStreams, StreamSettings};

use axum::Router;
use axum::extract::FromRef;
use axum::routing::get;
use meshuptime_observability::Metrics;
use std::sync::Arc;

/// State needed by the always-on routes (health, OpenAPI, docs).
#[derive(Clone)]
pub struct BaseState {
    pub readiness: Arc<dyn ReadinessProvider>,
    pub docs_enabled: bool,
}

impl FromRef<BaseState> for Arc<dyn ReadinessProvider> {
    fn from_ref(s: &BaseState) -> Self {
        s.readiness.clone()
    }
}

/// `/livez`, `/readyz`, `/openapi.json` and (unless disabled) `/docs`; unknown routes → 404 problem.
pub fn base_router(state: BaseState) -> Router {
    let (router, doc) = openapi::routes::<BaseState>().split_for_parts();
    let doc = openapi::finish(doc);
    let json = Arc::new(serde_json::to_string(&doc).unwrap_or_default());
    let mut router = router.route(
        "/openapi.json",
        get(move || {
            let json = json.clone();
            async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    json.as_str().to_owned(),
                )
            }
        }),
    );
    if state.docs_enabled {
        router = router.merge(docs::docs_router(doc));
    }
    router
        .fallback(|| async { ApiError::NotFound })
        .with_state(state)
}

/// `GET /metrics` for the separate metrics listener (never exposed on the API port).
pub fn metrics_router(metrics: Metrics) -> Router {
    Router::new().route(
        "/metrics",
        get(move || {
            let metrics = metrics.clone();
            async move {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "text/plain; version=0.0.4",
                    )],
                    metrics.render(),
                )
            }
        }),
    )
}
