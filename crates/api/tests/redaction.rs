#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Credentials never reach logs. Alone in its test binary: tracing caches callsite interest
//! process-wide, so a thread-local capture subscriber can miss events when other tests in the
//! same binary register those callsites first.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use meshuptime_domain::auth::{Role, Scope};
use meshuptime_storage::StorageError;

#[tokio::test]
async fn credentials_never_reach_logs() {
    let captured = Captured::default();
    let sink = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || sink.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let app = test_app();
    let token = app.token_with(Role::Editor, &[Scope::MonitorsRead]).await;
    let s = app.session_for(Role::Editor).await;
    app.call_as(As::Bearer(&token), "GET", "/api/v1/monitors", &[], None)
        .await;
    app.call_as(s.as_(), "POST", "/api/v1/monitors", &[], Some(monitor("r")))
        .await;
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.is_empty());
    // The bootstrap token, right and wrong, and a storage outage on an authenticated request.
    let wrong = "Bearer guessed-token-guessed-token-guessed";
    for auth in [format!("Bearer {TOKEN}"), wrong.to_string()] {
        let r = app
            .send(
                Request::get("/api/v1/monitors")
                    .header("authorization", &auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert!(r.status == StatusCode::OK || r.status == StatusCode::UNAUTHORIZED);
    }
    // Admin flows that mint, use and revoke credentials over HTTP.
    let admin = app.session_for(Role::Admin).await;
    let created = app
        .call_as(
            admin.as_(),
            "POST",
            "/api/v1/users",
            &[],
            Some(serde_json::json!({"username": "redacted", "role": "viewer"})),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let enrollment = created.body["enrollment"]["token"]
        .as_str()
        .unwrap()
        .to_string();
    let user = created.body["user"]["id"].as_str().unwrap().to_string();
    let reissued = app
        .call_as(
            admin.as_(),
            "POST",
            &format!("/api/v1/users/{user}/enrollments"),
            &[],
            None,
        )
        .await;
    let reissued = reissued.body["token"].as_str().unwrap().to_string();
    for t in [&enrollment, &reissued] {
        app.post_from(
            "198.51.100.9",
            "/api/v1/auth/enrollment/start",
            serde_json::json!({"token": t}),
        )
        .await;
    }
    let minted = app
        .call_as(
            s.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(serde_json::json!({"name": "redaction", "scopes": ["monitors:read"]})),
        )
        .await;
    let minted_token = minted.body["token"].as_str().unwrap().to_string();
    let minted_id = minted.body["id"].as_str().unwrap().to_string();
    app.call_as(
        admin.as_(),
        "DELETE",
        &format!("/api/v1/tokens/{minted_id}"),
        &[],
        None,
    )
    .await;
    app.call_as(
        As::Bearer(&minted_token),
        "GET",
        "/api/v1/monitors",
        &[],
        None,
    )
    .await;
    app.call_as(
        As::Session {
            cookie: &admin.cookie,
            csrf: Some("wrong-csrf-token"),
        },
        "POST",
        "/api/v1/monitors",
        &[],
        Some(monitor("csrf")),
    )
    .await;
    app.store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    app.call("GET", "/api/v1/monitors", &[], None).await;
    app.store.set_failure(None);
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(
        !logs.contains(TOKEN),
        "the bootstrap token appeared in logs"
    );
    assert!(
        !logs.contains("guessed-token"),
        "a presented token appeared in logs"
    );
    let session_token = s.cookie.split_once('=').unwrap().1;
    let admin_session = admin.cookie.split_once('=').unwrap().1;
    for secret in [
        token.as_str(),
        session_token,
        s.csrf.as_str(),
        admin_session,
        admin.csrf.as_str(),
        enrollment.as_str(),
        reissued.as_str(),
        minted_token.as_str(),
    ] {
        assert!(!logs.contains(secret), "a credential appeared in logs");
    }
}
