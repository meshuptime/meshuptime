#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/api/v1/announcements` over HTTP: headers, replays, validation paths, label rules, the
//! server's clock, and the walls between document types.

mod common;

use axum::http::StatusCode;
use common::{As, TestApp, monitor, test_app};
use meshuptime_application::Clock;
use meshuptime_domain::auth::{Role, Scope};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const ANNOUNCEMENTS: &str = "/api/v1/announcements";
const PAGES: &str = "/api/v1/status-pages";

fn announcement(title: &str) -> Value {
    json!({
        "title": title,
        "body": format!("{title}: what to expect"),
        "severity": "warning",
        "pages": "all",
        "published": true,
    })
}

async fn status_page(app: &TestApp, slug: &str) -> String {
    let m = app.create(monitor(&format!("monitor of {slug}"))).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = app
        .call(
            "POST",
            PAGES,
            &[],
            Some(json!({
                "slug": slug, "title": format!("{slug} status"), "public": true,
                "sections": [{"name": "S", "components": [{"monitor_id": m, "name": "API"}]}],
            })),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    r.body["id"].as_str().unwrap().to_string()
}

fn etag_header(r: &common::Resp) -> String {
    r.header("etag").unwrap().to_string()
}

#[tokio::test]
async fn create_returns_location_etag_and_replays() {
    let app = test_app();
    let page = status_page(&app, "status").await;
    let key = [("idempotency-key", "ann-1")];
    let mut body = announcement("Upgrade");
    body["pages"] = json!([page]);
    body["starts_at"] = json!("2999-01-01T00:00:00+02:00");
    body["ends_at"] = json!("2999-01-02T00:00:00Z");
    body["notify"] = json!(true);
    let r = app
        .call("POST", ANNOUNCEMENTS, &key, Some(body.clone()))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let id = r.body["id"].as_str().unwrap().to_string();
    assert_eq!(
        r.header("location"),
        Some(format!("{ANNOUNCEMENTS}/{id}").as_str())
    );
    assert_eq!(
        etag_header(&r),
        format!("\"{}\"", r.body["etag"].as_str().unwrap())
    );
    assert!(r.header("idempotent-replayed").is_none());
    // The fixed timestamp form, normalized to UTC; the state and labels come computed.
    assert_eq!(r.body["starts_at"], "2998-12-31T22:00:00.000Z");
    assert_eq!(r.body["ends_at"], "2999-01-02T00:00:00.000Z");
    assert_eq!(r.body["state"], "scheduled");
    assert_eq!(r.body["notify"], true);
    assert_eq!(r.body["pages"], json!([page]));
    assert_eq!(
        r.body["page_labels"],
        json!([{"id": page, "slug": "status", "title": "status status"}])
    );
    assert_eq!(r.body["problems"], json!([]));
    assert!(r.body["created_at"].as_str().unwrap().ends_with('Z'));

    // A replay: 200, the same announcement, flagged.
    let replay = app
        .call("POST", ANNOUNCEMENTS, &key, Some(body.clone()))
        .await;
    assert_eq!(replay.status, StatusCode::OK, "{}", replay.text);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(replay.body["id"], json!(id));
    assert_eq!(replay.header("location"), r.header("location"));
    assert_eq!(etag_header(&replay), etag_header(&r));
    app.call("POST", ANNOUNCEMENTS, &key, Some(announcement("Other")))
        .await
        .assert_problem(422, "idempotency-key-reused");

    let got = app
        .call("GET", r.header("location").unwrap(), &[], None)
        .await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.body, r.body);
    assert_eq!(etag_header(&got), etag_header(&r));

    // Defaults: `all` pages, no window, no notification.
    let plain = app
        .call("POST", ANNOUNCEMENTS, &[], Some(announcement("Plain")))
        .await;
    assert_eq!(plain.body["pages"], "all");
    assert_eq!(plain.body["page_labels"], json!([]));
    assert_eq!(plain.body["starts_at"], Value::Null);
    assert_eq!(plain.body["notify"], false);
    assert_eq!(plain.body["state"], "active");
}

