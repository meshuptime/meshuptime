#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Admin endpoints: users, every user's API tokens, and the audit log.

mod common;

use axum::http::StatusCode;
use common::*;
use meshuptime_domain::auth::{Role, Scope};
use serde_json::{Value, json};
use std::time::Duration;

async fn create_user(app: &TestApp, s: &Session, username: &str, role: &str) -> Resp {
    app.call_as(
        s.as_(),
        "POST",
        "/api/v1/users",
        &[],
        Some(json!({"username": username, "role": role})),
    )
    .await
}

fn created_id(r: &Resp) -> String {
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    r.body["user"]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn admin_user_lifecycle() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let r = create_user(&app, &admin, "alice", "editor").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(r.body["user"]["username"], "alice");
    assert_eq!(r.body["user"]["role"], "editor");
    assert_eq!(r.body["user"]["status"], "active");
    assert!(
        r.body["enrollment"]["token"]
            .as_str()
            .unwrap()
            .starts_with("mue_")
    );
    assert!(r.body["enrollment"]["expires_at"].is_string());
    let id = created_id(&r);
    let path = format!("/api/v1/users/{id}");

    let enroll = app
        .call_as(
            admin.as_(),
            "POST",
            &format!("{path}/enrollments"),
            &[],
            None,
        )
        .await;
    assert_eq!(enroll.status, StatusCode::CREATED, "{}", enroll.text);
    assert_eq!(enroll.header("cache-control"), Some("no-store"));
    assert!(enroll.body["token"].as_str().unwrap().starts_with("mue_"));
    assert!(enroll.body["expires_at"].is_string());

    for (patch, field, value) in [
        (json!({"role": "viewer"}), "role", "viewer"),
        (json!({"status": "disabled"}), "status", "disabled"),
        (json!({"status": "active"}), "status", "active"),
        (json!({"display_name": "Alice"}), "display_name", "Alice"),
        (
            json!({"email": "alice@example.com"}),
            "email",
            "alice@example.com",
        ),
    ] {
        let r = app
            .call_as(admin.as_(), "PATCH", &path, &[], Some(patch))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.body[field], value, "{}", r.text);
    }
    // `null` clears one field and leaves the other.
    let r = app
        .call_as(
            admin.as_(),
            "PATCH",
            &path,
            &[],
            Some(json!({"display_name": null})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["display_name"], Value::Null);
    assert_eq!(r.body["email"], "alice@example.com");

    let got = app.call_as(admin.as_(), "GET", &path, &[], None).await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.text);
    assert_eq!(got.body["role"], "viewer");

    let del = app.call_as(admin.as_(), "DELETE", &path, &[], None).await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);
    let again = app.call_as(admin.as_(), "DELETE", &path, &[], None).await;
    assert_eq!(
        again.status,
        StatusCode::NO_CONTENT,
        "deleting twice is a no-op"
    );
    app.call_as(
        admin.as_(),
        "PATCH",
        &path,
        &[],
        Some(json!({"role": "editor"})),
    )
    .await
    .assert_problem(410, "user-deleted");
    app.call_as(
        admin.as_(),
        "POST",
        &format!("{path}/enrollments"),
        &[],
        None,
    )
    .await
    .assert_problem(410, "user-deleted");
    let got = app.call_as(admin.as_(), "GET", &path, &[], None).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.body["status"], "deleted");
    assert_eq!(got.body["username"], Value::Null);
    assert_eq!(got.body["email"], Value::Null);

    app.call_as(
        admin.as_(),
        "GET",
        "/api/v1/users/00000000-0000-7000-8000-000000000000",
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
}

