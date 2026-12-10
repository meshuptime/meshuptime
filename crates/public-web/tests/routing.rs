#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Host routing and what each route answers (design D15, D17, D18, D25): pages and their JSON,
//! the uniform 404, readiness, methods, and no node header.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use meshuptime_public_web::{CSP, problem_body};

#[tokio::test]
async fn serves_html_and_json_for_a_published_page() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    let snapshot = w.board.published_by_slug("acme").unwrap();

    let html = get(&router, DEFAULT_HOST, "/acme").await;
    assert_eq!(html.status, StatusCode::OK, "{}", html.text());
    assert_eq!(
        html.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    let text = html.text();
    assert!(text.contains("<title>acme title</title>"), "{text}");
    assert!(text.contains(&format!(
        r#"<meta name="mu-status" content="{}">"#,
        snapshot.status_etag
    )));
    assert!(text.contains(r#"<a href="/acme/summary.json">"#));
    assert!(!text.contains("secret monitor name"));
    assert!(html.header("etag").unwrap().starts_with("W/\""));

    let json = get(&router, DEFAULT_HOST, "/acme/summary.json").await;
    assert_eq!(json.status, StatusCode::OK);
    assert_eq!(json.header("content-type"), Some("application/json"));
    assert_eq!(json.body, snapshot.json.to_vec(), "the snapshot's bytes");
    assert_eq!(json.header("etag"), Some(snapshot.etag.as_str()));
    assert_ne!(json.header("etag"), html.header("etag"));

    // The other page, and the theme's assets.
    assert_eq!(
        get(&router, DEFAULT_HOST, "/other").await.status,
        StatusCode::OK
    );
    let v = w.renderer.version();
    let css = get(&router, DEFAULT_HOST, &format!("/_assets/{v}/style.css")).await;
    assert_eq!(css.status, StatusCode::OK);
    assert_eq!(css.header("content-type"), Some("text/css; charset=utf-8"));
    let svg = get(
        &router,
        "anything.example",
        &format!("/_assets/{v}/mark.svg"),
    )
    .await;
    assert_eq!(svg.header("content-type"), Some("image/svg+xml"));
}

#[tokio::test]
async fn custom_domain_default_host_any_host_and_default_page() {
    let w = world().await;
    let v = w.renderer.version().to_string();

    // With default hosts listed.
    let router = w.router(settings(&[DEFAULT_HOST, "localhost"], Some("acme")));
    // The page's own domain: the page at `/`, its JSON at `/summary.json`, nothing else.
    let page = get(&router, "status.acme.example", "/").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.text().contains(r#"<a class="brand" href="/">"#));
    assert!(page.text().contains(r#"<a href="/summary.json">"#));
    let json = get(&router, "Status.ACME.example.:443", "/summary.json").await;
    assert_eq!(json.status, StatusCode::OK, "normalized like any host");
    // One trailing dot is removed (F18), not two.
    for host in ["status.acme.example..", "status.acme.example..:443"] {
        assert_eq!(
            get(&router, host, "/").await.status,
            StatusCode::NOT_FOUND,
            "{host}"
        );
    }
    for path in ["/acme", "/other", "/acme/summary.json", "/index.html"] {
        assert_eq!(
            get(&router, "status.acme.example", path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    // A default host: pages by slug; `/` is the default page, linking below its slug.
    let by_slug = get(&router, DEFAULT_HOST, "/acme").await;
    assert_eq!(by_slug.status, StatusCode::OK);
    let root = get(&router, "Status.Example.COM:8081", "/").await;
    assert_eq!(root.status, StatusCode::OK);
    assert_eq!(root.body, by_slug.body, "the default page, as at its slug");
    assert!(root.text().contains(r#"<a href="/acme/summary.json">"#));
    let redirect = get(&router, DEFAULT_HOST, "/acme/").await;
    assert_eq!(redirect.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(redirect.header("location"), Some("/acme"));
    assert_eq!(
        get(&router, "localhost:8081", "/other").await.status,
        StatusCode::OK
    );
    // Another host is no default host.
    assert_eq!(
        get(&router, "elsewhere.example", "/acme").await.status,
        StatusCode::NOT_FOUND
    );
    // `X-Forwarded-Host` is never read.
    let forwarded = Call::get("elsewhere.example", "/")
        .header("x-forwarded-host", "status.acme.example")
        .send(&router)
        .await;
    assert_eq!(forwarded.status, StatusCode::NOT_FOUND);
    // Global routes on any host.
    for host in ["elsewhere.example", "status.acme.example", DEFAULT_HOST] {
        assert_eq!(
            get(&router, host, &format!("/_assets/{v}/favicon.svg"))
                .await
                .status,
            StatusCode::OK,
            "{host}"
        );
        assert_eq!(get(&router, host, "/_readyz").await.status, StatusCode::OK);
    }

    // With no default hosts listed, any host that is not a page's domain is one: an address,
    // `localhost`, garbage, or no `Host` at all.
    let router = w.router(settings(&[], None));
    for host in [
        "anything.example",
        "10.0.0.5:8081",
        "localhost",
        "[::1]:8081",
        "not a host",
    ] {
        assert_eq!(
            get(&router, host, "/acme").await.status,
            StatusCode::OK,
            "{host}"
        );
    }
    assert_eq!(
        Call::get("", "/acme").no_host().send(&router).await.status,
        StatusCode::OK
    );
    // Without a default page, `/` is a 404.
    assert_eq!(
        get(&router, DEFAULT_HOST, "/").await.status,
        StatusCode::NOT_FOUND
    );
    // HTTP/2 and absolute-form requests name the host in the target.
    let absolute = Call::get(
        "elsewhere.example",
        "http://status.acme.example/summary.json",
    )
    .send(&w.router(settings(&[DEFAULT_HOST], None)))
    .await;
    assert_eq!(absolute.status, StatusCode::OK);
}

#[tokio::test]
async fn drafts_unknown_slugs_conflict_losers_and_draft_domains_answer_identically() {
    let w = world().await;
    let router = w.router(settings(&[DEFAULT_HOST], None));
    let missing_asset = format!("/_assets/{}/nope.css", w.renderer.version());
    let mut html = Vec::new();
    let mut json = Vec::new();
    for (host, path) in [
        (DEFAULT_HOST, "/nope"),
        (DEFAULT_HOST, "/draft"),
        (DEFAULT_HOST, "/contested"),
        (DEFAULT_HOST, "/"),
        ("draft.example", "/"),
        ("contested.example", "/"),
        ("unknown.example", "/"),
        ("unknown.example", "/acme"),
        (DEFAULT_HOST, "/acme/nope"),
        (DEFAULT_HOST, "/%3Cscript%3Ealert(1)%3C/script%3E"),
        (DEFAULT_HOST, "/gone"),
        ("gone.example", "/"),
        (DEFAULT_HOST, "/nope/"),
        (DEFAULT_HOST, "/_assets/000000000000/style.css"),
        (DEFAULT_HOST, "/_assets/nope"),
        (DEFAULT_HOST, &missing_asset),
    ] {
        html.push((host, path, get(&router, host, path).await));
    }
    // Compressed or not, the same 404.
    let gzip = Call::get(DEFAULT_HOST, "/draft")
        .header("accept-encoding", "gzip, br")
        .send(&router)
        .await;
    html.push((DEFAULT_HOST, "/draft (gzip)", gzip));
    for (host, path) in [
        (DEFAULT_HOST, "/nope/summary.json"),
        (DEFAULT_HOST, "/draft/summary.json"),
        (DEFAULT_HOST, "/contested/summary.json"),
        ("draft.example", "/summary.json"),
        ("contested.example", "/summary.json"),
        ("unknown.example", "/summary.json"),
        (DEFAULT_HOST, "/gone/summary.json"),
        ("gone.example", "/summary.json"),
    ] {
        json.push((host, path, get(&router, host, path).await));
    }
    for group in [&html, &json] {
        let (_, _, first) = &group[0];
        assert_eq!(first.status, StatusCode::NOT_FOUND);
        for (host, path, r) in group.iter() {
            assert_eq!(r.comparable(), first.comparable(), "{host} {path}");
            assert!(r.header("x-request-id").is_some());
        }
    }
    // `HEAD`: the same status and headers, without the body, stating its length (hyper states
    // the length of a `GET` itself; in process only `HEAD` carries it).
    for (group, path) in [(&html, "/draft"), (&json, "/draft/summary.json")] {
        let head = Call::get(DEFAULT_HOST, path)
            .method(Method::HEAD)
            .send(&router)
            .await;
        let (status, headers, body) = group[0].2.comparable();
        let (head_status, mut head_headers, head_body) = head.comparable();
        let length = body.len().to_string();
        assert!(head_headers.contains(&("content-length".to_string(), length)));
        head_headers.retain(|(name, _)| name != "content-length");
        assert_eq!(
            (head_status, head_headers),
            (status, headers),
            "HEAD {path}"
        );
        assert!(head_body.is_empty());
    }
    let (_, _, h) = &html[0];
    assert_eq!(h.header("content-type"), Some("text/html; charset=utf-8"));
    assert_eq!(h.body, w.renderer.render_error(404).to_vec());
    let (_, _, j) = &json[0];
    assert_eq!(j.header("content-type"), Some("application/problem+json"));
    assert_eq!(j.body, problem_body("not-found").as_bytes());

    // With no default hosts, a draft's domain is any host: it serves the default page, as an
    // unknown host does (otherwise its 404 would tell it apart).
    let router = w.router(settings(&[], Some("acme")));
    let unknown = get(&router, "unknown.example", "/").await;
    assert_eq!(unknown.status, StatusCode::OK);
    for host in ["draft.example", "contested.example"] {
        assert_eq!(
            get(&router, host, "/").await.comparable(),
            unknown.comparable(),
            "{host}"
        );
    }
}

#[tokio::test]
async fn csp_and_security_headers() {
    let w = world().await;
    let mut cfg = settings(&[], None);
    cfg.live.enabled = false;
    let router = w.router(cfg);
    assert_eq!(
        CSP,
        "default-src 'none'; style-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    let v = w.renderer.version().to_string();
    for path in [
        "/acme",
        "/acme/summary.json",
        "/nope",
        "/nope/summary.json",
        "/_readyz",
        &format!("/_assets/{v}/mark.svg"),
    ] {
        let r = get(&router, DEFAULT_HOST, path).await;
        assert_eq!(r.header("content-security-policy"), Some(CSP), "{path}");
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(r.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(r.header("cross-origin-opener-policy"), Some("same-origin"));
        assert_eq!(r.header("vary"), Some("accept-encoding"), "{path}");
    }
    // Compressed on request, with one validator for both forms.
    let plain = get(&router, DEFAULT_HOST, "/acme").await;
    let gzip = Call::get(DEFAULT_HOST, "/acme")
        .header("accept-encoding", "gzip")
        .send(&router)
        .await;
    assert_eq!(gzip.status, StatusCode::OK);
    assert_eq!(gzip.header("content-encoding"), Some("gzip"));
    assert_eq!(gzip.header("etag"), plain.header("etag"));
    assert_eq!(gzip.header("vary"), Some("accept-encoding"));
    assert!(gzip.body.len() < plain.body.len());
    let br = Call::get(DEFAULT_HOST, "/acme/summary.json")
        .header("accept-encoding", "br")
        .send(&router)
        .await;
    assert_eq!(br.header("content-encoding"), Some("br"));
}

#[tokio::test]
async fn no_node_header_and_fixed_error_bodies() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    let v = w.renderer.version().to_string();
    for (method, path) in [
        (Method::GET, "/acme"),
        (Method::GET, "/acme/summary.json"),
        (Method::GET, "/nope"),
        (Method::GET, "/_readyz"),
        (Method::GET, &format!("/_assets/{v}/style.css")),
        (Method::POST, "/acme"),
        (Method::DELETE, "/acme/summary.json"),
    ] {
        let r = Call::get(DEFAULT_HOST, path)
            .method(method.clone())
            .send(&router)
            .await;
        assert_eq!(r.header("x-meshuptime-node"), None, "{method} {path}");
        assert_eq!(r.header("server"), None);
        let text = r.text();
        for secret in [
            "secret monitor name",
            "00000000-0000-0000-0000-000000000001",
        ] {
            assert!(!text.contains(secret), "{method} {path}: {secret}");
        }
    }
    let r = Call::get(DEFAULT_HOST, "/acme/summary.json")
        .method(Method::PUT)
        .send(&router)
        .await;
    assert_eq!(r.body, problem_body("method-not-allowed").as_bytes());
    let r = Call::get(DEFAULT_HOST, "/acme")
        .method(Method::PUT)
        .send(&router)
        .await;
    assert_eq!(r.body, w.renderer.render_error(405).to_vec());
    // The 404 body is fixed: nothing of the request (here, its path) is in it.
    let r = get(&router, DEFAULT_HOST, "/a-very-particular-path").await;
    assert!(!r.text().contains("particular"));
    let r = get(
        &router,
        DEFAULT_HOST,
        "/a-very-particular-path/summary.json",
    )
    .await;
    assert_eq!(r.body, problem_body("not-found").as_bytes());
}

#[tokio::test]
async fn head_is_served_and_other_methods_are_405() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    for path in ["/acme", "/acme/summary.json", "/nope", "/_readyz"] {
        let get_ = get(&router, DEFAULT_HOST, path).await;
        let head = Call::get(DEFAULT_HOST, path)
            .method(Method::HEAD)
            .send(&router)
            .await;
        assert_eq!(head.status, get_.status, "{path}");
        assert!(head.body.is_empty(), "{path}");
        for name in [
            "content-type",
            "etag",
            "cache-control",
            "content-security-policy",
        ] {
            assert_eq!(head.header(name), get_.header(name), "{path} {name}");
        }
        assert_eq!(
            head.header("content-length"),
            Some(get_.body.len().to_string().as_str()),
            "{path}"
        );
    }
    let mut bodies = Vec::new();
    for method in [
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::TRACE,
        Method::from_bytes(b"PROPFIND").unwrap(),
    ] {
        for path in ["/acme", "/nope", "/_readyz", "/acme/summary.json"] {
            let r = Call::get(DEFAULT_HOST, path)
                .method(method.clone())
                .send(&router)
                .await;
            assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
            assert_eq!(r.header("allow"), Some("GET, HEAD"));
            if path == "/acme" || path == "/nope" {
                bodies.push(r.comparable());
            }
        }
    }
    assert!(
        bodies.windows(2).all(|w| w[0] == w[1]),
        "the same 405 everywhere"
    );
}

#[tokio::test]
async fn readyz_waits_for_the_board() {
    let w = World::new();
    w.page(1, &spec("acme", true, &[], &[(monitor_id(1), "API")]))
        .await;
    let router = w.router(settings(&[], None));
    let r = get(&router, DEFAULT_HOST, "/_readyz").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(r.body, br#"{"status":"not_ready"}"#);
    assert_eq!(r.header("content-type"), Some("application/json"));
    // Pages wait too, whatever the host or path.
    for path in ["/acme", "/nope", "/"] {
        let r = get(&router, DEFAULT_HOST, path).await;
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(r.header("retry-after"), Some("5"));
        assert_eq!(r.body, w.renderer.render_error(503).to_vec());
    }
    let r = get(&router, DEFAULT_HOST, "/acme/summary.json").await;
    assert_eq!(r.body, problem_body("not-ready").as_bytes());
    // Assets do not depend on the board.
    let v = w.renderer.version().to_string();
    assert_eq!(
        get(&router, DEFAULT_HOST, &format!("/_assets/{v}/style.css"))
            .await
            .status,
        StatusCode::OK
    );

    w.compute().await;
    let r = get(&router, DEFAULT_HOST, "/_readyz").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, br#"{"status":"ready"}"#);
    assert_eq!(
        get(&router, DEFAULT_HOST, "/acme").await.status,
        StatusCode::OK
    );

    // A node that is not ready (shutting down, or its storage is gone) is not ready here.
    w.readiness
        .0
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        get(&router, DEFAULT_HOST, "/_readyz").await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn json_bytes_equal_the_admin_preview() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    let public = get(&router, DEFAULT_HOST, "/acme/summary.json").await;
    // What the admin preview serializes (`GET /api/v1/status-pages/{id}/preview` writes this
    // value with `axum::Json`, which is `serde_json::to_vec`).
    let preview = w.pages.preview(doc_id(1)).await.unwrap();
    assert_eq!(public.body, serde_json::to_vec(&*preview).unwrap());
    // Drafts have a preview and no public JSON.
    assert!(w.pages.preview(doc_id(2)).await.is_ok());
    assert_eq!(
        get(&router, DEFAULT_HOST, "/draft/summary.json")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

/// Fix round 1 (M4c): incident rows carry probe reasons, nodes, authors and acknowledgements;
/// the public page and its JSON show the published text and the display names, and none of
/// those.
#[tokio::test]
async fn the_public_page_carries_no_reasons_authors_nodes_or_acknowledgements() {
    let w = world().await;
    let router = w.router(settings(&[], None));
    let html = get(&router, DEFAULT_HOST, "/acme").await.text();
    let json = get(&router, DEFAULT_HOST, "/acme/summary.json")
        .await
        .text();
    for text in [&html, &json] {
        // Positive controls: what an operator published, and the automatic incident's title.
        for published in [
            "Published incident title",
            "Published first message",
            "Published update message: we confirmed the reason",
            "API outage",
        ] {
            assert!(text.contains(published), "{published} is missing");
        }
        let uuid = |n: u128| uuid::Uuid::from_u128(n).to_string();
        for secret in [
            "secret_probe_reason".to_string(),
            "secret monitor name".into(),
            uuid(SECRET_NODE),
            uuid(SECRET_AUTHOR),
            uuid(SECRET_ACKNOWLEDGER),
            uuid(1),
        ] {
            assert!(!text.contains(&secret), "{secret} leaked");
        }
    }
    let data: serde_json::Value = serde_json::from_str(&json).unwrap();
    for incident in data["incidents"]["active"]
        .as_array()
        .unwrap()
        .iter()
        .chain(data["incidents"]["recent"].as_array().unwrap())
    {
        let updates = incident["updates"].as_array().unwrap();
        // The automatic incident had only internal events; the manual one had two public
        // updates plus a private acknowledgement. Operator prose may use any of those words.
        match incident["title"].as_str().unwrap() {
            "API outage" => assert!(updates.is_empty()),
            "Published incident title" => assert_eq!(updates.len(), 2),
            other => panic!("unexpected incident {other}"),
        }
        for update in updates {
            let fields = update.as_object().unwrap();
            assert!(
                fields
                    .keys()
                    .all(|k| matches!(k.as_str(), "at" | "status" | "message")),
                "internal fields in {update}"
            );
        }
    }
}