#[tokio::test]
async fn put_and_delete_use_if_match_and_412() {
    let app = test_app();
    let created = app
        .call("POST", ANNOUNCEMENTS, &[], Some(announcement("A")))
        .await;
    let uri = format!("{ANNOUNCEMENTS}/{}", created.body["id"].as_str().unwrap());
    let first = etag_header(&created);
    let updated = app
        .call(
            "PUT",
            &uri,
            &[("if-match", &first)],
            Some(announcement("B")),
        )
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.text);
    assert_eq!(updated.body["title"], "B");
    let second = etag_header(&updated);
    assert_ne!(first, second);
    for (method, body) in [("PUT", Some(announcement("C"))), ("DELETE", None)] {
        app.call(method, &uri, &[("if-match", &first)], body)
            .await
            .assert_problem(412, "precondition-failed");
    }
    app.call(
        "POST",
        &format!("{uri}/expire"),
        &[("if-match", &first)],
        None,
    )
    .await
    .assert_problem(412, "precondition-failed");
    let r = app
        .call("DELETE", &uri, &[("if-match", &second)], None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    for method in ["GET", "DELETE"] {
        app.call(method, &uri, &[], None)
            .await
            .assert_problem(404, "not-found");
    }
    app.call("POST", &format!("{uri}/expire"), &[], None)
        .await
        .assert_problem(404, "not-found");
}

#[tokio::test]
async fn validation_errors_carry_paths() {
    let app = test_app();
    let ghost = Uuid::now_v7().to_string();
    let mut body = announcement("");
    body["body"] = json!("");
    body["pages"] = json!([ghost]);
    // Over the window rule: the end is before the start.
    body["starts_at"] = json!("2999-01-02T00:00:00Z");
    body["ends_at"] = json!("2999-01-01T00:00:00Z");
    let r = app.call("POST", ANNOUNCEMENTS, &[], Some(body)).await;
    r.assert_problem(422, "validation-failed");
    let errors = r.body["errors"].as_array().unwrap();
    let paths: Vec<&str> = errors.iter().map(|e| e["path"].as_str().unwrap()).collect();
    // API field names, not the stored `ends_at_ms`; the unknown page last.
    assert_eq!(paths, ["title", "body", "ends_at", "pages.0"]);
    assert_eq!(errors[3]["message"], "unknown status page");
    // A window over 366 days, a start outside the clock's range, a duplicate page.
    let mut long = announcement("Long");
    long["starts_at"] = json!("2999-01-01T00:00:00Z");
    long["ends_at"] = json!("3000-01-02T00:00:00Z");
    let r = app.call("POST", ANNOUNCEMENTS, &[], Some(long)).await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "ends_at");
    let mut early = announcement("Early");
    early["starts_at"] = json!("1969-12-31T23:59:59Z");
    let r = app.call("POST", ANNOUNCEMENTS, &[], Some(early)).await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "starts_at");
    let page = status_page(&app, "status").await;
    let mut dup = announcement("Dup");
    dup["pages"] = json!([page, page]);
    let r = app.call("POST", ANNOUNCEMENTS, &[], Some(dup)).await;
    assert_eq!(r.body["errors"][0]["path"], "pages.1");
    let mut none = announcement("None");
    none["pages"] = json!([]);
    let r = app.call("POST", ANNOUNCEMENTS, &[], Some(none)).await;
    assert_eq!(r.body["errors"][0]["path"], "pages");

    // A document too big says how big it is, at `announcement`.
    let mut big = announcement("Big");
    big["title"] = json!("t".repeat(120));
    big["body"] = json!("é".repeat(2000));
    let r = app.call("POST", ANNOUNCEMENTS, &[], Some(big)).await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "announcement");
    let message = r.body["errors"][0]["message"].as_str().unwrap();
    assert!(
        message.starts_with("the announcement is ") && message.contains(" bytes; at most 4096"),
        "{message}"
    );
    // Shapes the schema refuses.
    let mut extra = announcement("Extra");
    extra["theme"] = json!("dark");
    app.call("POST", ANNOUNCEMENTS, &[], Some(extra))
        .await
        .assert_problem(422, "validation-failed");
    let mut sev = announcement("Sev");
    sev["severity"] = json!("fatal");
    app.call("POST", ANNOUNCEMENTS, &[], Some(sev))
        .await
        .assert_problem(422, "validation-failed");
    let mut when = announcement("When");
    when["starts_at"] = json!("tomorrow");
    app.call("POST", ANNOUNCEMENTS, &[], Some(when))
        .await
        .assert_problem(422, "validation-failed");
    // The unknown page is reported by PUT as well, before the target is looked at.
    let mut put = announcement("Put");
    put["pages"] = json!([ghost]);
    let r = app
        .call(
            "PUT",
            &format!("{ANNOUNCEMENTS}/{}", Uuid::now_v7()),
            &[],
            Some(put),
        )
        .await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "pages.0");
}

