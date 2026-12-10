#![allow(clippy::unwrap_used, clippy::expect_used)]
//! HTTP caching on the public listener (design D17): weak ETags and 304s, `Cache-Control` per
//! route, and CORS on the JSON.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use meshuptime_domain::monitor::HealthState;
use meshuptime_public_web::{PublicSettings, Renderer};
use std::sync::{Arc, OnceLock};

#[tokio::test]
async fn etag_and_304() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    for path in ["/acme", "/acme/summary.json"] {
        let first = get(&router, DEFAULT_HOST, path).await;
        let etag = first.header("etag").unwrap().to_string();
        assert!(etag.starts_with("W/\"") && etag.len() == 20, "{etag}");
        let strong = etag.trim_start_matches("W/").to_string();
        for matching in [
            etag.as_str(),
            strong.as_str(),
            "*",
            &format!(r#""nope", {etag}"#),
        ] {
            let r = Call::get(DEFAULT_HOST, path)
                .header("if-none-match", matching)
                .send(&router)
                .await;
            assert_eq!(r.status, StatusCode::NOT_MODIFIED, "{path} {matching}");
            assert!(r.body.is_empty());
            assert_eq!(r.header("etag"), Some(etag.as_str()));
            assert_eq!(r.header("cache-control"), first.header("cache-control"));
        }
        // `HEAD` revalidates too.
        let head = Call::get(DEFAULT_HOST, path)
            .method(Method::HEAD)
            .header("if-none-match", &etag)
            .send(&router)
            .await;
        assert_eq!(head.status, StatusCode::NOT_MODIFIED);
        assert!(head.body.is_empty());
        assert_eq!(head.header("etag"), Some(etag.as_str()));
        let r = Call::get(DEFAULT_HOST, path)
            .header("if-none-match", r#"W/"0000000000000000""#)
            .send(&router)
            .await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(r.body, first.body);
    }
    // A change of the page's state is a new ETag, for both.
    let before = (
        get(&router, DEFAULT_HOST, "/acme").await,
        get(&router, DEFAULT_HOST, "/acme/summary.json").await,
    );
    w.health(&[(monitor_id(1), HealthState::Down)]);
    w.board.recompute().await;
    for (path, old) in [("/acme", &before.0), ("/acme/summary.json", &before.1)] {
        let r = Call::get(DEFAULT_HOST, path)
            .header("if-none-match", old.header("etag").unwrap())
            .send(&router)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{path}");
        assert_ne!(r.header("etag"), old.header("etag"));
    }
}

#[tokio::test]
async fn cache_headers_per_route() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    let page = "public, max-age=30, stale-while-revalidate=60, stale-if-error=600";
    let v = w.renderer.version().to_string();
    for (path, expected) in [
        ("/acme", page),
        ("/acme/summary.json", page),
        (
            &format!("/_assets/{v}/style.css"),
            "public, max-age=31536000, immutable",
        ),
        ("/nope", "public, max-age=10"),
        ("/nope/summary.json", "public, max-age=10"),
        (&format!("/_assets/{v}/nope.css"), "public, max-age=10"),
        ("/_assets/000000000000/style.css", "public, max-age=10"),
        ("/_readyz", "no-store"),
    ] {
        let r = get(&router, DEFAULT_HOST, path).await;
        assert_eq!(r.header("cache-control"), Some(expected), "{path}");
    }
    // The configured ages.
    let router = w.router(PublicSettings {
        max_age_secs: 45,
        stale_while_revalidate_secs: 0,
        stale_if_error_secs: 86_400,
        ..PublicSettings::default()
    });
    let r = get(&router, DEFAULT_HOST, "/acme/summary.json").await;
    assert_eq!(
        r.header("cache-control"),
        Some("public, max-age=45, stale-while-revalidate=0, stale-if-error=86400")
    );
    // 405, 429 and 503 are never stored.
    let r = Call::get(DEFAULT_HOST, "/acme")
        .method(Method::POST)
        .send(&router)
        .await;
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let not_ready = World::new();
    let r = get(
        &not_ready.router(settings(&[], None)),
        DEFAULT_HOST,
        "/acme",
    )
    .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.header("cache-control"), Some("no-store"));
}

#[tokio::test]
async fn json_is_cors_open_and_html_is_not() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    let json = get(&router, DEFAULT_HOST, "/acme/summary.json").await;
    assert_eq!(json.header("access-control-allow-origin"), Some("*"));
    assert_eq!(json.header("access-control-allow-credentials"), None);
    let etag = json.header("etag").unwrap();
    let revalidated = Call::get(DEFAULT_HOST, "/acme/summary.json")
        .header("if-none-match", etag)
        .send(&router)
        .await;
    assert_eq!(revalidated.header("access-control-allow-origin"), Some("*"));
    for path in ["/acme", "/nope", "/nope/summary.json", "/_readyz"] {
        let r = get(&router, DEFAULT_HOST, path).await;
        assert_eq!(r.header("access-control-allow-origin"), None, "{path}");
    }
}

/// Render failures counted since the last call (this binary's metrics recorder).
fn render_failures() -> u64 {
    use meshuptime_observability::names::STATUS_RENDER_ERRORS_TOTAL;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
    static SNAPSHOTTER: OnceLock<Snapshotter> = OnceLock::new();
    let snapshotter = SNAPSHOTTER.get_or_init(|| {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        recorder.install().unwrap();
        snapshotter
    });
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(k, ..)| k.key().name() == STATUS_RENDER_ERRORS_TOTAL)
        .map(|(.., v)| if let DebugValue::Counter(n) = v { n } else { 0 })
        .sum()
}

/// Fix round 1 (d): a page whose render fails costs one render (logged and counted once) until
/// its snapshot changes; meanwhile every request gets the fixed 500 at once.
#[tokio::test]
async fn a_render_failure_is_cached_until_the_snapshot_changes() {
    let mut w = world().await;
    // A theme that validates (its fixtures are other pages) and fails on one page.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("templates")).unwrap();
    std::fs::write(
        dir.path().join("templates/page.html"),
        "{% extends \"base.html\" %}{% block main %}{% if page.slug == \"acme\" %}{{ nope }}{% endif %}{{ page.title }}{% endblock %}",
    )
    .unwrap();
    w.renderer = Arc::new(Renderer::new(Some(dir.path())).unwrap());
    let router = w.router(settings(&[], None));
    render_failures();
    for _ in 0..4 {
        let r = get(&router, DEFAULT_HOST, "/acme").await;
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(r.body, w.renderer.render_error(500).to_vec());
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }
    assert_eq!(render_failures(), 1, "one render, not one per request");
    // Other pages, and the JSON, are unaffected.
    assert_eq!(
        get(&router, DEFAULT_HOST, "/other").await.status,
        StatusCode::OK
    );
    assert_eq!(
        get(&router, DEFAULT_HOST, "/acme/summary.json")
            .await
            .status,
        StatusCode::OK
    );
    // A new snapshot is rendered again (and fails again, once).
    w.health(&[(monitor_id(1), HealthState::Down)]);
    w.board.recompute().await;
    for _ in 0..3 {
        let r = get(&router, DEFAULT_HOST, "/acme").await;
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    }
    assert_eq!(render_failures(), 1);
    assert_eq!(
        get(&router, DEFAULT_HOST, "/other").await.status,
        StatusCode::OK
    );
}
