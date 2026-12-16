#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use axum::http::StatusCode;
use common::*;
use meshuptime_auth::ratelimit::RateLimit;
use roxmltree::Document;
use uuid::Uuid;

#[tokio::test]
async fn feeds_are_valid_xml_with_absolute_links_and_independent_validators() {
    let w = world().await;
    let mut page = spec(
        "acme",
        true,
        &["status.acme.example"],
        &[(monitor_id(1), "API")],
    );
    let title = "Release A < B & C ]]> D";
    // Valid in a page title, but not an XML 1.0 character.
    page.title = format!("{title}\u{ffff}");
    w.edit(1, 2, &page).await;
    w.compute().await;
    let mut settings = settings(&[], None);
    settings
        .trusted_proxies
        .push("192.0.2.0/24".parse().unwrap());
    let router = w.router(settings.clone());
    for (ext, media) in [
        ("rss", "application/rss+xml; charset=utf-8"),
        ("atom", "application/atom+xml; charset=utf-8"),
    ] {
        let path = format!("/acme/feed.{ext}");
        let first = Call::get("example.com:8081", &path)
            .header("x-forwarded-proto", "https")
            .send(&router)
            .await;
        assert_eq!(first.status, StatusCode::OK, "{}", first.text());
        assert_eq!(first.header("content-type"), Some(media));
        assert_eq!(first.header("access-control-allow-origin"), Some("*"));
        assert_eq!(
            first.header("cache-control"),
            Some("public, max-age=60, stale-while-revalidate=60, stale-if-error=600")
        );
        let text = first.text();
        let doc = Document::parse(&text).unwrap();
        assert!(
            doc.descendants()
                .any(|n| n.has_tag_name("title") && n.text() == Some(title))
        );
        assert!(text.contains(&format!("http://example.com:8081{path}")));
        assert!(text.contains(&format!("urn:uuid:{}", Uuid::from_u128(0x3A40))));
        assert!(text.contains(&format!(
            "http://example.com:8081/acme/incidents/{}",
            Uuid::from_u128(0x3A40)
        )));
        assert!(!text.contains("secret_probe_reason"));
        let tag = first.header("etag").unwrap();
        let repeat = Call::get("example.com:8081", &path)
            .header("if-none-match", tag)
            .send(&router)
            .await;
        assert_eq!(repeat.status, StatusCode::NOT_MODIFIED);
        let proxied = Call::get("example.com:8081", &path)
            .from("192.0.2.8:5000")
            .header("x-forwarded-proto", "https")
            .header("if-none-match", tag)
            .send(&router)
            .await;
        assert_eq!(proxied.status, StatusCode::OK);
        assert!(
            proxied
                .text()
                .contains(&format!("https://example.com:8081{path}"))
        );
        assert_ne!(first.header("etag"), proxied.header("etag"));
    }
    settings.public_origin = Some("https://canonical.example".into());
    let canonical = w.router(settings);
    assert!(
        get(&canonical, DEFAULT_HOST, "/acme/feed.atom")
            .await
            .text()
            .contains("https://canonical.example/acme/feed.atom")
    );
    assert!(
        get(&canonical, "status.acme.example", "/feed.atom")
            .await
            .text()
            .contains("http://status.acme.example/feed.atom")
    );
}

#[tokio::test]
async fn detail_is_scoped_to_the_public_page() {
    let w = world().await;
    w.page(
        7,
        &spec("unrelated", true, &[], &[(monitor_id(70), "Archive")]),
    )
    .await;
    w.compute().await;
    let router = w.router(settings(&[], None));
    let id = Uuid::from_u128(0x3A40);
    let page = get(&router, DEFAULT_HOST, &format!("/acme/incidents/{id}")).await;
    assert_eq!(page.status, StatusCode::OK);
    let html = page.text();
    let latest = html.find("Published update message").unwrap();
    let first = html.find("Published first message").unwrap();
    assert!(latest < first, "show the full timeline newest first");
    assert!(!html.contains("<details"));
    assert!(html.contains(r#"href="https://www.meshuptime.dev/""#));
    assert!(html.contains(r#"href="/acme""#));
    assert!(!html.contains("secret_probe_reason"));
    let unknown = get(&router, DEFAULT_HOST, "/acme/incidents/missing").await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    for slug in ["unrelated", "draft"] {
        assert_eq!(
            get(&router, DEFAULT_HOST, &format!("/{slug}/incidents/{id}"))
                .await
                .comparable(),
            unknown.comparable()
        );
    }
}

#[tokio::test]
async fn domain_check_answers_only_for_owned_published_domains_and_has_its_own_budget() {
    let w = world().await;
    let mut settings = settings(&[DEFAULT_HOST], None);
    settings.rate_limit = RateLimit {
        per_minute: 1,
        burst: 1,
    };
    settings.domain_check = RateLimit {
        per_minute: 1,
        burst: 7,
    };
    let router = w.router(settings);
    let check = |domain: &str| format!("/api/v1/public/domains/check?domain={domain}");
    assert_eq!(
        get(&router, DEFAULT_HOST, "/acme").await.status,
        StatusCode::OK
    );
    for domain in ["STATUS.ACME.EXAMPLE.", DEFAULT_HOST] {
        let r = get(&router, DEFAULT_HOST, &check(domain)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        let json: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(
            json["domain"],
            domain.trim_end_matches('.').to_ascii_lowercase()
        );
        assert_eq!(json["allowed"], true);
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }
    let unknown = get(&router, DEFAULT_HOST, &check("unknown.example")).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.header("cache-control"), Some("no-store"));
    for domain in ["draft.example", "contested.example"] {
        assert_eq!(
            get(&router, DEFAULT_HOST, &check(domain))
                .await
                .comparable(),
            unknown.comparable()
        );
    }
    for domain in ["", "status.acme.example:443"] {
        assert_eq!(
            get(&router, DEFAULT_HOST, &check(domain)).await.status,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        get(&router, DEFAULT_HOST, &check(DEFAULT_HOST))
            .await
            .status,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        get(&router, DEFAULT_HOST, "/_readyz").await.status,
        StatusCode::OK
    );
}
