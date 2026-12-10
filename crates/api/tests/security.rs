#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Untrusted input round-trips as data; errors and logs never leak SQL, internals or tokens.

mod common;

use axum::http::StatusCode;
use common::{As, ORIGIN, TOKEN, monitor, test_app};
use meshuptime_domain::auth::{Role, Scope};
use meshuptime_storage::StorageError;
use serde_json::json;

#[tokio::test]
async fn unicode_and_sql_metacharacters_round_trip_via_api() {
    let app = test_app();
    let names = [
        "x'); DROP TABLE monitors; -- \"q\" /* \\ % _ ` ? :n @p $1".to_string(),
        "😀".repeat(200),
        "Ünïcödé ✓ 中文 עברית".to_string(),
    ];
    for name in &names {
        let created = app.create(monitor(name)).await;
        let id = created["id"].as_str().unwrap();
        let got = app
            .call("GET", &format!("/api/v1/monitors/{id}"), &[], None)
            .await;
        assert_eq!(got.body["name"], json!(name), "byte-exact");
    }
    let mut body = monitor("api");
    body["check"]["headers"] = json!({"x-note": "'; DELETE FROM nodes; --"});
    let created = app.create(body).await;
    assert_eq!(
        created["check"]["headers"]["x-note"],
        "'; DELETE FROM nodes; --"
    );
    let listed = app.call("GET", "/api/v1/monitors", &[], None).await;
    assert_eq!(
        listed.body["items"].as_array().unwrap().len(),
        4,
        "nothing was interpreted as SQL"
    );
    // One character over the limit is a validation error naming the field, not a 500.
    let r = app
        .call(
            "POST",
            "/api/v1/monitors",
            &[],
            Some(monitor(&"😀".repeat(201))),
        )
        .await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "name");
}

#[tokio::test]
async fn problem_bodies_never_contain_sql_or_internal_errors() {
    let app = test_app();
    for injected in [
        StorageError::Internal("SELECT secret_column FROM monitors WHERE token = 'hunter2'".into()),
        StorageError::Rejected("rusqlite: near \"SELEC\": syntax error in SELEC * FROM x".into()),
    ] {
        app.store.set_failure(Some(injected));
        for uri in [
            "/api/v1/monitors",
            "/api/v1/nodes",
            "/api/v1/notification-channels",
            "/api/v1/notifications",
            "/api/v1/status-pages",
            "/api/v1/status-pages/summary",
            "/api/v1/status-pages/00000000-0000-7000-8000-0000000000aa",
            "/api/v1/status-pages/00000000-0000-7000-8000-0000000000aa/preview",
            "/api/v1/status-pages/00000000-0000-7000-8000-0000000000aa/preview.html",
            "/api/v1/announcements",
            "/api/v1/announcements/summary",
            "/api/v1/announcements/00000000-0000-7000-8000-0000000000aa",
        ] {
            let r = app.call("GET", uri, &[], None).await;
            r.assert_problem(500, "internal");
            for leak in ["SELECT", "SELEC", "secret", "hunter2", "rusqlite", "FROM"] {
                assert!(!r.text.contains(leak), "{leak} leaked: {}", r.text);
            }
        }
        // Writes that reach storage fail the same way.
        for (method, uri, body) in [
            (
                "POST",
                "/api/v1/notification-channels",
                Some(
                    json!({"name": "ops", "target": {"type": "slack", "url_ref": "ops"}, "monitors": "all"}),
                ),
            ),
            (
                "POST",
                "/api/v1/notification-channels/00000000-0000-7000-8000-0000000000aa/test",
                None,
            ),
            (
                "POST",
                "/api/v1/notifications/00000000000000000000000000000000/retry",
                None,
            ),
            ("POST", "/api/v1/status-pages", Some(status_page())),
            ("POST", "/api/v1/status-pages/preview", Some(status_page())),
            (
                "PUT",
                "/api/v1/status-pages/00000000-0000-7000-8000-0000000000aa",
                Some(status_page()),
            ),
            (
                "DELETE",
                "/api/v1/status-pages/00000000-0000-7000-8000-0000000000aa",
                None,
            ),
            ("POST", "/api/v1/announcements", Some(announcement())),
            (
                "PUT",
                "/api/v1/announcements/00000000-0000-7000-8000-0000000000aa",
                Some(announcement()),
            ),
            (
                "DELETE",
                "/api/v1/announcements/00000000-0000-7000-8000-0000000000aa",
                None,
            ),
            (
                "POST",
                "/api/v1/announcements/00000000-0000-7000-8000-0000000000aa/expire",
                None,
            ),
        ] {
            let r = app.call(method, uri, &[], body).await;
            r.assert_problem(500, "internal");
            for leak in ["SELECT", "SELEC", "secret", "hunter2", "rusqlite", "FROM"] {
                assert!(!r.text.contains(leak), "{leak} leaked: {}", r.text);
            }
        }
    }
}

