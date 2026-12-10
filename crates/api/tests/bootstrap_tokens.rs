#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Bootstrap tokens through the admin token endpoints: listed as kind `bootstrap`, read, and
//! revoked (never deleted).

mod common;

use axum::http::StatusCode;
use common::*;
use meshuptime_domain::auth::Role;
use meshuptime_storage::UserRepository;
use serde_json::{Value, json};

/// The id of the bootstrap credential the harness seeds for `TOKEN`.
fn seeded_bootstrap_id() -> String {
    meshuptime_auth::token::bootstrap_credential_id(TOKEN).to_string()
}

async fn mint(app: &TestApp, who: As<'_>, name: &str) -> Resp {
    app.call_as(
        who,
        "POST",
        "/api/v1/tokens",
        &[],
        Some(json!({"name": name, "scopes": ["monitors:read"]})),
    )
    .await
}

/// Walks `GET /api/v1/tokens?limit=1` to the end; returns `(kind, id)` of every row.
async fn walk(app: &TestApp, who: As<'_>) -> Vec<(String, String)> {
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let uri = match &cursor {
            Some(c) => format!("/api/v1/tokens?limit=1&cursor={c}"),
            None => "/api/v1/tokens?limit=1".to_string(),
        };
        let page = app.call_as(who, "GET", &uri, &[], None).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
        for t in page.body["items"].as_array().unwrap() {
            seen.push((
                t["kind"].as_str().unwrap().to_string(),
                t["id"].as_str().unwrap().to_string(),
            ));
        }
        match page.body["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
        assert!(seen.len() < 20);
    }
    seen
}

#[tokio::test]
async fn bootstrap_tokens_are_listed_with_kind_bootstrap() {
    let app = test_app();
    let (generated, _) = app.generated_bootstrap().await;
    let admin = app.session_for(Role::Admin).await;
    let cluster = mint(&app, admin.as_(), "ci").await;
    assert_eq!(cluster.status, StatusCode::CREATED, "{}", cluster.text);

    let list = app
        .call_as(
            admin.as_(),
            "GET",
            "/api/v1/tokens?kind=bootstrap",
            &[],
            None,
        )
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    let items = list.body["items"].as_array().unwrap();
    let ids: std::collections::BTreeSet<&str> =
        items.iter().map(|t| t["id"].as_str().unwrap()).collect();
    let generated_id = generated.to_string();
    let seeded = seeded_bootstrap_id();
    assert_eq!(
        ids,
        std::collections::BTreeSet::from([seeded.as_str(), generated_id.as_str()])
    );
    assert!(items.iter().all(|t| t["kind"] == "bootstrap"));
    assert!(items.iter().all(|t| t["user_id"].is_null()));
    assert!(!list.text.contains("secret_hash"));

    // Unfiltered: cluster, then bootstrap (the personal ones would follow).
    let all = app
        .call_as(admin.as_(), "GET", "/api/v1/tokens", &[], None)
        .await;
    let kinds: Vec<&str> = all.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["cluster", "bootstrap", "bootstrap"]);

    let one = app
        .call_as(
            admin.as_(),
            "GET",
            &format!("/api/v1/tokens/{generated}"),
            &[],
            None,
        )
        .await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.text);
    assert_eq!(one.body["kind"], "bootstrap");
}

#[tokio::test]
async fn listing_pages_across_all_kinds_and_skips_revoked_bootstrap_rows() {
    let app = test_app();
    let (a, _) = app.generated_bootstrap().await;
    let (b, _) = app.generated_bootstrap().await;
    app.revoke_bootstrap(a).await;
    let admin = app.session_for(Role::Admin).await;
    let r = mint(&app, admin.as_(), "ci").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let p = app
        .call_as(
            admin.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "p", "scopes": ["monitors:read"]})),
        )
        .await;
    assert_eq!(p.status, StatusCode::CREATED, "{}", p.text);

    let seen = walk(&app, admin.as_()).await;
    let kinds: Vec<&str> = seen.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, ["cluster", "bootstrap", "bootstrap", "personal"]);
    assert!(seen.iter().all(|(_, id)| *id != a.to_string()));
    assert!(seen.iter().any(|(_, id)| *id == b.to_string()));
}

#[tokio::test]
async fn a_page_of_revoked_rows_does_not_end_the_listing() {
    let app = test_app();
    let mut revoked = Vec::new();
    for _ in 0..3 {
        revoked.push(app.generated_bootstrap().await.0);
    }
    for id in revoked {
        app.revoke_bootstrap(id).await;
    }
    let admin = app.session_for(Role::Admin).await;
    let p = app
        .call_as(
            admin.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "p", "scopes": ["monitors:read"]})),
        )
        .await;
    assert_eq!(p.status, StatusCode::CREATED, "{}", p.text);
    // One live bootstrap row (the seeded one) and one personal token, however the revoked rows
    // fall among them.
    let kinds: Vec<String> = walk(&app, admin.as_())
        .await
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(kinds, ["bootstrap", "personal"]);
}

#[tokio::test]
async fn deleting_a_bootstrap_token_revokes_without_deleting() {
    let app = test_app();
    let (id, secret) = app.generated_bootstrap().await;
    let admin = app.session_for(Role::Admin).await;
    let ok = app
        .call_as(As::Bearer(&secret), "GET", "/api/v1/monitors", &[], None)
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);

    let del = app
        .call_as(
            admin.as_(),
            "DELETE",
            &format!("/api/v1/tokens/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);

    // The row is still stored, marked revoked.
    let row = app
        .auth_store
        .get_credential(id)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(row.is_revoked());
    assert!(row.revoked_at.is_some());

    let list = app
        .call_as(
            admin.as_(),
            "GET",
            "/api/v1/tokens?kind=bootstrap",
            &[],
            None,
        )
        .await;
    let listed: Vec<&Value> = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["id"])
        .collect();
    assert!(!listed.contains(&&json!(id.to_string())), "{}", list.text);
    app.call_as(
        admin.as_(),
        "GET",
        &format!("/api/v1/tokens/{id}"),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
    app.call_as(As::Bearer(&secret), "GET", "/api/v1/monitors", &[], None)
        .await
        .assert_problem(401, "unauthorized");

    // Revoking again answers 404, like any token that is gone.
    app.call_as(
        admin.as_(),
        "DELETE",
        &format!("/api/v1/tokens/{id}"),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");

    let audit = app
        .call_as(admin.as_(), "GET", "/api/v1/audit-events", &[], None)
        .await;
    let revoked = audit.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "token.revoked" && e["target"]["id"] == id.to_string().as_str())
        .expect("revocation is audited");
    assert_eq!(revoked["details"]["kind"], "bootstrap");
}

#[tokio::test]
async fn bootstrap_principal_can_revoke_itself() {
    let app = test_app();
    let id = seeded_bootstrap_id();
    let del = app
        .call("DELETE", &format!("/api/v1/tokens/{id}"), &[], None)
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);
    app.call("GET", "/api/v1/monitors", &[], None)
        .await
        .assert_problem(401, "unauthorized");
}

#[tokio::test]
async fn cluster_token_cap_ignores_bootstrap_rows() {
    let app = test_app();
    for _ in 0..3 {
        app.generated_bootstrap().await;
    }
    for n in 0..100 {
        let r = mint(&app, As::Bearer(TOKEN), &format!("t{n}")).await;
        assert_eq!(r.status, StatusCode::CREATED, "{n}: {}", r.text);
    }
    mint(&app, As::Bearer(TOKEN), "too-many")
        .await
        .assert_problem(409, "limit-reached");
}
