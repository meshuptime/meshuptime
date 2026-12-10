#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `POST /api/v1/setup`: only the bootstrap token may call it, its failures have their own
//! 401, it shares the enrollment ceremonies' rate limit, and its response is never cached.

mod common;

use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use common::*;
use meshuptime_domain::auth::{Role, Scope};
use meshuptime_storage::StorageError;
use serde_json::{Value, json};
use std::net::SocketAddr;

const SETUP: &str = "/api/v1/setup";

fn body(username: &str) -> Value {
    json!({ "username": username })
}

/// The usernames of every user the node knows.
async fn usernames(app: &TestApp) -> Vec<String> {
    let r = app
        .call_as(As::Bearer(TOKEN), "GET", "/api/v1/users", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["username"].as_str().unwrap().to_string())
        .collect()
}

/// A setup request sent as `who` from the client address `ip`.
async fn setup_from(app: &TestApp, who: As<'_>, ip: &str, username: &str) -> Resp {
    let mut req = request_as(who, "POST", SETUP, &[], Some(body(username)));
    let addr: SocketAddr = format!("{ip}:40000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    app.send(req).await
}

#[tokio::test]
async fn setup_rejects_invalid_or_revoked_bearer_with_bootstrap_invalid() {
    let app = test_app();
    // No credential, a wrong secret, a malformed generated token, a string too short to be one.
    let wrong = "0123456789abcdef0123456789abcdef-wrong-token";
    for who in [
        As::Anonymous,
        As::Bearer(wrong),
        As::Bearer("mub_garbage"),
        As::Bearer("short"),
    ] {
        let r = app
            .call_as(who, "POST", SETUP, &[], Some(body("root")))
            .await;
        r.assert_problem(401, "bootstrap-invalid");
        assert!(r.header("www-authenticate").is_some(), "{who:?}");
    }
    // A revoked bootstrap token answers the same as a wrong one.
    let (id, secret) = app.generated_bootstrap().await;
    app.revoke_bootstrap(id).await;
    let r = app
        .call_as(As::Bearer(&secret), "POST", SETUP, &[], Some(body("root")))
        .await;
    r.assert_problem(401, "bootstrap-invalid");
    // Other routes keep their generic 401.
    for who in [As::Bearer(&secret), As::Bearer(wrong), As::Anonymous] {
        let r = app.call_as(who, "GET", "/api/v1/monitors", &[], None).await;
        r.assert_problem(401, "unauthorized");
    }
    assert!(usernames(&app).await.is_empty(), "nothing was created");
}

#[tokio::test]
async fn setup_reports_a_storage_outage_as_such() {
    let app = test_app();
    app.auth_store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    let r = app
        .call_as(As::Bearer(TOKEN), "POST", SETUP, &[], Some(body("root")))
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text);
    app.auth_store.set_failure(None);
}

#[tokio::test]
async fn setup_refuses_other_principals() {
    let app = test_app();
    // Before anyone has a passkey: a cluster token holding every user scope.
    let cluster = app
        .cluster_token_with(&[Scope::UsersRead, Scope::UsersWrite])
        .await;
    let r = app
        .call_as(As::Bearer(&cluster), "POST", SETUP, &[], Some(body("root")))
        .await;
    r.assert_problem(403, "forbidden");
    // A signed-in administrator and their personal API token.
    let admin = app.session_for(Role::Admin).await;
    let r = app
        .call_as(admin.as_(), "POST", SETUP, &[], Some(body("root")))
        .await;
    r.assert_problem(403, "forbidden");
    let personal = app
        .token_with(Role::Admin, &[Scope::UsersRead, Scope::UsersWrite])
        .await;
    let r = app
        .call_as(
            As::Bearer(&personal),
            "POST",
            SETUP,
            &[],
            Some(body("root")),
        )
        .await;
    r.assert_problem(403, "forbidden");
    assert!(
        !usernames(&app).await.contains(&"root".to_string()),
        "no administrator was created"
    );
}

