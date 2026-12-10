#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The sign-in surface over HTTP: auth config, passkey sign-in and enrollment with a software
//! authenticator, the session cookie and CSRF token, the session endpoint and logout.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use meshuptime_domain::auth::{Role, Scope};
use meshuptime_testkit::VirtualAuthenticator;
use serde_json::{Value, json};

const IP: &str = "198.51.100.7";

async fn enroll(app: &TestApp, role: Role) -> (Resp, VirtualAuthenticator) {
    let (_, token) = app.new_enrollment(role).await;
    let start = app
        .post_from(IP, "/api/v1/auth/enrollment/start", json!({"token": token}))
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text);
    let mut va = VirtualAuthenticator::new();
    let credential = va.register(&start.body["options"], ORIGIN).unwrap();
    let finish = app
        .post_from(
            IP,
            "/api/v1/auth/enrollment/finish",
            json!({"ceremony_id": start.body["ceremony_id"], "credential": credential, "passkey_name": "MacBook"}),
        )
        .await;
    (finish, va)
}

async fn sign_in(app: &TestApp, va: &mut VirtualAuthenticator) -> Resp {
    let start = app
        .post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text);
    let assertion = va.authenticate(&start.body["options"], ORIGIN).unwrap();
    app.post_from(
        IP,
        "/api/v1/auth/passkey/login/finish",
        json!({"ceremony_id": start.body["ceremony_id"], "credential": assertion}),
    )
    .await
}

fn cookie_of(r: &Resp) -> String {
    let set = r.header("set-cookie").expect("Set-Cookie");
    set.split(';').next().unwrap().to_string()
}

#[tokio::test]
async fn full_journey_enroll_sign_in_and_use_cookie() {
    let app = test_app();
    let (finish, _) = enroll(&app, Role::Editor).await;
    assert_eq!(finish.status, StatusCode::CREATED, "{}", finish.text);
    let set = finish.header("set-cookie").unwrap().to_string();
    let re = regex_lite(
        &set,
        "__Host-meshuptime-session=mus_",
        "; Path=/; HttpOnly; SameSite=Lax; Secure; Max-Age=604800",
    );
    assert!(re, "{set}");
    assert_eq!(finish.header("cache-control"), Some("no-store"));
    assert_eq!(finish.body["via"], "session");
    assert_eq!(finish.body["principal"]["user"]["role"], "editor");
    let csrf = finish.body["csrf_token"].as_str().unwrap().to_string();
    assert_eq!(csrf.len(), 43);

    let cookie = cookie_of(&finish);
    let s = As::Session {
        cookie: &cookie,
        csrf: Some(&csrf),
    };
    let me = app
        .call_as(s, "GET", "/api/v1/auth/session", &[], None)
        .await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.text);
    assert_eq!(me.body["csrf_token"], csrf);
    assert!(
        me.body["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("monitors:write"))
    );
    let created = app
        .call_as(s, "POST", "/api/v1/monitors", &[], Some(monitor("cookie")))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let out = app
        .call_as(s, "POST", "/api/v1/auth/logout", &[], None)
        .await;
    assert_eq!(out.status, StatusCode::NO_CONTENT, "{}", out.text);
    let cleared = out.header("set-cookie").unwrap();
    assert!(
        cleared.starts_with("__Host-meshuptime-session=;") && cleared.contains("Max-Age=0"),
        "{cleared}"
    );
    let after = app
        .call_as(s, "GET", "/api/v1/auth/session", &[], None)
        .await;
    after.assert_problem(401, "unauthorized");
}

/// `prefix…suffix` with a token in between of the documented shape.
fn regex_lite(set: &str, prefix: &str, suffix: &str) -> bool {
    let Some(rest) = set.strip_prefix(prefix) else {
        return false;
    };
    let Some(token) = rest.strip_suffix(suffix) else {
        return false;
    };
    let b = token.as_bytes();
    b.len() == 76
        && b[32] == b'_'
        && token[..32]
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && token[33..]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

#[tokio::test]
async fn sign_in_with_existing_passkey() {
    let app = test_app();
    let (finish, mut va) = enroll(&app, Role::Viewer).await;
    assert_eq!(finish.status, StatusCode::CREATED);
    let r = sign_in(&app, &mut va).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["principal"]["user"]["role"], "viewer");
    assert!(
        r.header("set-cookie")
            .unwrap()
            .starts_with("__Host-meshuptime-session=mus_")
    );
}