fn status_page() -> serde_json::Value {
    json!({"slug": "status", "title": "Status", "public": true,
        "sections": [{"name": "s", "components": [
            {"monitor_id": "00000000-0000-7000-8000-0000000000aa", "name": "c"}]}]})
}

fn announcement() -> serde_json::Value {
    json!({"title": "Upgrade", "body": "Brief errors", "severity": "info",
        "pages": "all", "published": true})
}

/// A store that cannot be reached is 503 `storage-unavailable` on every announcement route,
/// and its error text stays in the logs.
#[tokio::test]
async fn announcement_routes_answer_503_when_storage_is_unavailable() {
    let app = test_app();
    app.store.set_failure(Some(StorageError::Unavailable(
        "SELECT d.doc_id FROM config_docs d WHERE token = 'hunter2': connection refused".into(),
    )));
    let one = "/api/v1/announcements/00000000-0000-7000-8000-0000000000aa";
    let expire = format!("{one}/expire");
    for (method, uri, body) in [
        ("GET", "/api/v1/announcements", None),
        ("GET", "/api/v1/announcements/summary", None),
        ("GET", one, None),
        ("POST", "/api/v1/announcements", Some(announcement())),
        ("PUT", one, Some(announcement())),
        ("DELETE", one, None),
        ("POST", expire.as_str(), None),
    ] {
        let r = app.call(method, uri, &[], body).await;
        r.assert_problem(503, "storage-unavailable");
        for leak in [
            "SELECT",
            "config_docs",
            "hunter2",
            "FROM",
            "connection refused",
        ] {
            assert!(
                !r.text.contains(leak),
                "{method} {uri}: {leak} leaked: {}",
                r.text
            );
        }
    }
}