#[tokio::test]
async fn setup_is_rate_limited() {
    let app = test_app();
    let ip = "203.0.113.7";
    // The enrollment ceremonies' budget: a burst of 5 per address.
    for _ in 0..5 {
        setup_from(&app, As::Anonymous, ip, "root")
            .await
            .assert_problem(401, "bootstrap-invalid");
    }
    let r = setup_from(&app, As::Anonymous, ip, "root").await;
    r.assert_problem(429, "rate-limited");
    assert!(r.header("retry-after").is_some());
    // The limit is checked before the credential: guesses count, and the right token waits too.
    setup_from(&app, As::Bearer(TOKEN), ip, "root")
        .await
        .assert_problem(429, "rate-limited");
    // Another address has its own budget.
    let r = setup_from(&app, As::Bearer(TOKEN), "203.0.113.8", "root").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
}

#[tokio::test]
async fn setup_response_is_no_store() {
    let app = test_app();
    let r = app
        .call_as(
            As::Bearer(TOKEN),
            "POST",
            SETUP,
            &[],
            Some(json!({"username": "root", "display_name": "Root Admin"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let user = &r.body["user"];
    assert_eq!(user["username"], "root");
    assert_eq!(user["role"], "admin");
    assert_eq!(user["status"], "active");
    assert_eq!(user["display_name"], "Root Admin");
    let id = user["id"].as_str().unwrap().to_string();
    assert_eq!(
        r.header("location"),
        Some(format!("/api/v1/users/{id}").as_str())
    );
    let first = r.body["enrollment"]["token"].as_str().unwrap().to_string();
    assert!(first.starts_with("mue_"));
    assert!(r.body["enrollment"]["expires_at"].is_string());
    // Calling again resumes: the same administrator, a fresh link, still never cached.
    let r = app
        .call_as(As::Bearer(TOKEN), "POST", SETUP, &[], Some(body("root")))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(r.body["user"]["id"], id.as_str());
    assert_ne!(r.body["enrollment"]["token"], first.as_str());
    // The fresh link starts the passkey ceremony.
    let start = app
        .call_as(
            As::Anonymous,
            "POST",
            "/api/v1/auth/enrollment/start",
            &[],
            Some(json!({"token": r.body["enrollment"]["token"]})),
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text);
    assert_eq!(start.body["user"]["username"], "root");
}

/// The setup marker covers its route: a keyed `POST /users` whose Idempotency-Key is the
/// username records an operation setup never mistakes for its own.
#[tokio::test]
async fn setup_refuses_a_username_created_by_keyed_post_users() {
    let app = test_app();
    let created = app
        .call_as(
            As::Bearer(TOKEN),
            "POST",
            "/api/v1/users",
            &[("idempotency-key", "root")],
            Some(json!({"username": "root", "role": "admin"})),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    app.call_as(As::Bearer(TOKEN), "POST", SETUP, &[], Some(body("root")))
        .await
        .assert_problem(409, "username-taken");
    // Nothing was re-issued: the headless user's own link still starts the ceremony.
    let start = app
        .call_as(
            As::Anonymous,
            "POST",
            "/api/v1/auth/enrollment/start",
            &[],
            Some(json!({"token": created.body["enrollment"]["token"]})),
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text);
    assert_eq!(usernames(&app).await, ["root"]);
}

#[tokio::test]
async fn setup_answers_setup_complete_and_username_taken() {
    let app = test_app();
    // A passkey-less administrator made headlessly owns its username.
    app.new_enrollment(Role::Admin).await;
    let taken = usernames(&app).await.pop().unwrap();
    app.call_as(As::Bearer(TOKEN), "POST", SETUP, &[], Some(body(&taken)))
        .await
        .assert_problem(409, "username-taken");
    // Once anyone has a passkey, setup is over.
    app.session_for(Role::Viewer).await;
    app.call_as(As::Bearer(TOKEN), "POST", SETUP, &[], Some(body("root")))
        .await
        .assert_problem(409, "setup-complete");
}