#[tokio::test]
async fn login_failures_are_uniform_401() {
    let app = test_app();
    let (_, mut va) = enroll(&app, Role::Viewer).await;
    va.tamper_next_signature();
    let r = sign_in(&app, &mut va).await;
    r.assert_problem(401, "sign-in-failed");
    assert!(r.body.get("detail").is_none(), "{}", r.text);
    assert!(r.header("set-cookie").is_none());
    let start = app
        .post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
        .await;
    let r = app
        .post_from(
            IP,
            "/api/v1/auth/passkey/login/finish",
            json!({"ceremony_id": start.body["ceremony_id"], "credential": {"id": "nope"}}),
        )
        .await;
    r.assert_problem(401, "sign-in-failed");
}

#[tokio::test]
async fn unknown_ceremony_is_400_ceremony_expired() {
    let app = test_app();
    let (_, mut va) = enroll(&app, Role::Viewer).await;
    let start = app
        .post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
        .await;
    let assertion = va.authenticate(&start.body["options"], ORIGIN).unwrap();
    let r = app
        .post_from(
            IP,
            "/api/v1/auth/passkey/login/finish",
            json!({"ceremony_id": "started-on-another-node", "credential": assertion}),
        )
        .await;
    r.assert_problem(400, "ceremony-expired");
    assert!(r.body["detail"].as_str().unwrap().contains("start again"));
}

#[tokio::test]
async fn enrollment_errors() {
    let app = test_app();
    let r = app
        .post_from(
            IP,
            "/api/v1/auth/enrollment/start",
            json!({"token": "mue_nope"}),
        )
        .await;
    r.assert_problem(400, "enrollment-invalid");
    let (_, token) = app.new_enrollment(Role::Viewer).await;
    let start = app
        .post_from(IP, "/api/v1/auth/enrollment/start", json!({"token": token}))
        .await;
    assert!(
        start.body["user"]["username"]
            .as_str()
            .unwrap()
            .starts_with("user")
    );
    let mut va = VirtualAuthenticator::new();
    let credential = va.register(&start.body["options"], ORIGIN).unwrap();
    let r = app
        .post_from(
            IP,
            "/api/v1/auth/enrollment/finish",
            json!({"ceremony_id": start.body["ceremony_id"], "credential": credential, "passkey_name": ""}),
        )
        .await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "passkey_name");
}

#[tokio::test]
async fn stale_cookie_is_anonymous_on_public_routes() {
    let app = test_app();
    let r = app
        .send(
            Request::get("/api/v1/auth/config")
                .header("cookie", format!("{}=mus_junk", app.cookie_name))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

#[tokio::test]
async fn auth_config_reports_setup_required_until_a_passkey_exists() {
    let app = test_app();
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/auth/config", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["setup_required"], true);
    assert_eq!(r.body["passkeys"]["enabled"], true);
    assert_eq!(r.body["passkeys"]["rp_id"], "localhost");
    assert_eq!(r.body["session_cookie"], "__Host-meshuptime-session");
    // An administrator without a passkey keeps setup open (mid-setup, or made headlessly).
    app.new_enrollment(Role::Admin).await;
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/auth/config", &[], None)
        .await;
    assert_eq!(r.body["setup_required"], true);
    // Any passkey, whatever its owner's role, closes it.
    app.session_for(Role::Viewer).await;
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/auth/config", &[], None)
        .await;
    assert_eq!(r.body["setup_required"], false);
}

#[tokio::test]
async fn passkeys_not_configured_returns_503() {
    let app = test_app_with(AppOptions {
        passkeys: false,
        ..AppOptions::default()
    });
    let r = app
        .post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
        .await;
    r.assert_problem(503, "passkeys-not-configured");
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/auth/config", &[], None)
        .await;
    assert_eq!(r.body["passkeys"]["enabled"], false);
    assert_eq!(r.body["passkeys"]["rp_id"], Value::Null);
}

#[tokio::test]
async fn login_rate_limited_per_ip() {
    let app = test_app();
    for i in 0..10 {
        let r = app
            .post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
            .await;
        assert_eq!(r.status, StatusCode::OK, "request {i}: {}", r.text);
    }
    let r = app
        .post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
        .await;
    r.assert_problem(429, "rate-limited");
    let wait: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=10).contains(&wait), "{wait}");
    let other = app
        .post_from(
            "203.0.113.50",
            "/api/v1/auth/passkey/login/start",
            json!({}),
        )
        .await;
    assert_eq!(
        other.status,
        StatusCode::OK,
        "another address is unaffected"
    );
}

