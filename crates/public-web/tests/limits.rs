#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The public listener's limits (design D19): per client address, with trusted proxies only;
//! IPv6 by /64; the render cache's bound. (The concurrency cap and the timeout are tested over
//! the real stack in `src/limits.rs`.)

mod common;

use axum::http::StatusCode;
use bytes::Bytes;
use common::*;
use meshuptime_auth::ratelimit::RateLimit;
use meshuptime_public_web::{CacheKey, PublicSettings, RENDER_CACHE_BYTES, RenderCache, Rendered};
use std::sync::Arc;

fn limited(per_minute: u32, burst: u32, trusted: &[&str]) -> PublicSettings {
    PublicSettings {
        rate_limit: RateLimit { per_minute, burst },
        trusted_proxies: trusted.iter().map(|c| c.parse().unwrap()).collect(),
        ..PublicSettings::default()
    }
}

#[tokio::test]
async fn rate_limit_per_address_honours_trusted_proxies_only() {
    let w = world().await;
    let router = w.router(limited(1, 2, &["10.0.0.0/8"]));
    let call = |peer: &'static str, xff: Option<&'static str>, path: &'static str| {
        let mut c = Call::get(DEFAULT_HOST, path).from(peer);
        if let Some(xff) = xff {
            c = c.header("x-forwarded-for", xff);
        }
        c
    };
    // An untrusted peer is the client, whatever it forwards.
    for xff in ["1.1.1.1", "2.2.2.2"] {
        let r = call("203.0.113.9:1000", Some(xff), "/acme")
            .send(&router)
            .await;
        assert_eq!(r.status, StatusCode::OK);
    }
    let r = call("203.0.113.9:2000", Some("3.3.3.3"), "/acme/summary.json")
        .send(&router)
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let wait: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=60).contains(&wait), "{wait}");
    assert_eq!(
        r.body,
        meshuptime_public_web::problem_body("rate-limited").as_bytes()
    );
    let html = call("203.0.113.9:2000", None, "/acme").send(&router).await;
    assert_eq!(html.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(html.body, w.renderer.render_error(429).to_vec());
    // Assets count too; `/_readyz` never does (proxies' health checks).
    let v = w.renderer.version().to_string();
    let asset = format!("/_assets/{v}/style.css");
    let r = Call::get(DEFAULT_HOST, &asset)
        .from("203.0.113.9:1")
        .send(&router)
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    for _ in 0..10 {
        let r = call("203.0.113.9:1", None, "/_readyz").send(&router).await;
        assert_eq!(r.status, StatusCode::OK);
    }
    // Behind a trusted proxy, the right-most untrusted hop is the client.
    for client in ["1.2.3.4", "5.6.7.8"] {
        for _ in 0..2 {
            let r = Call::get(DEFAULT_HOST, "/acme")
                .from("10.0.0.2:1")
                .header("x-forwarded-for", &format!("9.9.9.9, {client}"))
                .send(&router)
                .await;
            assert_eq!(r.status, StatusCode::OK, "{client}");
        }
        let r = Call::get(DEFAULT_HOST, "/acme")
            .from("10.0.0.3:1")
            .header("x-forwarded-for", &format!("{client}, 10.0.0.9"))
            .send(&router)
            .await;
        assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{client}");
    }
    // Another listener's trusted proxies are not these: without any, the proxy is the client.
    let router = w.router(limited(1, 2, &[]));
    for (n, client) in ["1.1.1.1", "2.2.2.2", "3.3.3.3"].iter().enumerate() {
        let r = call("10.0.0.2:1", Some(client), "/acme")
            .send(&router)
            .await;
        let expected = if n < 2 {
            StatusCode::OK
        } else {
            StatusCode::TOO_MANY_REQUESTS
        };
        assert_eq!(r.status, expected, "{client}");
    }
}

#[tokio::test]
async fn ipv6_addresses_share_a_slash_64() {
    let w = world().await;
    let router = w.router(limited(1, 3, &[]));
    for n in 1..=3 {
        let peer = format!("[2001:db8:1:2::{n:x}]:443");
        let r = Call::get(DEFAULT_HOST, "/acme")
            .from(&peer)
            .send(&router)
            .await;
        assert_eq!(r.status, StatusCode::OK);
    }
    let r = Call::get(DEFAULT_HOST, "/acme")
        .from("[2001:db8:1:2:ffff::1]:443")
        .send(&router)
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "the same /64");
    let r = Call::get(DEFAULT_HOST, "/acme")
        .from("[2001:db8:1:3::1]:443")
        .send(&router)
        .await;
    assert_eq!(r.status, StatusCode::OK, "another /64");
    // An IPv4-mapped peer is its IPv4 address.
    let router = w.router(limited(1, 1, &[]));
    let r = Call::get(DEFAULT_HOST, "/acme")
        .from("198.51.100.7:1")
        .send(&router)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = Call::get(DEFAULT_HOST, "/acme")
        .from("[::ffff:198.51.100.7]:1")
        .send(&router)
        .await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
}

fn key(n: u8) -> CacheKey {
    CacheKey {
        page: doc_id(u128::from(n)),
        base: "/acme".into(),
        summary_etag: format!("W/\"{n:016x}\""),
        theme: "0123456789ab".into(),
    }
}

fn rendered(len: usize) -> Arc<Rendered> {
    Arc::new(Rendered {
        body: Bytes::from(vec![b'x'; len]),
        etag: "W/\"0000000000000000\"".into(),
    })
}

#[tokio::test]
async fn the_render_cache_is_bounded_by_bytes() {
    assert_eq!(RENDER_CACHE_BYTES, 32 * 1024 * 1024);
    assert_eq!(
        PublicSettings::default().render_cache_bytes,
        RENDER_CACHE_BYTES
    );
    let cache = RenderCache::new(10_000);
    for n in 0..4 {
        cache.insert(key(n), rendered(3_000));
    }
    assert!(cache.bytes() <= 10_000, "{}", cache.bytes());
    assert_eq!(cache.len(), 3, "the oldest went");
    assert!(cache.get(&key(0)).is_none());
    // Use makes an entry recent: the next eviction takes the least recently used.
    assert!(cache.get(&key(1)).is_some());
    cache.insert(key(4), rendered(3_000));
    assert!(cache.get(&key(1)).is_some(), "used: kept");
    assert!(cache.get(&key(2)).is_none(), "least recently used: gone");
    // Replacing a key does not count it twice; an entry larger than the cache is not kept.
    cache.insert(key(4), rendered(3_000));
    assert_eq!(cache.len(), 3);
    cache.insert(key(9), rendered(20_000));
    assert!(cache.get(&key(9)).is_none());
    assert!(cache.bytes() <= 10_000);
    // Many renders of many pages stay within the bound.
    let cache = RenderCache::new(100_000);
    for n in 0..=255 {
        cache.insert(key(n), rendered(1_000 + usize::from(n)));
        assert!(cache.bytes() <= 100_000);
    }
    assert!(cache.len() < 100);
    assert!(cache.get(&key(255)).is_some());
}
