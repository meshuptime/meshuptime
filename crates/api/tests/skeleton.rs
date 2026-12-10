#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Behaviour of the API skeleton: health endpoints, errors, auth, limits, docs.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, post};
use http_body_util::BodyExt;
use meshuptime_api::{
    ApiError, BaseState, HttpSettings, ReadinessProvider, apply_middleware, base_router,
    with_limits,
};
use meshuptime_domain::mesh::{ReadinessSnapshot, WarmupState};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

struct FakeReadiness(ReadinessSnapshot);
impl ReadinessProvider for FakeReadiness {
    fn readiness(&self) -> ReadinessSnapshot {
        self.0
    }
}

fn snapshot(ready: bool) -> ReadinessSnapshot {
    ReadinessSnapshot {
        ready,
        local_read_ok: ready,
        local_write_ok: true,
        schema_ok: true,
        warmup: WarmupState::NotRequired,
        shutting_down: false,
    }
}

fn settings() -> HttpSettings {
    HttpSettings {
        body_limit_bytes: 65_536,
        monitor_body_limit_bytes: 16_384,
        request_timeout: Duration::from_millis(300),
        max_concurrency: 64,
        cors_allowed_origins: vec![],
    }
}

async fn echo(body: Bytes) -> String {
    format!("{} bytes", body.len())
}

async fn slow() -> &'static str {
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    "done"
}

fn app_with(ready: bool, docs_enabled: bool, settings: HttpSettings) -> Router {
    let state = BaseState {
        readiness: Arc::new(FakeReadiness(snapshot(ready))),
        docs_enabled,
    };
    let test_routes = Router::new()
        .route("/test/echo", post(echo))
        .route("/test/slow", get(slow))
        .route("/test/items/{id}", get(|| async { "item" }));
    let test_routes = with_limits(test_routes, &settings).with_state(state.clone());
    apply_middleware(base_router(state).merge(test_routes), &settings)
}

fn app(ready: bool) -> Router {
    app_with(ready, true, settings())
}

async fn send(app: Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Bytes) {
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, body)
}

fn get_req(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn json(b: &Bytes) -> serde_json::Value {
    serde_json::from_slice(b)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(b)))
}

fn assert_problem(
    status: StatusCode,
    headers: &axum::http::HeaderMap,
    body: &Bytes,
    want_status: u16,
    want_code: &str,
) -> serde_json::Value {
    assert_eq!(
        status.as_u16(),
        want_status,
        "{}",
        String::from_utf8_lossy(body)
    );
    assert_eq!(headers[header::CONTENT_TYPE], "application/problem+json");
    let v = json(body);
    assert_eq!(v["status"], want_status);
    assert_eq!(v["code"], want_code);
    assert_eq!(v["type"], format!("urn:meshuptime:problem:{want_code}"));
    assert!(
        v["request_id"].as_str().is_some_and(|s| !s.is_empty()),
        "problem carries request_id: {v}"
    );
    v
}