#[tokio::test]
async fn dev_cookie_without_secure() {
    let app = test_app_with(AppOptions {
        cookie_secure: false,
        ..AppOptions::default()
    });
    let (finish, _) = enroll(&app, Role::Viewer).await;
    let set = finish.header("set-cookie").unwrap();
    assert!(set.starts_with("meshuptime-session=mus_"), "{set}");
    assert!(!set.contains("Secure"), "{set}");
}

#[tokio::test]
async fn finish_requires_json_content_type() {
    let app = test_app();
    let r = app
        .send(
            Request::post("/api/v1/auth/passkey/login/finish")
                .header("content-type", "text/plain")
                .body(Body::from("ceremony_id=x"))
                .unwrap(),
        )
        .await;
    r.assert_problem(415, "unsupported-media-type");
}

#[tokio::test]
async fn session_endpoint_describes_tokens_and_bootstrap() {
    let app = test_app();
    let token = app
        .token_with(Role::Editor, &[Scope::MonitorsRead, Scope::MonitorsWrite])
        .await;
    let r = app
        .call_as(As::Bearer(&token), "GET", "/api/v1/auth/session", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["via"], "api_token");
    assert_eq!(
        r.body["permissions"],
        json!(["monitors:read", "monitors:write"])
    );
    assert!(r.body.get("csrf_token").is_none_or(Value::is_null));
    let r = app
        .call_as(As::Bearer(TOKEN), "GET", "/api/v1/auth/session", &[], None)
        .await;
    assert_eq!(r.body["via"], "bootstrap_token");
    assert_eq!(r.body["principal"]["kind"], "bootstrap");
    let r = app
        .call_as(As::Bearer(&token), "POST", "/api/v1/auth/logout", &[], None)
        .await;
    r.assert_problem(403, "session-required");
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/auth/session", &[], None)
        .await;
    r.assert_problem(401, "unauthorized");
}

#[tokio::test]
async fn session_endpoint_reports_bootstrap_credential_id() {
    let app = test_app();
    let session = |bearer: &str| {
        let bearer = bearer.to_string();
        let app = &app;
        async move {
            app.call_as(
                As::Bearer(&bearer),
                "GET",
                "/api/v1/auth/session",
                &[],
                None,
            )
            .await
        }
    };
    // The operator's file token: stored under the id derived from it.
    let r = session(TOKEN).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["principal"]["kind"], "bootstrap");
    assert!(r.body["principal"]["user"].is_null());
    assert_eq!(r.body["via"], "bootstrap_token");
    assert_eq!(
        r.body["credential_id"],
        meshuptime_auth::token::bootstrap_credential_id(TOKEN)
            .as_uuid()
            .to_string()
    );
    assert!(r.body.get("expires_at").is_none_or(Value::is_null));
    // A generated token reports its own id, so automation can find the token to delete.
    let (id, generated) = app.generated_bootstrap().await;
    let r = session(&generated).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["principal"]["kind"], "bootstrap");
    assert_eq!(r.body["credential_id"], id.as_uuid().to_string());
    assert_eq!(
        r.body["permissions"].as_array().unwrap().len(),
        Scope::ALL.len()
    );
    // Revoked, it stops authenticating; garbage never authenticates.
    app.revoke_bootstrap(id).await;
    session(&generated)
        .await
        .assert_problem(401, "unauthorized");
    for garbage in ["short", &generated[..60], &"x".repeat(64)] {
        session(garbage).await.assert_problem(401, "unauthorized");
    }
    assert_eq!(session(TOKEN).await.status, StatusCode::OK);
}