/// A write whose outcome is unknown is 503 `write-outcome-unknown` naming the resource, on
/// every write route of both config resources; one the store rejects is a 500. Neither shows
/// the store's text (review #2).
#[tokio::test]
async fn failed_config_writes_name_the_resource_and_never_leak_sql() {
    let app = test_app();
    let m = app.create(common::monitor("api")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let page = json!({"slug": "status", "title": "Status", "public": true,
        "sections": [{"name": "s", "components": [{"monitor_id": m, "name": "c"}]}]});
    let made = app
        .call("POST", "/api/v1/status-pages", &[], Some(page.clone()))
        .await;
    let page_uri = format!("/api/v1/status-pages/{}", made.body["id"].as_str().unwrap());
    let made = app
        .call("POST", "/api/v1/announcements", &[], Some(announcement()))
        .await;
    let announcement_id = made.body["id"].as_str().unwrap().to_string();
    let ann_uri = format!("/api/v1/announcements/{announcement_id}");
    let expire_uri = format!("{ann_uri}/expire");
    let mut other = page.clone();
    other["slug"] = json!("other");
    let writes: Vec<(&str, String, Option<serde_json::Value>, Option<String>)> = vec![
        ("POST", "/api/v1/status-pages".into(), Some(other), None),
        ("PUT", page_uri.clone(), Some(page), Some(page_uri.clone())),
        ("DELETE", page_uri.clone(), None, Some(page_uri.clone())),
        (
            "POST",
            "/api/v1/announcements".into(),
            Some(announcement()),
            None,
        ),
        (
            "PUT",
            ann_uri.clone(),
            Some(announcement()),
            Some(ann_uri.clone()),
        ),
        ("DELETE", ann_uri.clone(), None, Some(ann_uri.clone())),
        ("POST", expire_uri, None, Some(ann_uri.clone())),
    ];
    let leaks = ["SELECT", "hunter2", "FROM", "rusqlite", "config_doc_events"];
    for (failure, status, code) in [
        (
            StorageError::AmbiguousWrite(
                "SELECT * FROM config_doc_events WHERE token = 'hunter2': timed out".into(),
            ),
            503,
            "write-outcome-unknown",
        ),
        (
            StorageError::Rejected("rusqlite: SELECT hunter2 FROM config_doc_events".into()),
            500,
            "internal",
        ),
    ] {
        app.store.set_write_failure(Some(failure));
        for (method, uri, body, resource) in &writes {
            let r = app.call(method, uri, &[], body.clone()).await;
            r.assert_problem(status, code);
            for leak in leaks {
                assert!(
                    !r.text.contains(leak),
                    "{method} {uri}: {leak} leaked: {}",
                    r.text
                );
            }
            if status == 503 {
                // The resource to check on: the one written (the new id, for a create).
                let id = r.body["resource_id"].as_str().unwrap();
                match resource {
                    Some(resource) => assert!(resource.ends_with(id), "{method} {uri}: {id}"),
                    None => assert!(uuid::Uuid::parse_str(id).is_ok(), "{method} {uri}: {id}"),
                }
            }
        }
    }
    // Nothing was written: the documents are as they were.
    app.store.set_write_failure(None);
    let r = app.call("GET", &page_uri, &[], None).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app.call("GET", &ann_uri, &[], None).await;
    assert_eq!(r.body["state"], "active");
}

/// A store that cannot be reached is 503 `storage-unavailable` on every status page route,
/// and its error text (which can name SQL) stays in the logs.
#[tokio::test]
async fn status_page_routes_answer_503_when_storage_is_unavailable() {
    let app = test_app();
    app.store.set_failure(Some(StorageError::Unavailable(
        "SELECT d.doc_id FROM config_docs d WHERE token = 'hunter2': connection refused".into(),
    )));
    let one = "/api/v1/status-pages/00000000-0000-7000-8000-0000000000aa";
    let preview = format!("{one}/preview");
    let preview_html = format!("{one}/preview.html");
    for (method, uri, body) in [
        ("GET", "/api/v1/status-pages", None),
        ("GET", "/api/v1/status-pages/summary", None),
        ("GET", one, None),
        ("GET", preview.as_str(), None),
        ("GET", preview_html.as_str(), None),
        ("POST", "/api/v1/status-pages/preview", Some(status_page())),
        ("POST", "/api/v1/status-pages", Some(status_page())),
        ("PUT", one, Some(status_page())),
        ("DELETE", one, None),
    ] {
        let r = app.call(method, uri, &[], body).await;
        r.assert_problem(503, "storage-unavailable");
        for leak in [
            "SELECT",
            "config_docs",
            "hunter2",
            "FROM",
            "connection refused",
        ] {
            assert!(
                !r.text.contains(leak),
                "{method} {uri}: {leak} leaked: {}",
                r.text
            );
        }
    }
}

const CLIENT_IP: &str = "203.0.113.9";

/// The name/value pair and the attributes of a `Set-Cookie` header.
fn cookie_parts(set_cookie: &str) -> (String, std::collections::BTreeSet<String>) {
    let mut parts = set_cookie.split(';').map(str::trim);
    let pair = parts.next().unwrap().to_string();
    (pair, parts.map(str::to_string).collect())
}

#[tokio::test]
async fn set_cookie_attributes_are_strict() {
    use meshuptime_testkit::VirtualAuthenticator;
    let app = test_app();
    let (_, enrollment) = app.new_enrollment(Role::Viewer).await;
    let start = app
        .post_from(
            CLIENT_IP,
            "/api/v1/auth/enrollment/start",
            json!({"token": enrollment}),
        )
        .await;
    assert_eq!(start.status, StatusCode::OK, "{}", start.text);
    let mut va = VirtualAuthenticator::new();
    let credential = va.register(&start.body["options"], ORIGIN).unwrap();
    let enrolled = app
        .post_from(
            CLIENT_IP,
            "/api/v1/auth/enrollment/finish",
            json!({"ceremony_id": start.body["ceremony_id"], "credential": credential, "passkey_name": "key"}),
        )
        .await;
    assert_eq!(enrolled.status, StatusCode::CREATED, "{}", enrolled.text);
    let login_start = app
        .post_from(CLIENT_IP, "/api/v1/auth/passkey/login/start", json!({}))
        .await;
    let assertion = va
        .authenticate(&login_start.body["options"], ORIGIN)
        .unwrap();
    let signed_in = app
        .post_from(
            CLIENT_IP,
            "/api/v1/auth/passkey/login/finish",
            json!({"ceremony_id": login_start.body["ceremony_id"], "credential": assertion}),
        )
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.text);

    let expected = |max_age: &str| -> std::collections::BTreeSet<String> {
        ["Path=/", "HttpOnly", "SameSite=Lax", "Secure", max_age]
            .into_iter()
            .map(str::to_string)
            .collect()
    };
    for r in [&enrolled, &signed_in] {
        let (pair, attributes) = cookie_parts(r.header("set-cookie").unwrap());
        let (name, value) = pair.split_once('=').unwrap();
        assert_eq!(name, "__Host-meshuptime-session");
        assert!(value.starts_with("mus_"), "{pair}");
        assert_eq!(
            attributes,
            expected("Max-Age=604800"),
            "no Domain, no Expires"
        );
        assert!(
            !r.text.contains(value),
            "the session token never appears in a body"
        );
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }

    let (pair, _) = cookie_parts(signed_in.header("set-cookie").unwrap());
    let csrf = signed_in.body["csrf_token"].as_str().unwrap().to_string();
    let out = app
        .call_as(
            As::Session {
                cookie: &pair,
                csrf: Some(&csrf),
            },
            "POST",
            "/api/v1/auth/logout",
            &[],
            None,
        )
        .await;
    assert_eq!(out.status, StatusCode::NO_CONTENT, "{}", out.text);
    let (cleared, attributes) = cookie_parts(out.header("set-cookie").unwrap());
    assert_eq!(cleared, "__Host-meshuptime-session=");
    assert_eq!(attributes, expected("Max-Age=0"));
}