#[tokio::test]
async fn livez_is_200() {
    let (status, _, _) = send(app(false), get_req("/livez")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn readyz_reports_booleans_only() {
    let (status, _, body) = send(app(false), get_req("/readyz")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let v = json(&body);
    let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "local_read_ok",
            "local_write_ok",
            "ready",
            "schema_ok",
            "warmup_complete"
        ]
    );
    assert!(
        v.as_object()
            .unwrap()
            .values()
            .all(serde_json::Value::is_boolean)
    );
    let (status, _, _) = send(app(true), get_req("/readyz")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn unknown_route_is_problem_404() {
    let (status, headers, body) = send(app(true), get_req("/nope")).await;
    assert_problem(status, &headers, &body, 404, "not-found");
}

#[tokio::test]
async fn wrong_method_is_problem_405() {
    let (status, headers, body) = send(
        app(true),
        Request::builder()
            .method("DELETE")
            .uri("/livez")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_problem(status, &headers, &body, 405, "method-not-allowed");
}

#[tokio::test]
async fn request_id_is_echoed_and_generated() {
    let (_, headers, _) = send(
        app(true),
        Request::builder()
            .uri("/livez")
            .header("x-request-id", "abc-123")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(headers["x-request-id"], "abc-123");
    let (_, headers, _) = send(app(true), get_req("/livez")).await;
    assert_eq!(
        headers["x-request-id"].to_str().unwrap().len(),
        36,
        "generated UUID"
    );
    let long = "x".repeat(200);
    let (_, headers, _) = send(
        app(true),
        Request::builder()
            .uri("/livez")
            .header("x-request-id", long.as_str())
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_ne!(
        headers["x-request-id"],
        long.as_str(),
        "oversized client ids are replaced"
    );
}

#[tokio::test]
async fn oversized_body_is_413_problem() {
    let req = Request::builder()
        .method("POST")
        .uri("/test/echo")
        .body(Body::from(vec![b'x'; 70 * 1024]))
        .unwrap();
    let (status, headers, body) = send(app(true), req).await;
    assert_problem(status, &headers, &body, 413, "payload-too-large");
    let req = Request::builder()
        .method("POST")
        .uri("/test/echo")
        .body(Body::from(vec![b'x'; 1024]))
        .unwrap();
    assert_eq!(send(app(true), req).await.0, StatusCode::OK);
}

#[tokio::test]
async fn slow_requests_time_out_as_problem_503() {
    let (status, headers, body) = send(app(true), get_req("/test/slow")).await;
    assert_problem(status, &headers, &body, 503, "timeout");
}

#[tokio::test]
async fn saturation_is_load_shed_as_problem_503() {
    let tight = HttpSettings {
        max_concurrency: 1,
        request_timeout: Duration::from_secs(5),
        ..settings()
    };
    let app = app_with(true, true, tight);
    let (a, b, live) = tokio::join!(
        send(app.clone(), get_req("/test/slow")),
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            send(app.clone(), get_req("/test/items/1")).await
        },
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            send(app.clone(), get_req("/livez")).await
        }
    );
    assert_eq!(a.0, StatusCode::OK);
    assert_problem(b.0, &b.1, &b.2, 503, "overloaded");
    assert!(b.1.contains_key(header::RETRY_AFTER));
    assert_eq!(live.0, StatusCode::OK, "health checks are never load-shed");
}

#[tokio::test]
async fn docs_has_csp_and_sri() {
    let (status, headers, body) = send(app(true), get_req("/docs")).await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(
        csp.contains("default-src 'none'")
            && csp.contains("script-src")
            && csp.contains("frame-ancestors 'none'"),
        "{csp}"
    );
    let html = String::from_utf8_lossy(&body);
    assert!(
        html.contains("integrity=\"sha384-") && html.contains("@scalar/api-reference@1.87.0"),
        "{html}"
    );
    assert!(html.contains("\"openapi\":\"3.1.0\""), "spec is embedded");
    // The page runs no inline code: Scalar is mounted by a same-origin script that keeps its
    // developer toolbar, hosting invitation and AI agent off (Scalar shows them on loopback
    // hosts, where operators often open this page) and its telemetry off.
    assert!(
        csp.contains("script-src 'self' https://cdn.jsdelivr.net"),
        "{csp}"
    );
    assert!(
        html.contains("<script src=\"/docs/init.js\"></script>"),
        "{html}"
    );
    assert!(
        !html.contains("id=\"api-reference\""),
        "no legacy auto-mount target"
    );
    assert!(
        html.contains("rel=\"icon\" href=\"data:image/svg+xml,"),
        "no favicon request to 404"
    );
    let (status, headers, body) = send(app(true), get_req("/docs/init.js")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert!(headers.contains_key(header::CONTENT_SECURITY_POLICY));
    let js = String::from_utf8_lossy(&body);
    for setting in [
        "showDeveloperTools: 'never'",
        "agent: { disabled: true }",
        "telemetry: false",
        "hideClientButton: true",
        "getElementById('openapi-document')",
    ] {
        assert!(
            js.contains(setting),
            "{setting} missing from init.js:\n{js}"
        );
    }
}

#[tokio::test]
async fn docs_can_be_disabled() {
    let (status, _, _) = send(app_with(true, false, settings()), get_req("/docs")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn openapi_json_has_bearer_scheme_and_health_paths() {
    let (status, _, body) = send(app(true), get_req("/openapi.json")).await;
    assert_eq!(status, StatusCode::OK);
    let v = json(&body);
    assert_eq!(v["openapi"], "3.1.0");
    assert_eq!(
        v["components"]["securitySchemes"]["bearer"]["scheme"],
        "bearer"
    );
    assert_eq!(
        v["components"]["securitySchemes"]["session"]["in"],
        "cookie"
    );
    assert_eq!(
        v["components"]["securitySchemes"]["session"]["name"],
        "__Host-meshuptime-session"
    );
    assert!(
        v["paths"]["/livez"].is_object() && v["paths"]["/readyz"].is_object(),
        "{v}"
    );
}

#[tokio::test]
async fn http_metrics_use_route_templates_not_raw_paths() {
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    let _guard = metrics::set_default_local_recorder(&recorder);
    send(app(true), get_req("/test/items/12345")).await;
    let out = handle.render();
    assert!(out.contains("route=\"/test/items/{id}\""), "{out}");
    assert!(
        !out.contains("12345"),
        "raw path ids must not become labels: {out}"
    );
}

#[test]
fn error_mapping_table() {
    use axum::response::IntoResponse;
    let cases: Vec<(ApiError, u16, &str)> = vec![
        (ApiError::Unauthorized, 401, "unauthorized"),
        (ApiError::NotFound, 404, "not-found"),
        (ApiError::Gone, 410, "monitor-deleted"),
        (
            ApiError::InvalidRequest("bad cursor".into()),
            400,
            "invalid-request",
        ),
        (ApiError::Validation(vec![]), 422, "validation-failed"),
        (ApiError::PayloadTooLarge, 413, "payload-too-large"),
        (ApiError::PreconditionFailed, 412, "precondition-failed"),
        (
            ApiError::IdempotencyKeyReused,
            422,
            "idempotency-key-reused",
        ),
        (ApiError::SpecUnsupported, 409, "spec-unsupported"),
        (ApiError::StorageUnavailable, 503, "storage-unavailable"),
        (
            ApiError::WriteOutcomeUnknown {
                resource_id: Some("m-1".into()),
            },
            503,
            "write-outcome-unknown",
        ),
        (ApiError::Overloaded, 503, "overloaded"),
        (ApiError::Timeout, 503, "timeout"),
        (ApiError::Internal, 500, "internal"),
    ];
    for (err, status, code) in cases {
        let resp = err.into_response();
        assert_eq!(resp.status().as_u16(), status, "{code}");
        let p = resp
            .extensions()
            .get::<meshuptime_api::Problem>()
            .cloned()
            .expect("problem attached");
        assert_eq!(p.code, code);
        if status == 503 {
            assert!(
                resp.headers().contains_key(header::RETRY_AFTER),
                "{code} sets Retry-After"
            );
        }
    }
}

#[tokio::test]
async fn problem_never_contains_internal_detail() {
    use axum::response::IntoResponse;
    let resp = ApiError::Internal.into_response();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let v = json(&body);
    assert!(
        v.get("detail").is_none_or(serde_json::Value::is_null),
        "{v}"
    );
}

#[tokio::test]
async fn write_outcome_unknown_names_the_resource() {
    use axum::response::IntoResponse;
    let resp = ApiError::WriteOutcomeUnknown {
        resource_id: Some("0190f3a0-5b6c-7d8e-9f00-112233445566".into()),
    }
    .into_response();
    let v = json(&resp.into_body().collect().await.unwrap().to_bytes());
    assert_eq!(v["resource_id"], "0190f3a0-5b6c-7d8e-9f00-112233445566");
}