/// The harness keeps identity apart from data, so the outage tests reach their handlers: with
/// the data store down the bootstrap caller still authenticates and the handler answers 503;
/// with the identity store down authentication itself answers 503.
#[tokio::test]
async fn a_data_store_outage_spares_authentication() {
    let app = test_app();
    app.store
        .set_failure(Some(meshuptime_storage::StorageError::Unavailable(
            "down".into(),
        )));
    let r = app.call("GET", "/api/v1/auth/session", &[], None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["principal"]["kind"], "bootstrap");
    app.call("GET", "/api/v1/monitors", &[], None)
        .await
        .assert_problem(503, "storage-unavailable");
    app.store.set_failure(None);
    app.auth_store
        .set_failure(Some(meshuptime_storage::StorageError::Unavailable(
            "down".into(),
        )));
    app.call("GET", "/api/v1/auth/session", &[], None)
        .await
        .assert_problem(503, "storage-unavailable");
    app.auth_store.set_failure(None);
    assert_eq!(
        app.call("GET", "/api/v1/monitors", &[], None).await.status,
        StatusCode::OK
    );
}

/// Behind a trusted proxy that adds its own `X-Forwarded-For` line, the limit keys on the
/// proxy's line, not on whatever the client sent.
#[tokio::test]
async fn rate_limit_keys_on_the_proxys_forwarded_for_line() {
    let app = test_app_with(AppOptions {
        trusted_proxies: vec!["10.0.0.0/8".parse().unwrap()],
        ..AppOptions::default()
    });
    let mut limited = 0;
    for n in 0..30 {
        let mut req = axum::http::Request::post("/api/v1/auth/passkey/login/start")
            .header("x-forwarded-for", format!("6.6.{}.{}", n / 250, n % 250))
            .header("x-forwarded-for", "198.51.100.77")
            .body(axum::body::Body::empty())
            .unwrap();
        let proxy: std::net::SocketAddr = "10.0.0.2:40000".parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(proxy));
        if app.send(req).await.status == StatusCode::TOO_MANY_REQUESTS {
            limited += 1;
        }
    }
    assert!(
        limited > 0,
        "a client rotating its own X-Forwarded-For line was never limited"
    );
}

#[tokio::test]
async fn ipv6_clients_share_a_bucket_per_64() {
    let app = test_app();
    let mut statuses = Vec::new();
    for n in 1..=11u16 {
        // One subscriber's /64: every address differs.
        let ip = format!("2001:db8:1:2::{n:x}");
        statuses.push(
            app.post_from_v6(&ip, "/api/v1/auth/passkey/login/start")
                .await
                .status,
        );
    }
    assert_eq!(
        statuses.last(),
        Some(&StatusCode::TOO_MANY_REQUESTS),
        "{statuses:?}"
    );
    let other = app
        .post_from_v6("2001:db8:1:3::1", "/api/v1/auth/passkey/login/start")
        .await;
    assert_eq!(other.status, StatusCode::OK, "another /64 is unaffected");
}

#[tokio::test]
async fn sign_in_start_and_finish_have_separate_buckets() {
    let app = test_app();
    for _ in 0..10 {
        app.post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
            .await;
    }
    app.post_from(IP, "/api/v1/auth/passkey/login/start", json!({}))
        .await
        .assert_problem(429, "rate-limited");
    let finish = app
        .post_from(
            IP,
            "/api/v1/auth/passkey/login/finish",
            json!({"ceremony_id": "unknown", "credential": {}}),
        )
        .await;
    finish.assert_problem(400, "ceremony-expired");
}