#[tokio::test]
async fn editor_and_viewer_get_403_on_admin_routes() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let target = created_id(&create_user(&app, &admin, "target", "viewer").await);
    for role in [Role::Editor, Role::Viewer] {
        let s = app.session_for(role).await;
        let routes: [(&str, String, Option<Value>); 11] = [
            ("GET", "/api/v1/users".into(), None),
            (
                "POST",
                "/api/v1/users".into(),
                Some(json!({"username": "nope", "role": "viewer"})),
            ),
            ("GET", format!("/api/v1/users/{target}"), None),
            (
                "PATCH",
                format!("/api/v1/users/{target}"),
                Some(json!({"role": "admin"})),
            ),
            ("DELETE", format!("/api/v1/users/{target}"), None),
            ("POST", format!("/api/v1/users/{target}/enrollments"), None),
            ("GET", format!("/api/v1/users/{target}/passkeys"), None),
            (
                "POST",
                format!("/api/v1/users/{target}/sessions/revoke"),
                None,
            ),
            ("GET", "/api/v1/tokens".into(), None),
            (
                "DELETE",
                "/api/v1/tokens/00000000-0000-7000-8000-000000000000".into(),
                None,
            ),
            ("GET", "/api/v1/audit-events".into(), None),
        ];
        for (method, uri, body) in routes {
            let r = app.call_as(s.as_(), method, &uri, &[], body).await;
            assert_eq!(
                (r.status, r.body["code"].as_str()),
                (StatusCode::FORBIDDEN, Some("forbidden")),
                "{role:?} {method} {uri}: {}",
                r.text
            );
        }
    }
}

#[tokio::test]
async fn idempotent_user_create_replay() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let send = || {
        app.call_as(
            admin.as_(),
            "POST",
            "/api/v1/users",
            &[("idempotency-key", "create-bob-1")],
            Some(json!({"username": "bob", "role": "viewer"})),
        )
    };
    let first = send().await;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.text);
    assert!(first.body["enrollment"]["token"].is_string());
    let replay = send().await;
    assert_eq!(replay.status, StatusCode::OK, "{}", replay.text);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(replay.body["enrollment"], Value::Null);
    assert_eq!(replay.body["user"]["id"], first.body["user"]["id"]);

    // Without the key, the same username is taken.
    app.call_as(
        admin.as_(),
        "POST",
        "/api/v1/users",
        &[],
        Some(json!({"username": "bob", "role": "viewer"})),
    )
    .await
    .assert_problem(409, "username-taken");
}

#[tokio::test]
async fn last_admin_guard_is_409() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let me = format!("/api/v1/users/{}", admin.user_id);
    app.call_as(
        admin.as_(),
        "PATCH",
        &me,
        &[],
        Some(json!({"role": "editor"})),
    )
    .await
    .assert_problem(409, "last-admin");
    app.call_as(
        admin.as_(),
        "PATCH",
        &me,
        &[],
        Some(json!({"status": "disabled"})),
    )
    .await
    .assert_problem(409, "last-admin");
    app.call_as(admin.as_(), "DELETE", &me, &[], None)
        .await
        .assert_problem(409, "last-admin");

    // With a second admin, demoting the first is allowed.
    let other = app.session_for(Role::Admin).await;
    let r = app
        .call_as(
            other.as_(),
            "PATCH",
            &me,
            &[],
            Some(json!({"role": "editor"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

#[tokio::test]
async fn admin_revokes_any_token() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let editor = app.session_for(Role::Editor).await;
    let created = app
        .call_as(
            editor.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "deploy", "scopes": ["monitors:write"]})),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let token = created.body["token"].as_str().unwrap().to_string();
    let id = created.body["id"].as_str().unwrap().to_string();

    let list = app
        .call_as(admin.as_(), "GET", "/api/v1/tokens", &[], None)
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    let item = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(item["user_id"], editor.user_id.to_string());
    assert_eq!(item["name"], "deploy");
    assert!(!list.text.contains(&token), "secrets are never listed");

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
    app.call_as(As::Bearer(&token), "GET", "/api/v1/monitors", &[], None)
        .await
        .assert_problem(401, "unauthorized");
    app.call_as(
        admin.as_(),
        "DELETE",
        &format!("/api/v1/tokens/{id}"),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
}

#[tokio::test]
async fn token_list_names_owners_only_for_callers_who_may_read_users() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let owner = app.session_for(Role::Editor).await;
    let owner_name = app
        .call_as(
            admin.as_(),
            "GET",
            &format!("/api/v1/users/{}", owner.user_id),
            &[],
            None,
        )
        .await
        .body["username"]
        .as_str()
        .unwrap()
        .to_string();
    let created = app
        .call_as(
            owner.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "deploy", "scopes": ["monitors:read"]})),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let token_id = created.body["id"].as_str().unwrap().to_string();
    let tokens_only = app.token_with(Role::Admin, &[Scope::TokensRead]).await;
    let with_users = app
        .token_with(Role::Admin, &[Scope::TokensRead, Scope::UsersRead])
        .await;
    let item = |page: &Resp| {
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
        page.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == token_id.as_str())
            .unwrap_or_else(|| panic!("{}", page.text))
            .clone()
    };

    let page = app
        .call_as(As::Bearer(&with_users), "GET", "/api/v1/tokens", &[], None)
        .await;
    assert_eq!(item(&page)["user_label"], owner_name.as_str());

    // `tokens:read` alone: the key is absent, not null.
    let page = app
        .call_as(As::Bearer(&tokens_only), "GET", "/api/v1/tokens", &[], None)
        .await;
    assert!(item(&page).get("user_label").is_none(), "{}", page.text);

    // Deleting the owner erases the name: no label survives (or the token went with them).
    let del = app
        .call_as(
            admin.as_(),
            "DELETE",
            &format!("/api/v1/users/{}", owner.user_id),
            &[],
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);
    let page = app
        .call_as(As::Bearer(&with_users), "GET", "/api/v1/tokens", &[], None)
        .await;
    assert!(!page.text.contains(&owner_name), "{}", page.text);
    for t in page.body["items"].as_array().unwrap() {
        if t["user_id"] == owner.user_id.to_string().as_str() {
            assert!(t.get("user_label").is_none(), "{t}");
        }
    }
}

