#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use axum::{
    Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
    response::Response,
};
use common::*;
use futures::StreamExt;
use meshuptime_domain::monitor::HealthState;
use meshuptime_public_web::{LIVE_CSP, PublicWeb};
use std::net::SocketAddr;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn open(router: &Router, path: &str, peer: &str) -> Response {
    let mut req = Request::builder()
        .uri(path)
        .header("host", DEFAULT_HOST)
        .header("accept-encoding", "br, gzip")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    router.clone().oneshot(req).await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn stream_is_immediate_uncompressed_scoped_and_releases_its_slots() {
    let w = world().await;
    let mut cfg = settings(&[], None);
    cfg.max_concurrency = 1;
    cfg.live.max_streams = 2;
    cfg.live.per_address = 1;
    let router = w.router(cfg);
    let peer = "192.0.2.8:1234";
    let page = get(&router, DEFAULT_HOST, "/acme").await;
    assert_eq!(page.header("content-security-policy"), Some(LIVE_CSP));
    assert!(
        page.text().contains("<noscript><meta")
            && page
                .text()
                .contains(r#"rel="mu-events" href="/acme/events""#)
            && page.text().contains("/live.js\" defer")
    );
    let response = open(&router, "/acme/events", peer).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    assert!(response.headers().get("content-encoding").is_none());
    let mut body = response.into_body().into_data_stream();
    let first = String::from_utf8(body.next().await.unwrap().unwrap().to_vec()).unwrap();
    let retry: u32 = first
        .lines()
        .next()
        .unwrap()
        .strip_prefix("retry: ")
        .unwrap()
        .parse()
        .unwrap();
    assert!((10000..=20000).contains(&retry));
    assert!(
        first.contains(&w.board.published_by_slug("acme").unwrap().status_etag)
            && !first.contains("id:")
    );
    let second = open(&router, "/acme/events", peer).await;
    assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(second.headers()["retry-after"], "30");
    let other = open(&router, "/acme/events", "192.0.2.9:1234").await;
    assert_eq!(other.status(), StatusCode::OK);
    assert_eq!(
        open(&router, "/acme/events", "192.0.2.10:1234")
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        get(&router, DEFAULT_HOST, "/acme/summary.json")
            .await
            .status,
        StatusCode::OK
    );
    drop(other);
    w.health(&[(monitor_id(1), HealthState::Down)]);
    w.board.recompute().await;
    let update = String::from_utf8(body.next().await.unwrap().unwrap().to_vec()).unwrap();
    assert_eq!(
        update,
        format!(
            "event: status\ndata: {{\"status_etag\":\"{}\"}}\n\n",
            w.board.published_by_slug("acme").unwrap().status_etag
        )
    );
    assert_eq!(
        &body.next().await.unwrap().unwrap()[..],
        b": keep-alive\n\n"
    );
    w.delete(1, 3).await;
    w.compute().await;
    assert_eq!(
        &body.next().await.unwrap().unwrap()[..],
        b"event: end\ndata: {}\n\n"
    );
    assert!(body.next().await.is_none());
    assert_eq!(
        open(&router, "/acme/events", peer).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        open(&router, "/draft/events", peer).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        open(&router, "/other/events", peer).await.status(),
        StatusCode::OK
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_lifetime_and_disabled_mode() {
    let w = world().await;
    let mut cfg = settings(&[], None);
    cfg.live.lifetime = Duration::from_secs(60);
    let shutdown = CancellationToken::new();
    let r = PublicWeb::router_with_shutdown(
        cfg.clone(),
        w.board.clone(),
        w.renderer.clone(),
        w.readiness.clone(),
        shutdown.clone(),
    );
    let peer = "192.0.2.8:1234";
    for stop in [false, true] {
        let mut body = open(&r, "/acme/events", peer)
            .await
            .into_body()
            .into_data_stream();
        body.next().await.unwrap().unwrap();
        if stop {
            shutdown.cancel();
        } else {
            tokio::time::advance(Duration::from_secs(61)).await;
        }
        assert_eq!(
            &body.next().await.unwrap().unwrap()[..],
            b"event: end\ndata: {}\n\n"
        );
    }
    cfg.live.enabled = false;
    let r = w.router(cfg);
    assert_eq!(
        open(&r, "/acme/events", peer).await.status(),
        StatusCode::NOT_FOUND
    );
    let page = get(&r, DEFAULT_HOST, "/acme").await;
    assert!(!page.text().contains("live.js") && !page.text().contains("<noscript>"));
    assert!(page.text().contains("http-equiv=\"refresh\""));
    assert!(
        !page
            .header("content-security-policy")
            .unwrap()
            .contains("script-src")
    );
}
