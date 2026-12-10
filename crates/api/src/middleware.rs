//! Cross-cutting HTTP behaviour (ADR-0010/0011).

use crate::problem::{ApiError, Problem};
use axum::Router;
use axum::error_handling::HandleErrorLayer;
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderName, HeaderValue, Method, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use meshuptime_observability::names;
use std::time::{Duration, Instant};
use tower::limit::GlobalConcurrencyLimitLayer;
use tower::{BoxError, ServiceBuilder};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::sensitive_headers::{
    SetSensitiveRequestHeadersLayer, SetSensitiveResponseHeadersLayer,
};
use tower_http::trace::TraceLayer;

#[derive(Clone, Debug)]
pub struct HttpSettings {
    pub body_limit_bytes: usize,
    /// Body limit on monitor writes (canonical specs are at most 4 KiB).
    pub monitor_body_limit_bytes: usize,
    pub request_timeout: Duration,
    pub max_concurrency: usize,
    /// Origins allowed credentialed CORS (`http.cors.allowed_origins`); empty: deny.
    pub cors_allowed_origins: Vec<String>,
}

const X_REQUEST_ID: &str = "x-request-id";
const MAX_REQUEST_ID_LEN: usize = 128;

/// CORS: none unless origins are configured; then credentialed CORS for exactly those.
fn cors(s: &HttpSettings) -> CorsLayer {
    let origins: Vec<HeaderValue> = s
        .cors_allowed_origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o.trim_end_matches('/')).ok())
        .collect();
    if origins.is_empty() {
        return CorsLayer::new();
    }
    let h = HeaderName::from_static;
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_credentials(true)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::IF_MATCH,
            h("idempotency-key"),
            h("x-csrf-token"),
            h("last-event-id"),
        ])
        .expose_headers([
            header::ETAG,
            header::LOCATION,
            header::RETRY_AFTER,
            h(X_REQUEST_ID),
            h("x-meshuptime-node"),
            h("idempotent-replayed"),
        ])
        .max_age(Duration::from_secs(600))
}

/// Request ids, tracing (with credentials marked sensitive), CORS (deny by default), problem
/// rendering, HTTP metrics and the body limit. Applied to the whole router, health routes
/// included.
pub fn apply_middleware(router: Router, s: &HttpSettings) -> Router {
    let request_id = HeaderName::from_static(X_REQUEST_ID);
    router
        .layer(RequestBodyLimitLayer::new(s.body_limit_bytes))
        .layer(middleware::from_fn(http_metrics))
        .layer(middleware::from_fn(problem_responses))
        .layer(cors(s))
        .layer(PropagateRequestIdLayer::new(request_id.clone()))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|req: &Request| {
                    let route = req
                        .extensions()
                        .get::<MatchedPath>()
                        .map_or("unmatched", MatchedPath::as_str);
                    let method = match *req.method() {
                        Method::GET
                        | Method::HEAD
                        | Method::POST
                        | Method::PUT
                        | Method::PATCH
                        | Method::DELETE
                        | Method::OPTIONS => req.method().as_str(),
                        _ => "_OTHER",
                    };
                    tracing::debug_span!(target: meshuptime_observability::REQUEST_TRACE_TARGET,
                    "http.request", otel.kind = "server", http.request.method = method,
                    http.route = route, http.response.status_code = tracing::field::Empty)
                })
                .on_response(
                    |response: &Response, _latency: Duration, span: &tracing::Span| {
                        span.record(
                            "http.response.status_code",
                            i64::from(response.status().as_u16()),
                        );
                    },
                ),
        )
        .layer(SetSensitiveResponseHeadersLayer::new([header::SET_COOKIE]))
        .layer(SetSensitiveRequestHeadersLayer::new([
            header::AUTHORIZATION,
            header::COOKIE,
            HeaderName::from_static("x-csrf-token"),
        ]))
        .layer(SetRequestIdLayer::new(request_id, MakeRequestUuid))
        .layer(middleware::from_fn(sanitize_request_id))
}

/// Timeout, load shedding and a concurrency limit shared by every route of `router`.
/// Apply to product routes, not to health checks (an overloaded node must still answer
/// its liveness probe).
pub fn with_limits<S>(router: Router<S>, s: &HttpSettings) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router.route_layer(
        ServiceBuilder::new()
            .layer(HandleErrorLayer::new(|err: BoxError| async move {
                limit_error(&err).into_response()
            }))
            .load_shed()
            .layer(GlobalConcurrencyLimitLayer::new(s.max_concurrency))
            .timeout(s.request_timeout),
    )
}

fn limit_error(err: &BoxError) -> ApiError {
    if err.is::<tower::timeout::error::Elapsed>() {
        ApiError::Timeout
    } else if err.is::<tower::load_shed::error::Overloaded>() {
        ApiError::Overloaded
    } else {
        tracing::error!(error = %err, "unexpected middleware error");
        ApiError::Internal
    }
}

/// Drop client-supplied request ids that are too long or not visible ASCII, so a fresh
/// one is generated (keeps logs clean).
async fn sanitize_request_id(mut req: Request, next: Next) -> Response {
    let invalid = req.headers().get(X_REQUEST_ID).is_some_and(|v| {
        let b = v.as_bytes();
        b.is_empty() || b.len() > MAX_REQUEST_ID_LEN || !b.iter().all(|c| c.is_ascii_graphic())
    });
    if invalid {
        req.headers_mut().remove(X_REQUEST_ID);
    }
    next.run(req).await
}

/// Every error response leaves as `application/problem+json` carrying the request id,
/// including responses produced by the router or limits rather than our handlers.
async fn problem_responses(req: Request, next: Next) -> Response {
    let request_id = req
        .headers()
        .get(X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let resp = next.run(req).await;
    let status = resp.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return resp;
    }
    let has_problem = resp.extensions().get::<Problem>().is_some();
    let deliberate_json = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|ct| ct.as_bytes().starts_with(b"application/json"));
    if !has_problem && deliberate_json {
        // A handler chose this status and JSON body on purpose (e.g. `/readyz` 503).
        return resp;
    }
    let (mut parts, _body) = resp.into_parts();
    let mut problem = parts
        .extensions
        .remove::<Problem>()
        .unwrap_or_else(|| Problem::for_status(status));
    if problem.request_id.is_none() {
        problem.request_id = request_id;
    }
    let mut out = problem.into_response();
    for (name, value) in &parts.headers {
        if name != header::CONTENT_TYPE && name != header::CONTENT_LENGTH {
            out.headers_mut().insert(name.clone(), value.clone());
        }
    }
    out
}

/// Request counts and latency, labelled by route *template* (never the raw path).
async fn http_metrics(req: Request, next: Next) -> Response {
    let method = req.method().as_str().to_string();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "unmatched".to_string(), |p| p.as_str().to_string());
    let started = Instant::now();
    let resp = next.run(req).await;
    let status_class = format!("{}xx", resp.status().as_u16() / 100);
    metrics::counter!(names::HTTP_REQUESTS_TOTAL, "method" => method.clone(), "route" => route.clone(), "status_class" => status_class)
        .increment(1);
    metrics::histogram!(names::HTTP_REQUEST_DURATION_SECONDS, "method" => method, "route" => route)
        .record(started.elapsed().as_secs_f64());
    resp
}