#[tokio::test]
async fn expire_uses_the_server_clock() {
    let app = test_app();
    let a = app
        .call("POST", ANNOUNCEMENTS, &[], Some(announcement("Live")))
        .await;
    let uri = format!("{ANNOUNCEMENTS}/{}", a.body["id"].as_str().unwrap());
    // An hour on, the server's clock is what the end becomes, whatever the client sends.
    app.advance(Duration::from_secs(3_600));
    let before = app.clock.now().to_rfc3339();
    let r = app
        .call(
            "POST",
            &format!("{uri}/expire"),
            &[("if-match", &etag_header(&a))],
            Some(json!({"ends_at": "2000-01-01T00:00:00Z"})),
        )
        .await;
    let after = app.clock.now().to_rfc3339();
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let ends = r.body["ends_at"].as_str().unwrap();
    assert!(
        before.as_str() <= ends && ends <= after.as_str(),
        "{before} {ends} {after}"
    );
    assert_eq!(r.body["state"], "expired");
    assert_eq!(r.body["starts_at"], Value::Null);
    // The write follows the reading of the clock, within the call.
    let updated = r.body["updated_at"].as_str().unwrap();
    assert!(
        ends <= updated && updated <= after.as_str(),
        "{ends} {updated}"
    );
    assert_eq!(
        etag_header(&r),
        format!("\"{}\"", r.body["etag"].as_str().unwrap())
    );
    assert_ne!(etag_header(&r), etag_header(&a));
    // Expiring again, and expiring a draft, are 409.
    let again = app.call("POST", &format!("{uri}/expire"), &[], None).await;
    again.assert_problem(409, "announcement-not-live");
    assert_eq!(again.body["title"], "Announcement not live");
    let mut draft = announcement("Draft");
    draft["published"] = json!(false);
    let d = app.call("POST", ANNOUNCEMENTS, &[], Some(draft)).await;
    app.call(
        "POST",
        &format!("{ANNOUNCEMENTS}/{}/expire", d.body["id"].as_str().unwrap()),
        &[],
        None,
    )
    .await
    .assert_problem(409, "announcement-not-live");
    // A scheduled one expires, and loses its start.
    let mut later = announcement("Later");
    later["starts_at"] = json!("2999-01-01T00:00:00Z");
    let s = app.call("POST", ANNOUNCEMENTS, &[], Some(later)).await;
    assert_eq!(s.body["state"], "scheduled");
    let e = app
        .call(
            "POST",
            &format!("{ANNOUNCEMENTS}/{}/expire", s.body["id"].as_str().unwrap()),
            &[],
            None,
        )
        .await;
    assert_eq!(e.status, StatusCode::OK, "{}", e.text);
    assert_eq!(
        (e.body["state"].clone(), e.body["starts_at"].clone()),
        (json!("expired"), Value::Null)
    );
}

