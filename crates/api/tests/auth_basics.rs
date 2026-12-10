#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `Auth` extractor over the whole router: bearer tokens, session cookies with CSRF,
//! permissions on the existing routes, CORS, client addresses and log redaction.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use meshuptime_api::resolve_client_ip;
use meshuptime_domain::auth::{Role, Scope};
use std::net::IpAddr;

#[tokio::test]
async fn authenticated_budget_follows_the_principal_across_routes_and_credentials() {
    let app = test_app_with(AppOptions {
        principal_limit: Some(meshuptime_auth::ratelimit::RateLimit {
            per_minute: 1,
            burst: 2,
        }),
        ..Default::default()
    });
    let alice = app.session_for(Role::Editor).await;
    let issued = app
        .call_as(
            alice.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(serde_json::json!({"name":"read","scopes":["monitors:read"]})),
        )
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.text);
    let token = issued.body["token"].as_str().unwrap();
    let read = app
        .call_as(As::Bearer(token), "GET", "/api/v1/monitors", &[], None)
        .await;
    assert_eq!(read.status, StatusCode::OK);
    let full = app
        .call_as(alice.as_(), "GET", "/api/v1/auth/session", &[], None)
        .await;
    full.assert_problem(429, "rate-limited");
    assert!(full.header("retry-after").unwrap().parse::<u64>().unwrap() > 0);
    let bob = app.session_for(Role::Viewer).await;
    assert_eq!(
        app.call_as(bob.as_(), "GET", "/api/v1/monitors", &[], None)
            .await
            .status,
        StatusCode::OK
    );
    app.call_as(As::Bearer("invalid"), "GET", "/api/v1/monitors", &[], None)
        .await
        .assert_problem(401, "unauthorized");
    for path in ["/livez", "/api/v1/auth/config"] {
        assert_eq!(
            app.call_as(alice.as_(), "GET", path, &[], None)
                .await
                .status,
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn viewer_token_can_read_but_not_write_monitors() {
    let app = test_app();
    let token = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    let r = app
        .call_as(As::Bearer(&token), "GET", "/api/v1/monitors", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app
        .call_as(
            As::Bearer(&token),
            "POST",
            "/api/v1/monitors",
            &[],
            Some(monitor("x")),
        )
        .await;
    r.assert_problem(403, "forbidden");
    assert!(
        r.body["detail"]
            .as_str()
            .unwrap()
            .contains("monitors:write"),
        "{}",
        r.text
    );
}

#[tokio::test]
async fn editor_token_writes_monitors_and_viewer_session_cannot() {
    let app = test_app();
    let token = app.token_with(Role::Editor, &[Scope::MonitorsWrite]).await;
    let r = app
        .call_as(
            As::Bearer(&token),
            "POST",
            "/api/v1/monitors",
            &[],
            Some(monitor("w")),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let viewer = app.session_for(Role::Viewer).await;
    let r = app
        .call_as(
            viewer.as_(),
            "POST",
            "/api/v1/monitors",
            &[],
            Some(monitor("v")),
        )
        .await;
    r.assert_problem(403, "forbidden");
}

#[tokio::test]
async fn anonymous_gets_401_with_www_authenticate() {
    let app = test_app();
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/monitors", &[], None)
        .await;
    r.assert_problem(401, "unauthorized");
    assert_eq!(
        r.header("www-authenticate"),
        Some("Bearer realm=\"meshuptime\"")
    );
}

#[tokio::test]
async fn wrong_token_or_scheme_is_401_and_bootstrap_passes() {
    let app = test_app();
    for header in ["Bearer wrong", "Basic dXNlcjpwYXNz", "Bearer", "Token abc"] {
        let r = app
            .send(
                Request::get("/api/v1/monitors")
                    .header("authorization", header)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        r.assert_problem(401, "unauthorized");
    }
    let r = app
        .send(
            Request::get("/api/v1/monitors")
                .header("authorization", format!("bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "the scheme is case-insensitive");
}

#[tokio::test]
async fn invalid_bearer_never_falls_back_to_cookie() {
    let app = test_app();
    let s = app.session_for(Role::Editor).await;
    let r = app
        .send(
            Request::get("/api/v1/monitors")
                .header("authorization", "Bearer garbage")
                .header("cookie", &s.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    r.assert_problem(401, "unauthorized");
}

#[tokio::test]
async fn cookie_session_requires_csrf_for_unsafe_methods() {
    let app = test_app();
    let s = app.session_for(Role::Editor).await;
    let no_csrf = As::Session {
        cookie: &s.cookie,
        csrf: None,
    };
    let r = app
        .call_as(no_csrf, "POST", "/api/v1/monitors", &[], Some(monitor("a")))
        .await;
    r.assert_problem(403, "csrf-failed");
    let wrong = As::Session {
        cookie: &s.cookie,
        csrf: Some("x".repeat(43).leak()),
    };
    let r = app
        .call_as(wrong, "POST", "/api/v1/monitors", &[], Some(monitor("a")))
        .await;
    r.assert_problem(403, "csrf-failed");
    let r = app
        .call_as(s.as_(), "POST", "/api/v1/monitors", &[], Some(monitor("a")))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let r = app
        .call_as(no_csrf, "GET", "/api/v1/monitors", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "safe methods need no CSRF token");
}

#[tokio::test]
async fn stale_cookie_on_a_protected_route_is_401() {
    let app = test_app();
    let cookie = format!(
        "{}=mus_{}_{}",
        app.cookie_name,
        "0".repeat(32),
        "A".repeat(43)
    );
    let r = app
        .call_as(
            As::Session {
                cookie: &cookie,
                csrf: None,
            },
            "GET",
            "/api/v1/monitors",
            &[],
            None,
        )
        .await;
    r.assert_problem(401, "unauthorized");
}

#[tokio::test]
async fn nodes_mesh_and_system_require_their_read_scopes() {
    let app = test_app();
    let token = app.token_with(Role::Admin, &[Scope::MonitorsRead]).await;
    for (uri, scope) in [
        ("/api/v1/nodes", "nodes:read"),
        ("/api/v1/mesh", "mesh:read"),
        ("/api/v1/system", "system:read"),
        ("/api/v1/system/health", "system:read"),
    ] {
        let r = app.call_as(As::Bearer(&token), "GET", uri, &[], None).await;
        r.assert_problem(403, "forbidden");
        assert!(r.text.contains(scope), "{uri}: {}", r.text);
    }
    let viewer = app.session_for(Role::Viewer).await;
    for uri in [
        "/api/v1/nodes",
        "/api/v1/mesh",
        "/api/v1/system",
        "/api/v1/system/health",
    ] {
        let r = app.call_as(viewer.as_(), "GET", uri, &[], None).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.text);
    }
}

#[tokio::test]
async fn cors_allows_only_configured_origins() {
    let preflight = |origin: &str| {
        Request::builder()
            .method("OPTIONS")
            .uri("/api/v1/monitors")
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .header(
                "access-control-request-headers",
                "content-type,x-csrf-token",
            )
            .body(Body::empty())
            .unwrap()
    };
    let app = test_app_with(AppOptions {
        cors_origins: vec!["http://localhost:5173".into()],
        ..AppOptions::default()
    });
    let r = app.send(preflight("http://localhost:5173")).await;
    assert_eq!(
        r.header("access-control-allow-origin"),
        Some("http://localhost:5173")
    );
    assert_eq!(r.header("access-control-allow-credentials"), Some("true"));
    let allowed = r
        .header("access-control-allow-headers")
        .unwrap_or_default()
        .to_lowercase();
    assert!(allowed.contains("x-csrf-token"), "{allowed}");
    let r = app.send(preflight("http://evil.example")).await;
    assert_eq!(r.header("access-control-allow-origin"), None);
    let r = test_app().send(preflight("http://localhost:5173")).await;
    assert_eq!(
        r.header("access-control-allow-origin"),
        None,
        "deny by default"
    );
}

#[test]
fn client_ip_honours_trusted_proxies_only() {
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    let trusted = vec!["10.0.0.0/8".parse().unwrap()];
    let cases: [(&str, &[&str], &str); 15] = [
        ("203.0.113.9", &["1.2.3.4"], "203.0.113.9"),
        ("10.0.0.2", &["1.2.3.4, 10.0.0.3"], "1.2.3.4"),
        ("10.0.0.2", &["6.6.6.6, 1.2.3.4"], "1.2.3.4"),
        ("10.0.0.2", &["not-an-ip"], "10.0.0.2"),
        ("10.0.0.2", &["1.2.3.4, garbage"], "10.0.0.2"),
        ("10.0.0.2", &[], "10.0.0.2"),
        ("10.0.0.2", &["10.0.0.7"], "10.0.0.7"),
        ("10.0.0.2", &["2001:db8::1"], "2001:db8::1"),
        // A proxy that adds its own line rather than extending the client's.
        ("10.0.0.2", &["6.6.6.6", "1.2.3.4"], "1.2.3.4"),
        // Garbage left of the real client is never read.
        ("10.0.0.2", &["garbage, 1.2.3.4"], "1.2.3.4"),
        // Ports and brackets.
        ("10.0.0.2", &["1.2.3.4:5678"], "1.2.3.4"),
        ("10.0.0.2", &["[2001:db8::1]:443"], "2001:db8::1"),
        ("10.0.0.2", &["[2001:db8::2]"], "2001:db8::2"),
        // An IPv4-mapped peer (listening on [::]) is the IPv4 address.
        ("::ffff:10.0.0.2", &["1.2.3.4"], "1.2.3.4"),
        ("::ffff:203.0.113.9", &["1.2.3.4"], "203.0.113.9"),
    ];
    for (peer, xff, expected) in cases {
        assert_eq!(
            resolve_client_ip(ip(peer), xff, &trusted),
            ip(expected),
            "{peer} {xff:?}"
        );
    }
    assert_eq!(
        resolve_client_ip(ip("10.0.0.2"), &["1.2.3.4"], &[]),
        ip("10.0.0.2")
    );
}

/// A basic-auth reverse proxy (common in front of self-hosted apps) forwards its own
/// `Authorization: Basic …` header: the session cookie still authenticates.
#[tokio::test]
async fn non_bearer_authorization_is_ignored_in_favour_of_the_cookie() {
    use common::As;
    let app = common::test_app();
    let s = app.session_for(meshuptime_domain::auth::Role::Viewer).await;
    let r = app
        .call_as(
            s.as_(),
            "GET",
            "/api/v1/monitors",
            &[("authorization", "Basic dXNlcjpwYXNzd29yZA==")],
            None,
        )
        .await;
    assert_eq!(r.status, axum::http::StatusCode::OK, "{}", r.text);
    // Without a cookie it is still anonymous.
    app.call_as(
        As::Anonymous,
        "GET",
        "/api/v1/monitors",
        &[("authorization", "Basic dXNlcjpwYXNzd29yZA==")],
        None,
    )
    .await
    .assert_problem(401, "unauthorized");
}