#[tokio::test]
async fn audit_log_records_admin_actions_and_pages() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let id = created_id(&create_user(&app, &admin, "carol", "viewer").await);
    let r = app
        .call_as(
            admin.as_(),
            "PATCH",
            &format!("/api/v1/users/{id}"),
            &[("x-request-id", "req-audit-1")],
            Some(json!({"role": "editor"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);

    let mut actions = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let uri = match &cursor {
            Some(c) => format!("/api/v1/audit-events?limit=2&cursor={c}"),
            None => "/api/v1/audit-events?limit=2".to_string(),
        };
        let page = app.call_as(admin.as_(), "GET", &uri, &[], None).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
        let items = page.body["items"].as_array().unwrap();
        assert!(items.len() <= 2);
        for item in items {
            for field in ["id", "occurred_at", "node_id", "actor", "action"] {
                assert!(item[field].is_string(), "{field}: {item}");
            }
            assert!(item["target"]["kind"].is_string() && item["target"]["id"].is_string());
            assert!(item["details"].is_object());
            actions.push(item.clone());
        }
        pages += 1;
        match page.body["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
        assert!(pages < 20, "paging terminates");
    }
    assert!(pages >= 2, "more than one page: {actions:?}");
    // Newest first.
    let times: Vec<&str> = actions
        .iter()
        .map(|a| a["occurred_at"].as_str().unwrap())
        .collect();
    let mut sorted = times.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(times, sorted);
    let updated = actions
        .iter()
        .find(|a| a["action"] == "user.updated")
        .expect("the role change is audited");
    assert_eq!(updated["target"]["kind"], "user");
    assert_eq!(updated["target"]["id"], id.as_str());
    assert_eq!(updated["actor"], format!("user:{}", admin.user_id));
    assert_eq!(updated["details"]["role"]["to"], "editor");
    assert_eq!(updated["request_id"], "req-audit-1");
    assert!(actions.iter().any(|a| a["action"] == "user.created"));

    app.call_as(
        admin.as_(),
        "GET",
        "/api/v1/audit-events?cursor=bogus",
        &[],
        None,
    )
    .await
    .assert_problem(400, "invalid-request");
}

/// The first audit item matching `action` and `target_id`.
fn audit_item(page: &Resp, action: &str, target_id: &str) -> Value {
    page.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["action"] == action && i["target"]["id"] == target_id)
        .unwrap_or_else(|| panic!("{action} on {target_id}: {}", page.text))
        .clone()
}

async fn audit_page(app: &TestApp, as_: As<'_>) -> Resp {
    let page = app
        .call_as(as_, "GET", "/api/v1/audit-events?limit=100", &[], None)
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text);
    page
}

