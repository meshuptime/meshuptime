#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The signed-in user's own passkeys, API tokens and sessions. Session-only.

mod common;

use axum::http::StatusCode;
use common::*;
use meshuptime_domain::auth::{Role, Scope};
use meshuptime_testkit::VirtualAuthenticator;
use serde_json::json;

#[tokio::test]
async fn create_list_use_and_revoke_token() {
    let app = test_app();
    let s = app.session_for(Role::Editor).await;
    let r = app
        .call_as(
            s.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "ci", "scopes": ["monitors:read", "monitors:write"], "expires_in_days": 30})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let token = r.body["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("mut_"));
    assert_eq!(r.body["kind"], "personal");
    assert_eq!(r.body["scopes"], json!(["monitors:read", "monitors:write"]));
    assert!(r.body["expires_at"].is_string());
    let id = r.body["id"].as_str().unwrap().to_string();

    let used = app
        .call_as(
            As::Bearer(&token),
            "POST",
            "/api/v1/monitors",
            &[],
            Some(monitor("by-token")),
        )
        .await;
    assert_eq!(used.status, StatusCode::CREATED, "{}", used.text);

    let list = app
        .call_as(s.as_(), "GET", "/api/v1/account/tokens", &[], None)
        .await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.body["items"].as_array().unwrap().len(), 1);
    assert!(!list.text.contains(&token), "the secret is shown only once");
    assert_eq!(list.body["items"][0]["expired"], false);

    let del = app
        .call_as(
            s.as_(),
            "DELETE",
            &format!("/api/v1/account/tokens/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);
    let after = app
        .call_as(As::Bearer(&token), "GET", "/api/v1/monitors", &[], None)
        .await;
    after.assert_problem(401, "unauthorized");
    let again = app
        .call_as(
            s.as_(),
            "DELETE",
            &format!("/api/v1/account/tokens/{id}"),
            &[],
            None,
        )
        .await;
    again.assert_problem(404, "not-found");
}

#[tokio::test]
async fn token_creation_requires_session() {
    let app = test_app();
    let token = app.token_with(Role::Admin, &[Scope::MonitorsRead]).await;
    let body = json!({"name": "x", "scopes": ["monitors:read"]});
    for who in [As::Bearer(&token), As::Bearer(TOKEN)] {
        let r = app
            .call_as(
                who,
                "POST",
                "/api/v1/account/tokens",
                &[],
                Some(body.clone()),
            )
            .await;
        r.assert_problem(403, "session-required");
        let r = app
            .call_as(who, "GET", "/api/v1/account/passkeys", &[], None)
            .await;
        r.assert_problem(403, "session-required");
    }
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/account/tokens", &[], None)
        .await;
    r.assert_problem(401, "unauthorized");
}

#[tokio::test]
async fn scopes_beyond_role_are_forbidden_and_unknown_scopes_invalid() {
    let app = test_app();
    let s = app.session_for(Role::Viewer).await;
    let r = app
        .call_as(
            s.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "x", "scopes": ["monitors:write"]})),
        )
        .await;
    r.assert_problem(403, "forbidden");
    let r = app
        .call_as(
            s.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "x", "scopes": ["monitors:delete"]})),
        )
        .await;
    assert_eq!(r.status.as_u16(), 422, "{}", r.text);
    let r = app
        .call_as(
            s.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "x", "scopes": ["monitors:read"], "expires_in_days": 0})),
        )
        .await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "expires_in_days");
}

#[tokio::test]
async fn add_second_passkey_and_remove_first() {
    let app = test_app();
    let (s, _) = app.session_with_authenticator(Role::Editor).await;
    let start = app
        .call_as(
            s.as_(),
            "POST",
            "/api/v1/account/passkeys/register/start",
            &[],
            None,
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text);
    let mut phone = VirtualAuthenticator::new();
    let credential = phone.register(&start.body["options"], ORIGIN).unwrap();
    let finish = app
        .call_as(
            s.as_(),
            "POST",
            "/api/v1/account/passkeys/register/finish",
            &[],
            Some(json!({"ceremony_id": start.body["ceremony_id"], "credential": credential, "name": "phone"})),
        )
        .await;
    assert_eq!(finish.status, StatusCode::CREATED, "{}", finish.text);
    assert_eq!(finish.body["name"], "phone");
    let list = app
        .call_as(s.as_(), "GET", "/api/v1/account/passkeys", &[], None)
        .await;
    let items = list.body["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2);
    let first = items.iter().find(|p| p["name"] == "key").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let del = app
        .call_as(
            s.as_(),
            "DELETE",
            &format!("/api/v1/account/passkeys/{first}"),
            &[],
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);
    let again = app.sign_in_again(&mut phone).await;
    assert_eq!(again.user_id, s.user_id, "the remaining passkey signs in");
}

#[tokio::test]
async fn cannot_remove_last_passkey() {
    let app = test_app();
    let s = app.session_for(Role::Editor).await;
    let list = app
        .call_as(s.as_(), "GET", "/api/v1/account/passkeys", &[], None)
        .await;
    let id = list.body["items"][0]["id"].as_str().unwrap().to_string();
    let r = app
        .call_as(
            s.as_(),
            "DELETE",
            &format!("/api/v1/account/passkeys/{id}"),
            &[],
            None,
        )
        .await;
    r.assert_problem(409, "last-passkey");
}

#[tokio::test]
async fn sign_out_everywhere_invalidates_other_sessions() {
    let app = test_app();
    let (first, mut va) = app.session_with_authenticator(Role::Viewer).await;
    let second = app.sign_in_again(&mut va).await;
    let r = app
        .call_as(
            second.as_(),
            "POST",
            "/api/v1/account/sessions/revoke",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert!(r.header("set-cookie").unwrap().contains("Max-Age=0"));
    for s in [&first, &second] {
        let r = app
            .call_as(s.as_(), "GET", "/api/v1/auth/session", &[], None)
            .await;
        r.assert_problem(401, "unauthorized");
    }
}

#[tokio::test]
async fn csrf_required_on_account_mutations() {
    let app = test_app();
    let s = app.session_for(Role::Editor).await;
    let no_csrf = As::Session {
        cookie: &s.cookie,
        csrf: None,
    };
    for (method, uri, body) in [
        (
            "POST",
            "/api/v1/account/tokens",
            Some(json!({"name": "x", "scopes": ["monitors:read"]})),
        ),
        ("POST", "/api/v1/account/passkeys/register/start", None),
        ("POST", "/api/v1/account/sessions/revoke", None),
    ] {
        let r = app.call_as(no_csrf, method, uri, &[], body).await;
        r.assert_problem(403, "csrf-failed");
    }
}