#[tokio::test]
async fn lists_filter_and_page_on_the_server() {
    let app = test_app();
    let (p1, p2) = (
        status_page(&app, "one").await,
        status_page(&app, "two").await,
    );
    let mut ids = Vec::new();
    for (title, edit) in [
        ("draft", json!({"published": false})),
        (
            "soon",
            json!({"starts_at": "2999-01-01T00:00:00Z", "pages": [p1]}),
        ),
        ("on both", json!({"pages": [p1, p2]})),
        ("gone", json!({"ends_at": "2999-01-01T00:00:00Z"})),
        ("p2", json!({"pages": [p2]})),
    ] {
        let mut b = announcement(title);
        for (k, v) in edit.as_object().unwrap() {
            b[k] = v.clone();
        }
        let r = app.call("POST", ANNOUNCEMENTS, &[], Some(b)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        ids.push(r.body["id"].as_str().unwrap().to_string());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // "gone" ends in the far future, so it is still active: expire it now.
    let ended = app
        .call(
            "POST",
            &format!("{ANNOUNCEMENTS}/{}/expire", ids[3]),
            &[],
            None,
        )
        .await;
    assert_eq!(ended.status, StatusCode::OK, "{}", ended.text);
    assert_eq!(ended.body["state"], "expired");
    let titles = |r: &common::Resp| -> Vec<String> {
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_string())
            .collect()
    };
    let get = async |q: &str| {
        app.call("GET", &format!("{ANNOUNCEMENTS}?{q}"), &[], None)
            .await
    };
    assert_eq!(
        titles(&get("").await),
        ["p2", "gone", "on both", "soon", "draft"],
        "newest first by default"
    );
    assert_eq!(
        titles(&get("order=oldest").await),
        ["draft", "soon", "on both", "gone", "p2"]
    );
    assert_eq!(titles(&get("state=active").await), ["p2", "on both"]);
    assert_eq!(
        titles(&get("state=draft,scheduled,expired&order=oldest").await),
        ["draft", "soon", "gone"]
    );
    assert_eq!(
        titles(&get(&format!("page={p1}&order=oldest")).await),
        ["draft", "soon", "on both", "gone"]
    );
    assert_eq!(
        titles(&get(&format!("page={p2}&state=active")).await),
        ["p2", "on both"]
    );
    // Paging, and a cursor of the other order.
    let first = get("limit=2").await;
    assert_eq!(titles(&first), ["p2", "gone"]);
    let cursor = first.body["next_cursor"].as_str().unwrap().to_string();
    let second = get(&format!("limit=2&cursor={cursor}")).await;
    assert_eq!(titles(&second), ["on both", "soon"]);
    let third = get(&format!(
        "limit=2&cursor={}",
        second.body["next_cursor"].as_str().unwrap()
    ))
    .await;
    assert_eq!(titles(&third), ["draft"]);
    assert_eq!(third.body["next_cursor"], Value::Null);
    // Items carry what a row shows.
    assert_eq!(first.body["items"][0]["page_labels"][0]["slug"], "two");
    assert_eq!(first.body["items"][1]["state"], "expired");
    for q in [
        "limit=0",
        "limit=201",
        "state=live",
        "state=",
        "state=active,,draft",
        "page=nope",
        "order=sideways",
    ] {
        get(q).await.assert_problem(400, "invalid-request");
    }
    get(&format!("cursor={}", "x".repeat(20)))
        .await
        .assert_problem(400, "invalid-request");

    // The summary counts what the list returns, with the cap.
    let s = app
        .call("GET", &format!("{ANNOUNCEMENTS}/summary"), &[], None)
        .await;
    assert_eq!(
        s.body,
        json!({"total": 5, "draft": 1, "scheduled": 1, "active": 2, "expired": 1, "max": 500})
    );
    let s = app
        .call(
            "GET",
            &format!("{ANNOUNCEMENTS}/summary?page={p2}"),
            &[],
            None,
        )
        .await;
    assert_eq!(
        s.body,
        json!({"total": 4, "draft": 1, "scheduled": 0, "active": 2, "expired": 1, "max": 500})
    );
    app.call(
        "GET",
        &format!("{ANNOUNCEMENTS}/summary?page=nope"),
        &[],
        None,
    )
    .await
    .assert_problem(400, "invalid-request");
    app.call("GET", &format!("{ANNOUNCEMENTS}/nope"), &[], None)
        .await
        .assert_problem(400, "invalid-request");
}

#[tokio::test]
async fn cursor_order_mismatch_is_400() {
    let app = test_app();
    for n in 0..3 {
        app.call(
            "POST",
            ANNOUNCEMENTS,
            &[],
            Some(announcement(&format!("a{n}"))),
        )
        .await;
    }
    let first = app
        .call("GET", &format!("{ANNOUNCEMENTS}?limit=1"), &[], None)
        .await;
    let cursor = first.body["next_cursor"].as_str().unwrap().to_string();
    let r = app
        .call(
            "GET",
            &format!("{ANNOUNCEMENTS}?limit=1&order=oldest&cursor={cursor}"),
            &[],
            None,
        )
        .await;
    r.assert_problem(400, "invalid-request");
    assert_eq!(
        r.body["detail"],
        "the cursor belongs to another order; restart the listing"
    );
    // The same order goes on, and another listing's cursor is no cursor.
    let ok = app
        .call(
            "GET",
            &format!("{ANNOUNCEMENTS}?limit=1&cursor={cursor}"),
            &[],
            None,
        )
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text);
    // Another listing's cursor is no cursor: seed two channels so one has a next page.
    for name in ["ops", "dev"] {
        let r = app
            .call(
                "POST",
                "/api/v1/notification-channels",
                &[],
                Some(json!({"name": name, "target": {"type": "slack", "url_ref": name}, "monitors": "all"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }
    let channels = app
        .call("GET", "/api/v1/notification-channels?limit=1", &[], None)
        .await;
    let foreign = channels.body["next_cursor"].as_str().unwrap();
    app.call(
        "GET",
        &format!("{ANNOUNCEMENTS}?cursor={foreign}"),
        &[],
        None,
    )
    .await
    .assert_problem(400, "invalid-request");
}

#[tokio::test]
async fn page_labels_need_status_pages_read() {
    let app = test_app();
    let page = status_page(&app, "status").await;
    let mut body = announcement("Labeled");
    body["pages"] = json!([page]);
    let created = app
        .call("POST", ANNOUNCEMENTS, &[], Some(body.clone()))
        .await;
    assert_eq!(created.body["page_labels"][0]["slug"], "status");
    let uri = format!("{ANNOUNCEMENTS}/{}", created.body["id"].as_str().unwrap());
    // A token that reads announcements but not pages sees ids, no labels, on every route
    // that answers an announcement.
    let narrow = app
        .token_with(Role::Admin, &[Scope::AnnouncementsRead])
        .await;
    let r = app
        .call_as(As::Bearer(&narrow), "GET", &uri, &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["page_labels"], Value::Null);
    assert_eq!(
        r.body["pages"],
        json!([page]),
        "the id is the announcement's own data"
    );
    let list = app
        .call_as(As::Bearer(&narrow), "GET", ANNOUNCEMENTS, &[], None)
        .await;
    assert_eq!(list.body["items"][0]["page_labels"], Value::Null);
    let writer = app
        .token_with(Role::Admin, &[Scope::AnnouncementsWrite])
        .await;
    for (method, uri, body) in [
        ("PUT", uri.clone(), Some(body.clone())),
        ("POST", format!("{uri}/expire"), None),
    ] {
        let r = app
            .call_as(As::Bearer(&writer), method, &uri, &[], body)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{method}: {}", r.text);
        assert_eq!(r.body["page_labels"], Value::Null, "{method}");
    }
    let r = app
        .call_as(
            As::Bearer(&writer),
            "POST",
            ANNOUNCEMENTS,
            &[],
            Some(announcement("All")),
        )
        .await;
    assert_eq!(r.body["page_labels"], Value::Null, "`all` too");
    // With both scopes the labels are there.
    let both = app
        .token_with(
            Role::Admin,
            &[Scope::AnnouncementsRead, Scope::StatusPagesRead],
        )
        .await;
    let r = app.call_as(As::Bearer(&both), "GET", &uri, &[], None).await;
    assert_eq!(r.body["page_labels"][0]["slug"], "status");
    // A token with only `announcements:write` also reads: write implies read.
    let r = app
        .call_as(As::Bearer(&writer), "GET", &uri, &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // A token with only announcements:read cannot write.
    let r = app
        .call_as(
            As::Bearer(&narrow),
            "POST",
            ANNOUNCEMENTS,
            &[],
            Some(announcement("Nope")),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Roles: viewers read, editors write.
    let viewer = app.session_for(Role::Viewer).await;
    assert_eq!(
        app.call_as(viewer.as_(), "GET", &uri, &[], None)
            .await
            .status,
        StatusCode::OK
    );
    let editor = app.session_for(Role::Editor).await;
    let r = app
        .call_as(
            editor.as_(),
            "POST",
            ANNOUNCEMENTS,
            &[],
            Some(announcement("By editor")),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
}

#[tokio::test]
async fn a_document_of_another_type_is_not_found() {
    let app = test_app();
    let page = status_page(&app, "status").await;
    let channel = app
        .call(
            "POST",
            "/api/v1/notification-channels",
            &[],
            Some(json!({"name": "ops", "target": {"type": "slack", "url_ref": "ops"}, "monitors": "all"})),
        )
        .await;
    assert_eq!(channel.status, StatusCode::CREATED, "{}", channel.text);
    let channel_id = channel.body["id"].as_str().unwrap().to_string();
    let page_get = app.call("GET", &format!("{PAGES}/{page}"), &[], None).await;
    let page_etag = etag_header(&page_get);
    let channel_etag = etag_header(&channel);
    for (id, etag) in [(&page, &page_etag), (&channel_id, &channel_etag)] {
        let uri = format!("{ANNOUNCEMENTS}/{id}");
        app.call("GET", &uri, &[], None)
            .await
            .assert_problem(404, "not-found");
        for headers in [vec![], vec![("if-match", etag.as_str())]] {
            app.call("PUT", &uri, &headers, Some(announcement("hijack")))
                .await
                .assert_problem(404, "not-found");
            app.call("DELETE", &uri, &headers, None)
                .await
                .assert_problem(404, "not-found");
            app.call("POST", &format!("{uri}/expire"), &headers, None)
                .await
                .assert_problem(404, "not-found");
        }
    }
    // Nothing of either was touched.
    let after = app.call("GET", &format!("{PAGES}/{page}"), &[], None).await;
    assert_eq!(after.body, page_get.body);
    assert_eq!(etag_header(&after), page_etag);
    let after = app
        .call(
            "GET",
            &format!("/api/v1/notification-channels/{channel_id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(etag_header(&after), channel_etag);
    assert_eq!(after.body["name"], "ops");
    // And the listing and counts see neither.
    let list = app.call("GET", ANNOUNCEMENTS, &[], None).await;
    assert_eq!(list.body["items"], json!([]));
    let s = app
        .call("GET", &format!("{ANNOUNCEMENTS}/summary"), &[], None)
        .await;
    assert_eq!(s.body["total"], 0);
    // An announcement's id is no page's or channel's either.
    let a = app
        .call("POST", ANNOUNCEMENTS, &[], Some(announcement("Real")))
        .await;
    let aid = a.body["id"].as_str().unwrap();
    app.call("GET", &format!("{PAGES}/{aid}"), &[], None)
        .await
        .assert_problem(404, "not-found");
    app.call(
        "GET",
        &format!("/api/v1/notification-channels/{aid}"),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
}

/// `notified_at` is the publication's time when it notified, else `null`: the same in every
/// answer (the write's, `GET`, the list), and kept by later edits.
#[tokio::test]
async fn notified_at_is_the_publication() {
    let app = test_app();
    let mut body = announcement("Upgrade");
    body["published"] = json!(false);
    body["notify"] = json!(true);
    let created = app
        .call("POST", ANNOUNCEMENTS, &[], Some(body.clone()))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    assert_eq!(created.body["notified_at"], Value::Null, "a draft");
    let id = created.body["id"].as_str().unwrap().to_string();
    let uri = format!("{ANNOUNCEMENTS}/{id}");
    body["published"] = json!(true);
    let published = app.call("PUT", &uri, &[], Some(body.clone())).await;
    assert_eq!(published.status, StatusCode::OK, "{}", published.text);
    let at = published.body["notified_at"].clone();
    assert!(at.is_string(), "{}", published.text);
    body["body"] = json!("A typo fixed.");
    let edited = app.call("PUT", &uri, &[], Some(body)).await;
    assert_eq!(edited.body["notified_at"], at);
    assert_eq!(
        app.call("GET", &uri, &[], None).await.body["notified_at"],
        at
    );
    let listed = app.call("GET", ANNOUNCEMENTS, &[], None).await;
    assert_eq!(listed.body["items"][0]["notified_at"], at);

    // Published without notify: `null`, and still once notify is turned on.
    let quiet = app
        .call("POST", ANNOUNCEMENTS, &[], Some(announcement("Quiet")))
        .await;
    assert_eq!(quiet.body["notified_at"], Value::Null);
    assert!(quiet.body.as_object().unwrap().contains_key("notified_at"));
    let mut late = announcement("Quiet");
    late["notify"] = json!(true);
    let late = app
        .call(
            "PUT",
            &format!("{ANNOUNCEMENTS}/{}", quiet.body["id"].as_str().unwrap()),
            &[],
            Some(late),
        )
        .await;
    assert_eq!(late.status, StatusCode::OK, "{}", late.text);
    assert_eq!(late.body["notified_at"], Value::Null);
}

#[tokio::test]
async fn a_cluster_token_writes_and_is_recorded_as_the_author() {
    use meshuptime_domain::ids::ConfigDocId;
    use meshuptime_storage::AlertingState;

    let app = test_app();
    let m = app.create(monitor("token monitor")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let authors = |id: &str| {
        let id = ConfigDocId::from_uuid(id.parse().unwrap());
        let store = app.store.clone();
        async move {
            let events = store.config_doc_events(&[id]).await.unwrap();
            events
                .into_iter()
                .map(|e| e.unwrap().author.principal.as_str().to_string())
                .collect::<Vec<_>>()
        }
    };

    // `status_pages:write` alone creates and replaces a page.
    let pages = app.cluster_token_with(&[Scope::StatusPagesWrite]).await;
    let page = json!({
        "slug": "by-token", "title": "By token", "public": true,
        "sections": [{"name": "S", "components": [{"monitor_id": m, "name": "API"}]}],
    });
    let r = app
        .call_as(As::Bearer(&pages), "POST", PAGES, &[], Some(page.clone()))
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let page_id = r.body["id"].as_str().unwrap().to_string();
    let mut edited = page;
    edited["title"] = json!("By token, edited");
    let r = app
        .call_as(
            As::Bearer(&pages),
            "PUT",
            &format!("{PAGES}/{page_id}"),
            &[],
            Some(edited),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let page_authors = authors(&page_id).await;
    assert_eq!(page_authors.len(), 2);
    assert!(
        page_authors.iter().all(|a| a.starts_with("token:")),
        "{page_authors:?}"
    );

    // `announcements:write` alone creates, replaces and expires an announcement.
    let writer = app.cluster_token_with(&[Scope::AnnouncementsWrite]).await;
    let r = app
        .call_as(
            As::Bearer(&writer),
            "POST",
            ANNOUNCEMENTS,
            &[],
            Some(announcement("By token")),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let id = r.body["id"].as_str().unwrap().to_string();
    let uri = format!("{ANNOUNCEMENTS}/{id}");
    let r = app
        .call_as(
            As::Bearer(&writer),
            "PUT",
            &uri,
            &[],
            Some(announcement("By token, edited")),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let r = app
        .call_as(
            As::Bearer(&writer),
            "POST",
            &format!("{uri}/expire"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let announcement_authors = authors(&id).await;
    assert_eq!(announcement_authors.len(), 3);
    assert!(
        announcement_authors.iter().all(|a| a.starts_with("token:")),
        "{announcement_authors:?}"
    );

    // The scopes do not cross over: the page token cannot write announcements.
    let r = app
        .call_as(
            As::Bearer(&pages),
            "POST",
            ANNOUNCEMENTS,
            &[],
            Some(announcement("Nope")),
        )
        .await;
    r.assert_problem(403, "forbidden");
}