#[tokio::test]
async fn secrets_never_in_problem_bodies() {
    let app = test_app();
    let admin = app.session_for(Role::Admin).await;
    let session_token = admin.cookie.split_once('=').unwrap().1.to_string();
    let api_token = app.token_with(Role::Editor, &[Scope::MonitorsRead]).await;
    let (_, enrollment) = app.new_enrollment(Role::Viewer).await;
    let mut problems = Vec::new();

    // A session with a wrong CSRF token, and with none.
    for csrf in [Some("wrong-csrf-token"), None] {
        problems.push(
            app.call_as(
                As::Session {
                    cookie: &admin.cookie,
                    csrf,
                },
                "POST",
                "/api/v1/monitors",
                &[],
                Some(monitor("csrf")),
            )
            .await,
        );
    }
    // A token and the bootstrap token where a browser session is required.
    for bearer in [api_token.as_str(), TOKEN] {
        problems.push(
            app.call_as(
                As::Bearer(bearer),
                "GET",
                "/api/v1/account/tokens",
                &[],
                None,
            )
            .await,
        );
    }
    // A token lacking a scope, and one that looks real but was never issued.
    problems.push(
        app.call_as(As::Bearer(&api_token), "GET", "/api/v1/users", &[], None)
            .await,
    );
    let forged = format!("{}x", &api_token[..api_token.len() - 1]);
    problems.push(
        app.call_as(As::Bearer(&forged), "GET", "/api/v1/monitors", &[], None)
            .await,
    );
    // An enrollment token, altered and (after a new link) superseded.
    let altered = format!("{}x", &enrollment[..enrollment.len() - 1]);
    problems.push(
        app.post_from(
            CLIENT_IP,
            "/api/v1/auth/enrollment/start",
            json!({"token": altered}),
        )
        .await,
    );
    // A stale session cookie on a protected route.
    app.call_as(
        admin.as_(),
        "POST",
        "/api/v1/account/sessions/revoke",
        &[],
        None,
    )
    .await;
    problems.push(
        app.call_as(admin.as_(), "GET", "/api/v1/users", &[], None)
            .await,
    );

    for r in &problems {
        assert!(r.status.is_client_error(), "{} {}", r.status, r.text);
        assert_eq!(
            r.header("content-type"),
            Some("application/problem+json"),
            "{}",
            r.text
        );
        for secret in [
            session_token.as_str(),
            admin.csrf.as_str(),
            api_token.as_str(),
            forged.as_str(),
            enrollment.as_str(),
            altered.as_str(),
            TOKEN,
        ] {
            assert!(
                !r.text.contains(secret),
                "a secret in {}: {}",
                r.status,
                r.text
            );
        }
    }
}