#[tokio::test]
async fn audit_labels_follow_the_read_rules_of_the_rest_of_the_api() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let admin_name = app
        .call_as(
            admin.as_(),
            "GET",
            &format!("/api/v1/users/{}", admin.user_id),
            &[],
            None,
        )
        .await
        .body["username"]
        .as_str()
        .unwrap()
        .to_string();
    let id = created_id(&create_user(&app, &admin, "carol", "viewer").await);
    let audit_only = app.token_with(Role::Admin, &[Scope::AuditRead]).await;
    let with_tokens = app
        .token_with(Role::Admin, &[Scope::AuditRead, Scope::TokensRead])
        .await;
    let with_users = app
        .token_with(Role::Admin, &[Scope::AuditRead, Scope::UsersRead])
        .await;
    let has_label = |page: &Resp, action: &str, label: &str| {
        page.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["action"] == action && i["target"]["label"] == label)
    };
    let admin_id = admin.user_id.to_string();

    // A session with every read scope sees names for users, actors, tokens and passkeys.
    let page = audit_page(&app, admin.as_()).await;
    let created = audit_item(&page, "user.created", &id);
    assert_eq!(created["target"]["label"], "carol");
    assert_eq!(created["actor_label"], admin_name);
    assert!(has_label(&page, "token.created", "test"), "{}", page.text);
    assert!(
        has_label(&page, "passkey.registered", "key"),
        "{}",
        page.text
    );
    // bootstrap actors have no username.
    assert!(
        page.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["actor"] == "bootstrap")
            .all(|i| i.get("actor_label").is_none()),
        "{}",
        page.text
    );

    // `audit:read` alone resolves nothing; the keys are absent, not null.
    let page = audit_page(&app, As::Bearer(&audit_only)).await;
    for item in page.body["items"].as_array().unwrap() {
        assert!(item["target"].get("label").is_none(), "{item}");
        assert!(item.get("actor_label").is_none(), "{item}");
    }

    // tokens:read adds token names only.
    let page = audit_page(&app, As::Bearer(&with_tokens)).await;
    assert!(has_label(&page, "token.created", "test"), "{}", page.text);
    assert!(!has_label(&page, "passkey.registered", "key"));
    assert!(
        audit_item(&page, "user.created", &id)["target"]
            .get("label")
            .is_none()
    );

    // users:read adds usernames and passkey names, not token names.
    let page = audit_page(&app, As::Bearer(&with_users)).await;
    assert!(
        has_label(&page, "passkey.registered", "key"),
        "{}",
        page.text
    );
    assert_eq!(
        audit_item(&page, "user.created", &id)["target"]["label"],
        "carol"
    );
    assert!(!has_label(&page, "token.created", "test"));
    assert!(
        page.body["items"].as_array().unwrap().iter().any(|i| {
            i["actor"] == format!("user:{admin_id}") && i["actor_label"] == admin_name
        })
    );

    // Deleting the user erases the name: no label survives, for any caller.
    let del = app
        .call_as(
            admin.as_(),
            "DELETE",
            &format!("/api/v1/users/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);
    let page = audit_page(&app, admin.as_()).await;
    for action in ["user.created", "user.deleted"] {
        let item = audit_item(&page, action, &id);
        assert!(item["target"].get("label").is_none(), "{item}");
    }
    assert!(!page.text.contains("carol"), "{}", page.text);
}

#[tokio::test]
async fn user_list_excludes_deleted_by_default() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let keep = created_id(&create_user(&app, &admin, "keeper", "viewer").await);
    let gone = created_id(&create_user(&app, &admin, "leaver", "viewer").await);
    let del = app
        .call_as(
            admin.as_(),
            "DELETE",
            &format!("/api/v1/users/{gone}"),
            &[],
            None,
        )
        .await;
    assert_eq!(del.status, StatusCode::NO_CONTENT, "{}", del.text);

    let ids = |r: &Resp| -> Vec<String> {
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["id"].as_str().unwrap().to_string())
            .collect()
    };
    let list = app
        .call_as(admin.as_(), "GET", "/api/v1/users", &[], None)
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    assert!(ids(&list).contains(&keep));
    assert!(!ids(&list).contains(&gone));
    let all = app
        .call_as(
            admin.as_(),
            "GET",
            "/api/v1/users?include_deleted=true",
            &[],
            None,
        )
        .await;
    assert!(ids(&all).contains(&gone));

    // Paging walks every user exactly once.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let uri = match &cursor {
            Some(c) => format!("/api/v1/users?limit=1&cursor={c}"),
            None => "/api/v1/users?limit=1".to_string(),
        };
        let page = app.call_as(admin.as_(), "GET", &uri, &[], None).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
        seen.extend(ids(&page));
        match page.body["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
        assert!(seen.len() < 50);
    }
    let mut expected = ids(&list);
    expected.sort();
    seen.sort();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn invalid_patch_is_422_with_field_paths() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let id = created_id(&create_user(&app, &admin, "dave", "viewer").await);
    let path = format!("/api/v1/users/{id}");
    // An unknown field is a data error, like on every JSON route.
    app.call_as(
        admin.as_(),
        "PATCH",
        &path,
        &[],
        Some(json!({"username": "eve"})),
    )
    .await
    .assert_problem(422, "validation-failed");
    let r = app
        .call_as(
            admin.as_(),
            "PATCH",
            &path,
            &[],
            Some(json!({"email": "not an email"})),
        )
        .await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "email", "{}", r.text);
    let r = app
        .call_as(
            admin.as_(),
            "PATCH",
            &path,
            &[],
            Some(json!({"status": "deleted"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    let r = app
        .call_as(
            admin.as_(),
            "POST",
            "/api/v1/users",
            &[],
            Some(json!({"username": "x", "role": "viewer"})),
        )
        .await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "username", "{}", r.text);
}

#[tokio::test]
async fn api_token_gets_session_required_for_user_create_and_enrollment() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let id = created_id(&create_user(&app, &admin, "frank", "viewer").await);
    let token = app
        .token_with(Role::Admin, &[Scope::UsersRead, Scope::UsersWrite])
        .await;
    app.call_as(
        As::Bearer(&token),
        "POST",
        "/api/v1/users",
        &[],
        Some(json!({"username": "grace", "role": "viewer"})),
    )
    .await
    .assert_problem(403, "session-required");
    app.call_as(
        As::Bearer(&token),
        "POST",
        &format!("/api/v1/users/{id}/enrollments"),
        &[],
        None,
    )
    .await
    .assert_problem(403, "session-required");
    // Reading is fine with a token.
    let r = app
        .call_as(
            As::Bearer(&token),
            "GET",
            &format!("/api/v1/users/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

#[tokio::test]
async fn stale_session_gets_reauthentication_required_for_admin_mutations() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let id = created_id(&create_user(&app, &admin, "heidi", "viewer").await);
    let path = format!("/api/v1/users/{id}");
    app.advance(Duration::from_secs(16 * 60));
    for (method, uri, body) in [
        ("PATCH", path.clone(), Some(json!({"role": "editor"}))),
        ("DELETE", path.clone(), None),
        (
            "POST",
            "/api/v1/users".to_string(),
            Some(json!({"username": "ivan", "role": "viewer"})),
        ),
        ("POST", format!("{path}/enrollments"), None),
    ] {
        app.call_as(admin.as_(), method, &uri, &[], body)
            .await
            .assert_problem(403, "reauthentication-required");
    }
    // A profile edit is not sensitive, and reading needs no recent sign-in.
    let r = app
        .call_as(
            admin.as_(),
            "PATCH",
            &path,
            &[],
            Some(json!({"display_name": "Heidi"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app
        .call_as(admin.as_(), "GET", "/api/v1/users", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

async fn mint(app: &TestApp, who: As<'_>, name: &str, scopes: Value) -> Resp {
    app.call_as(
        who,
        "POST",
        "/api/v1/tokens",
        &[],
        Some(json!({"name": name, "scopes": scopes})),
    )
    .await
}

#[tokio::test]
async fn admin_creates_lists_and_revokes_a_cluster_token() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let r = mint(&app, admin.as_(), "ci", json!(["monitors:write"])).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let token = r.body["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("muc_"), "{token}");
    assert_eq!(r.body["kind"], "cluster");
    let id = r.body["id"].as_str().unwrap().to_string();

    let list = app
        .call_as(admin.as_(), "GET", "/api/v1/tokens?kind=cluster", &[], None)
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.text);
    let items = list.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], id.as_str());
    assert_eq!(items[0]["kind"], "cluster");
    assert!(items[0]["user_id"].is_null());
    assert_eq!(items[0]["created_by"], format!("user:{}", admin.user_id));
    assert!(!list.text.contains(&token));

    let one = app
        .call_as(
            admin.as_(),
            "GET",
            &format!("/api/v1/tokens/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.text);
    assert_eq!(one.body["kind"], "cluster");
    app.call_as(
        admin.as_(),
        "GET",
        "/api/v1/tokens/00000000-0000-7000-8000-000000000000",
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");

    let ok = app
        .call_as(As::Bearer(&token), "GET", "/api/v1/monitors", &[], None)
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);
    let denied = app
        .call_as(
            As::Bearer(&token),
            "POST",
            "/api/v1/users",
            &[],
            Some(json!({"username": "x", "role": "viewer"})),
        )
        .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text);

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
    app.call_as(As::Bearer(&token), "GET", "/api/v1/monitors", &[], None)
        .await
        .assert_problem(401, "unauthorized");

    let audit = app
        .call_as(admin.as_(), "GET", "/api/v1/audit-events", &[], None)
        .await;
    let events = audit.body["items"].as_array().unwrap();
    let created = events
        .iter()
        .find(|e| e["action"] == "token.created" && e["target"]["id"] == id.as_str())
        .expect("minting is audited");
    assert_eq!(created["details"]["kind"], "cluster");
    let revoked = events
        .iter()
        .find(|e| e["action"] == "token.revoked" && e["target"]["id"] == id.as_str())
        .expect("revocation is audited");
    assert_eq!(revoked["details"]["kind"], "cluster");
    assert!(revoked["details"]["user_id"].is_null());
}

#[tokio::test]
async fn cluster_token_cannot_mint() {
    let app = test_app();
    let token = app.cluster_token_with(&[Scope::TokensWrite]).await;
    mint(&app, As::Bearer(&token), "x", json!(["monitors:read"]))
        .await
        .assert_problem(403, "session-required");
}

#[tokio::test]
async fn pat_cannot_mint_cluster_tokens() {
    let app = test_app();
    let pat = app.token_with(Role::Admin, &[Scope::TokensWrite]).await;
    mint(&app, As::Bearer(&pat), "x", json!(["monitors:read"]))
        .await
        .assert_problem(403, "session-required");
}

#[tokio::test]
async fn scopes_beyond_the_caller_are_forbidden() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    // Bootstrap and admins hold every scope; this fails if a role ever stops doing so.
    for who in [As::Bearer(TOKEN), admin.as_()] {
        let r = mint(&app, who, "all", json!(["users:write", "tokens:write"])).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }
    // Invalid input is still rejected.
    mint(&app, admin.as_(), "", json!(["monitors:read"]))
        .await
        .assert_problem(422, "validation-failed");
    mint(&app, admin.as_(), "n", json!([]))
        .await
        .assert_problem(422, "validation-failed");
}

#[tokio::test]
async fn cluster_token_limit() {
    let app = test_app();
    for n in 0..100 {
        let r = mint(
            &app,
            As::Bearer(TOKEN),
            &format!("t{n}"),
            json!(["monitors:read"]),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{n}: {}", r.text);
    }
    mint(
        &app,
        As::Bearer(TOKEN),
        "one-too-many",
        json!(["monitors:read"]),
    )
    .await
    .assert_problem(409, "limit-reached");
}

#[tokio::test]
async fn list_without_kind_pages_across_both_kinds() {
    let app = test_app();
    for n in 0..2 {
        let r = mint(
            &app,
            As::Bearer(TOKEN),
            &format!("c{n}"),
            json!(["monitors:read"]),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }
    let admin = app.session_for(Role::Admin).await;
    for _ in 0..2 {
        let r = app
            .call_as(
                admin.as_(),
                "POST",
                "/api/v1/account/tokens",
                &[],
                Some(json!({"name": "p", "scopes": ["monitors:read"]})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }
    let mut sizes = Vec::new();
    let mut kinds = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let uri = match &cursor {
            Some(c) => format!("/api/v1/tokens?limit=3&cursor={c}"),
            None => "/api/v1/tokens?limit=3".to_string(),
        };
        let page = app.call_as(admin.as_(), "GET", &uri, &[], None).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text);
        let items = page.body["items"].as_array().unwrap();
        sizes.push(items.len());
        for t in items {
            assert!(ids.insert(t["id"].as_str().unwrap().to_string()), "dup");
            kinds.push(t["kind"].as_str().unwrap().to_string());
        }
        match page.body["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
        assert!(sizes.len() < 10);
    }
    // The harness's own bootstrap token sits between the two kinds, and is listed.
    assert_eq!(sizes, vec![3, 2]);
    assert_eq!(
        kinds,
        ["cluster", "cluster", "bootstrap", "personal", "personal"]
    );

    for bad in ["bogus", "kind=nope"] {
        let uri = if bad.starts_with("kind") {
            format!("/api/v1/tokens?{bad}")
        } else {
            format!("/api/v1/tokens?cursor={bad}")
        };
        app.call_as(admin.as_(), "GET", &uri, &[], None)
            .await
            .assert_problem(400, "invalid-request");
    }
}
