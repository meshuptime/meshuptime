#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/api/v1/status-pages` over HTTP: headers, replays, validation paths, label rules, routing.

mod common;

use axum::http::StatusCode;
use common::{As, TestApp, monitor, status_world, test_app};
use meshuptime_domain::auth::{Role, Scope};
use serde_json::{Value, json};
use uuid::Uuid;

const PAGES: &str = "/api/v1/status-pages";

async fn monitor_id(app: &TestApp, name: &str) -> String {
    app.create(monitor(name)).await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn page(slug: &str, monitors: &[&str]) -> Value {
    json!({
        "slug": slug,
        "title": format!("{slug} status"),
        "public": true,
        "sections": [{
            "name": "Services",
            "components": monitors
                .iter()
                .enumerate()
                .map(|(i, m)| json!({"monitor_id": m, "name": format!("Component {i}")}))
                .collect::<Vec<_>>(),
        }],
    })
}

fn etag_header(r: &common::Resp) -> String {
    r.header("etag").unwrap().to_string()
}

#[tokio::test]
async fn create_returns_location_etag_and_replays() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let key = [("idempotency-key", "page-1")];
    let mut body = page("status", &[&m]);
    body["domains"] = json!(["Status.Acme.Example."]);
    body["description"] = json!("All systems");
    let r = app.call("POST", PAGES, &key, Some(body.clone())).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    let id = r.body["id"].as_str().unwrap().to_string();
    assert_eq!(r.header("location"), Some(format!("{PAGES}/{id}").as_str()));
    assert_eq!(
        etag_header(&r),
        format!("\"{}\"", r.body["etag"].as_str().unwrap())
    );
    assert!(r.header("idempotent-replayed").is_none());
    // What the console shows comes back computed.
    assert_eq!(r.body["domains"], json!(["status.acme.example"]));
    assert_eq!(r.body["uptime_days"], 90);
    assert_eq!(r.body["home_url"], Value::Null);
    assert_eq!(r.body["urls"]["path"], "/status");
    assert_eq!(
        r.body["urls"]["domains"],
        json!(["https://status.acme.example/"])
    );
    assert_eq!(r.body["size"]["max_bytes"], 4096);
    assert!(r.body["size"]["bytes"].as_u64().unwrap() > 100);
    assert_eq!(r.body["conflicts"], json!([]));
    assert_eq!(r.body["problems"], json!([]));
    let c = &r.body["sections"][0]["components"][0];
    assert_eq!(c["monitor_id"], json!(m));
    assert_eq!(c["id"].as_str().unwrap().len(), 16);
    assert_eq!(c["monitor_missing"], false);

    // A replay: 200, the same page, flagged.
    let replay = app.call("POST", PAGES, &key, Some(body.clone())).await;
    assert_eq!(replay.status, StatusCode::OK, "{}", replay.text);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(replay.body["id"], json!(id));
    assert_eq!(replay.header("location"), r.header("location"));
    assert_eq!(etag_header(&replay), etag_header(&r));
    // The same key with another body.
    app.call("POST", PAGES, &key, Some(page("other", &[&m])))
        .await
        .assert_problem(422, "idempotency-key-reused");

    let got = app
        .call("GET", r.header("location").unwrap(), &[], None)
        .await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.body, r.body);
    assert_eq!(etag_header(&got), etag_header(&r));
}

#[tokio::test]
async fn put_with_a_stale_etag_is_412() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let created = app
        .call("POST", PAGES, &[], Some(page("status", &[&m])))
        .await;
    let uri = format!("{PAGES}/{}", created.body["id"].as_str().unwrap());
    let first = etag_header(&created);
    let updated = app
        .call(
            "PUT",
            &uri,
            &[("if-match", &first)],
            Some(page("status-2", &[&m])),
        )
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.text);
    let second = etag_header(&updated);
    assert_ne!(first, second);
    assert_eq!(updated.body["slug"], "status-2");
    app.call(
        "PUT",
        &uri,
        &[("if-match", &first)],
        Some(page("status-3", &[&m])),
    )
    .await
    .assert_problem(412, "precondition-failed");
    app.call("DELETE", &uri, &[("if-match", &first)], None)
        .await
        .assert_problem(412, "precondition-failed");
    // `*` and a bare id are accepted, as for every ETag.
    let star = app
        .call(
            "PUT",
            &uri,
            &[("if-match", "*")],
            Some(page("status-2", &[&m])),
        )
        .await;
    assert_eq!(star.status, StatusCode::OK);
    let bare = star.body["etag"].as_str().unwrap().to_string();
    let r = app.call("DELETE", &uri, &[("if-match", &bare)], None).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    app.call("GET", &uri, &[], None)
        .await
        .assert_problem(404, "not-found");
    app.call("DELETE", &uri, &[], None)
        .await
        .assert_problem(404, "not-found");
}

#[tokio::test]
async fn validation_errors_carry_paths() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let unknown = Uuid::now_v7().to_string();
    let mut body = page("api", &[&m, &unknown]);
    body["title"] = json!("");
    body["uptime_days"] = json!(91);
    body["domains"] = json!(["localhost", "ok.example", "OK.example."]);
    body["home_url"] = json!("ftp://acme.example/");
    let r = app.call("POST", PAGES, &[], Some(body)).await;
    r.assert_problem(422, "validation-failed");
    let paths: Vec<&str> = r.body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "slug",
            "title",
            "home_url",
            "uptime_days",
            "domains.0",
            "domains.2",
            "sections.0.components.1.monitor_id"
        ]
    );
    // A page too big for its document says how big it is.
    let monitors: Vec<String> = {
        let mut v = Vec::new();
        for n in 0..50 {
            v.push(monitor_id(&app, &format!("m{n}")).await);
        }
        v
    };
    let name = "n".repeat(60);
    let big = json!({
        "slug": "big", "title": "Big", "public": true,
        "sections": monitors.chunks(10).map(|chunk| json!({
            "name": name,
            "components": chunk.iter().map(|m| json!({"monitor_id": m, "name": name})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    });
    let r = app.call("POST", PAGES, &[], Some(big)).await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "page");
    let message = r.body["errors"][0]["message"].as_str().unwrap();
    assert!(
        message.starts_with("the page is ")
            && message.ends_with(" bytes; at most 4096: shorten names or split it into two pages"),
        "{message}"
    );
    // Shapes the schema refuses: an unknown field, a wrong type.
    let mut extra = page("status", &[&m]);
    extra["theme"] = json!("dark");
    app.call("POST", PAGES, &[], Some(extra))
        .await
        .assert_problem(422, "validation-failed");
    let mut wrong = page("status", &[&m]);
    wrong["uptime_days"] = json!(-1);
    let r = app.call("POST", PAGES, &[], Some(wrong)).await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "uptime_days");

    // Clashes are 409 with the value in the detail.
    app.call("POST", PAGES, &[], Some(page("status", &[&m])))
        .await;
    let r = app
        .call("POST", PAGES, &[], Some(page("status", &[&m])))
        .await;
    r.assert_problem(409, "slug-taken");
    assert_eq!(r.body["title"], "Slug taken");
    assert!(
        r.body["detail"].as_str().unwrap().contains("\"status\""),
        "{}",
        r.text
    );
    let mut d = page("one", &[&m]);
    d["domains"] = json!(["a.example"]);
    app.call("POST", PAGES, &[], Some(d.clone())).await;
    d["slug"] = json!("two");
    let r = app.call("POST", PAGES, &[], Some(d.clone())).await;
    r.assert_problem(409, "domain-taken");
    assert!(
        r.body["detail"].as_str().unwrap().contains("a.example"),
        "{}",
        r.text
    );
    assert_eq!(
        r.body["conflicts"],
        json!([{"path": "domains.0", "value": "a.example"}])
    );
    // Every clashing value is listed, by its path in the request (the console's request).
    d["slug"] = json!("status");
    d["domains"] = json!(["b.example", "A.Example."]);
    let r = app.call("POST", PAGES, &[], Some(d)).await;
    r.assert_problem(409, "slug-taken");
    assert_eq!(
        r.body["conflicts"],
        json!([{"path": "slug", "value": "status"}, {"path": "domains.1", "value": "a.example"}])
    );
    // Other conflicts carry no such list.
    let r = app
        .call(
            "POST",
            "/api/v1/announcements/00000000-0000-7000-8000-0000000000aa/expire",
            &[],
            None,
        )
        .await;
    assert!(r.body.get("conflicts").is_none(), "{}", r.text);
}

#[tokio::test]
async fn monitor_names_need_monitors_read() {
    let app = test_app();
    let m = monitor_id(&app, "checkout-api").await;
    let created = app
        .call("POST", PAGES, &[], Some(page("status", &[&m])))
        .await;
    let uri = format!("{PAGES}/{}", created.body["id"].as_str().unwrap());
    let name = |r: &common::Resp| r.body["sections"][0]["components"][0]["monitor_name"].clone();
    // The bootstrap token reads monitors.
    assert_eq!(name(&created), json!("checkout-api"));
    let viewer = app.session_for(Role::Viewer).await;
    let r = app.call_as(viewer.as_(), "GET", &uri, &[], None).await;
    assert_eq!(name(&r), json!("checkout-api"));
    // A token that can read pages but not monitors sees no monitor names.
    let pages_only = app
        .token_with(Role::Viewer, &[Scope::StatusPagesRead])
        .await;
    let r = app
        .call_as(As::Bearer(&pages_only), "GET", &uri, &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(name(&r), Value::Null);
    assert_eq!(
        r.body["sections"][0]["components"][0]["monitor_id"],
        json!(m),
        "the id is the page's own data"
    );
    // A write answers by the same rule.
    let editor = app
        .token_with(Role::Editor, &[Scope::StatusPagesWrite])
        .await;
    let r = app
        .call_as(
            As::Bearer(&editor),
            "PUT",
            &uri,
            &[],
            Some(page("status", &[&m])),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(name(&r), Value::Null);
}

#[tokio::test]
async fn the_summary_route_is_not_an_id() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let mut draft = page("draft", &[&m]);
    draft["public"] = json!(false);
    app.call("POST", PAGES, &[], Some(draft)).await;
    app.call("POST", PAGES, &[], Some(page("live", &[&m])))
        .await;
    let r = app
        .call("GET", &format!("{PAGES}/summary"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.body,
        json!({"total": 2, "published": 1, "drafts": 1, "conflicted": 0, "with_problems": 0, "max": 200,
            "by_overall": {"operational": 0, "degraded": 0, "partial_outage": 0, "major_outage": 0,
                "maintenance": 0, "unknown": 0}})
    );
    // Neither is the preview route: it takes POST only.
    let r = app
        .call("GET", &format!("{PAGES}/preview"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED, "{}", r.text);
    app.call("GET", &format!("{PAGES}/{}", Uuid::now_v7()), &[], None)
        .await
        .assert_problem(404, "not-found");
    app.call("GET", &format!("{PAGES}/nope"), &[], None)
        .await
        .assert_problem(400, "invalid-request");
}

#[tokio::test]
async fn a_document_of_another_type_is_not_found() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let channel = app
        .call(
            "POST",
            "/api/v1/notification-channels",
            &[],
            Some(json!({"name": "ops", "target": {"type": "slack", "url_ref": "ops"}, "monitors": "all"})),
        )
        .await;
    assert_eq!(channel.status, StatusCode::CREATED, "{}", channel.text);
    let id = channel.body["id"].as_str().unwrap();
    let etag = etag_header(&channel);
    let uri = format!("{PAGES}/{id}");
    app.call("GET", &uri, &[], None)
        .await
        .assert_problem(404, "not-found");
    for headers in [vec![], vec![("if-match", etag.as_str())]] {
        app.call("PUT", &uri, &headers, Some(page("status", &[&m])))
            .await
            .assert_problem(404, "not-found");
        app.call("DELETE", &uri, &headers, None)
            .await
            .assert_problem(404, "not-found");
    }
    let r = app.call("GET", PAGES, &[], None).await;
    assert_eq!(r.body["items"], json!([]));
    // The channel is untouched.
    let after = app
        .call(
            "GET",
            &format!("/api/v1/notification-channels/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(after.status, StatusCode::OK);
    assert_eq!(etag_header(&after), etag);
    assert_eq!(after.body["name"], "ops");
}

#[tokio::test]
async fn lists_filter_sort_and_page_on_the_server() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let gone = monitor_id(&app, "old").await;
    for (slug, title, public) in [
        ("alpha", "Zeta", true),
        ("bravo", "alpha", false),
        ("charlie", "Bravo", true),
    ] {
        let mut p = page(slug, &[&m]);
        p["title"] = json!(title);
        p["public"] = json!(public);
        if slug == "charlie" {
            p["sections"][0]["components"]
                .as_array_mut()
                .unwrap()
                .push(json!({"monitor_id": gone, "name": "Old"}));
            p["domains"] = json!(["status.charlie.example"]);
        }
        let r = app.call("POST", PAGES, &[], Some(p)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }
    app.call("DELETE", &format!("/api/v1/monitors/{gone}"), &[], None)
        .await;
    let slugs = |r: &common::Resp| -> Vec<String> {
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["slug"].as_str().unwrap().to_string())
            .collect()
    };
    let r = app.call("GET", PAGES, &[], None).await;
    assert_eq!(slugs(&r), ["alpha", "bravo", "charlie"]);
    let charlie = &r.body["items"][2];
    assert_eq!(
        (
            charlie["sections"].clone(),
            charlie["components"].clone(),
            charlie["problems"].clone()
        ),
        (json!(1), json!(2), json!(1))
    );
    assert_eq!(charlie["conflicted"], false);
    assert_eq!(charlie["urls"]["path"], "/charlie");
    assert_eq!(
        charlie["urls"]["domains"],
        json!(["https://status.charlie.example/"])
    );
    let get = async |q: &str| app.call("GET", &format!("{PAGES}?{q}"), &[], None).await;
    assert_eq!(
        slugs(&get("sort=title").await),
        ["bravo", "charlie", "alpha"]
    );
    assert_eq!(
        slugs(&get("sort=slug&order=desc").await),
        ["charlie", "bravo", "alpha"]
    );
    assert_eq!(slugs(&get("public=false").await), ["bravo"]);
    assert_eq!(slugs(&get("problems=true").await), ["charlie"]);
    assert_eq!(slugs(&get("q=ALPH").await), ["alpha", "bravo"]);
    // Paging, and a cursor that belongs to another listing.
    let first = get("limit=2").await;
    assert_eq!(slugs(&first), ["alpha", "bravo"]);
    let cursor = first.body["next_cursor"].as_str().unwrap().to_string();
    let second = get(&format!("limit=2&cursor={cursor}")).await;
    assert_eq!(slugs(&second), ["charlie"]);
    assert_eq!(second.body["next_cursor"], Value::Null);
    let r = get(&format!("limit=2&sort=title&cursor={cursor}")).await;
    r.assert_problem(400, "invalid-request");
    assert_eq!(
        r.body["detail"],
        "the cursor belongs to another sort or order; restart the listing"
    );
    get(&format!("cursor={}", "x".repeat(20)))
        .await
        .assert_problem(400, "invalid-request");
    get(&format!("q={}", "a".repeat(101)))
        .await
        .assert_problem(400, "invalid-request");
    get("q=").await.assert_problem(400, "invalid-request");
    get("sort=size")
        .await
        .assert_problem(400, "invalid-request");
}

fn summary_bytes(app: &TestApp, id: &str) -> String {
    let snapshot = app
        .board
        .snapshot(meshuptime_domain::ids::ConfigDocId::from_uuid(
            Uuid::parse_str(id).unwrap(),
        ))
        .unwrap();
    String::from_utf8(snapshot.json.to_vec()).unwrap()
}

/// A saved page's preview, draft or not: what it would serve now (the board's snapshot once
/// there is one: the same bytes as `summary.json`).
#[tokio::test]
async fn preview_of_a_draft() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let mut draft = page("draft", &[&m]);
    draft["public"] = json!(false);
    let made = app.call("POST", PAGES, &[], Some(draft)).await;
    let id = made.body["id"].as_str().unwrap().to_string();
    let uri = format!("{PAGES}/{id}/preview");

    // Before the board computed it: computed for the request.
    let r = app.call("GET", &uri, &[], None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.body["page"]["slug"], "draft");
    assert_eq!(r.body["overall"], "unknown");
    assert_eq!(r.body["status_etag"].as_str().unwrap().len(), 16);
    assert_eq!(
        r.body["sections"][0]["components"][0]["id"],
        made.body["sections"][0]["components"][0]["id"]
    );
    assert_eq!(
        r.body["sections"][0]["components"][0]["uptime"]["days"]
            .as_array()
            .unwrap()
            .len(),
        90
    );
    assert!(r.body.get("public").is_none() && r.body["page"].get("public").is_none());

    // Once computed: the snapshot's bytes.
    app.compute_status_pages().await;
    let r = app.call("GET", &uri, &[], None).await;
    assert_eq!(r.text, summary_bytes(&app, &id));

    // Unknown, malformed, deleted, another type's id.
    app.call(
        "GET",
        &format!("{PAGES}/{}/preview", Uuid::now_v7()),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
    app.call("GET", &format!("{PAGES}/nope/preview"), &[], None)
        .await
        .assert_problem(400, "invalid-request");
    let notice = app
        .call(
            "POST",
            "/api/v1/announcements",
            &[],
            Some(json!({"title": "t", "body": "b", "severity": "info", "pages": "all", "published": true})),
        )
        .await;
    app.call(
        "GET",
        &format!("{PAGES}/{}/preview", notice.body["id"].as_str().unwrap()),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
    app.call("DELETE", &format!("{PAGES}/{id}"), &[], None)
        .await;
    app.call("GET", &uri, &[], None)
        .await
        .assert_problem(404, "not-found");
}

/// An unsaved page: validated like a write (422), never written; clashes are reported, not
/// refused; `?id=` previews an edit of a saved page (F11).
#[tokio::test]
async fn preview_of_an_unsaved_spec_does_not_write() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let mut held = page("status", &[&m]);
    held["domains"] = json!(["status.acme.example"]);
    let held = app.call("POST", PAGES, &[], Some(held)).await;
    let held_id = held.body["id"].as_str().unwrap().to_string();
    let preview = |q: &str| format!("{PAGES}/preview{q}");
    let counts = || async {
        let r = app
            .call("GET", &format!("{PAGES}/summary"), &[], None)
            .await;
        r.body["total"].clone()
    };

    let r = app
        .call("POST", &preview(""), &[], Some(page("fresh", &[&m])))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["summary"]["page"]["slug"], "fresh");
    assert_eq!(r.body["problems"], json!([]));
    assert_eq!(r.body["conflicts"], json!([]));
    assert_eq!(r.body["size"]["max_bytes"], 4096);
    assert!(r.body["size"]["bytes"].as_u64().unwrap() > 50);
    assert_eq!(counts().await, 1, "nothing written");
    let r = app
        .call("GET", &format!("{PAGES}/{}", Uuid::now_v7()), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // A clash is reported, with the owner.
    let mut clash = page("status", &[&m]);
    clash["domains"] = json!(["status.acme.example"]);
    let r = app
        .call("POST", &preview(""), &[], Some(clash.clone()))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.body["conflicts"],
        json!([
            {"path": "slug", "field": "slug", "value": "status", "owner_id": held_id},
            {"path": "domains.0", "field": "domain", "value": "status.acme.example", "owner_id": held_id},
        ])
    );
    // The same as an edit of the page that holds them: no clash, its component ids.
    let r = app
        .call(
            "POST",
            &preview(&format!("?id={held_id}")),
            &[],
            Some(clash),
        )
        .await;
    assert_eq!(r.body["conflicts"], json!([]));
    assert_eq!(
        r.body["summary"]["sections"][0]["components"][0]["id"],
        held.body["sections"][0]["components"][0]["id"]
    );
    app.call(
        "POST",
        &preview(&format!("?id={}", Uuid::now_v7())),
        &[],
        Some(page("fresh", &[&m])),
    )
    .await
    .assert_problem(404, "not-found");
    app.call(
        "POST",
        &preview("?id=nope"),
        &[],
        Some(page("fresh", &[&m])),
    )
    .await
    .assert_problem(400, "invalid-request");

    // 422 like a write.
    let mut bad = page("fresh", &[&m, &Uuid::now_v7().to_string()]);
    bad["title"] = json!("");
    let r = app.call("POST", &preview(""), &[], Some(bad)).await;
    r.assert_problem(422, "validation-failed");
    let paths: Vec<&str> = r.body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["title", "sections.0.components.1.monitor_id"]);
    assert_eq!(counts().await, 1, "nothing written");
}

/// The public summary, through either preview, carries display names and what an operator
/// published: never a monitor id, name or target, a probe's node, region or message, a
/// detection reason, or who did what (F15).
#[tokio::test]
async fn preview_leaks_nothing() {
    let app = test_app();
    let world = status_world(&app).await;
    let saved = app
        .call("GET", &format!("{PAGES}/{}/preview", world.page), &[], None)
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text);
    let mut body = page("draft", &[&world.monitors[0], &world.monitors[1]]);
    body["sections"][0]["components"][0]["name"] = json!("Public API");
    body["sections"][0]["components"][1]["name"] = json!("Public Web");
    let unsaved = app
        .call("POST", &format!("{PAGES}/preview"), &[], Some(body))
        .await;
    assert_eq!(unsaved.status, StatusCode::OK, "{}", unsaved.text);
    for (what, text) in [("saved", &saved.text), ("unsaved", &unsaved.text)] {
        let mut secrets: Vec<String> = world.secrets.iter().map(ToString::to_string).collect();
        secrets.extend(world.monitor_names.iter().map(ToString::to_string));
        secrets.push(world.target.to_string());
        for id in world
            .monitors
            .iter()
            .map(|m| Uuid::parse_str(m).unwrap())
            .chain([world.secret_node.as_uuid(), app.node_id.as_uuid()])
        {
            secrets.push(id.to_string());
            secrets.push(id.simple().to_string());
        }
        secrets.extend(
            [
                "acknowledged",
                "detected",
                "confirmed",
                "monitor_id",
                "node",
                "author",
                "user:",
            ]
            .map(String::from),
        );
        for secret in &secrets {
            assert!(
                !text.contains(secret.as_str()),
                "{what}: {secret} leaked: {text}"
            );
        }
    }
    // Positive control: what is published is there (the saved page shows everything).
    for shown in &world.published {
        assert!(
            saved.text.contains(shown),
            "{shown} missing: {}",
            saved.text
        );
    }
    assert!(
        unsaved.text.contains("Published notice"),
        "`all` announcements apply"
    );
}

/// `live` is the board's state of the page: `null` until it has computed it.
#[tokio::test]
async fn live_block_appears_once_computed() {
    let app = test_app();
    let world = status_world(&app).await;
    let m = &world.monitors[1];
    let made = app
        .call("POST", PAGES, &[], Some(page("later", &[m])))
        .await;
    assert_eq!(made.body["live"], Value::Null, "{}", made.text);
    let later = made.body["id"].as_str().unwrap().to_string();
    let r = app
        .call("GET", &format!("{PAGES}/{later}"), &[], None)
        .await;
    assert_eq!(r.body["live"], Value::Null);

    let r = app
        .call("GET", &format!("{PAGES}/{}", world.page), &[], None)
        .await;
    let live = &r.body["live"];
    assert_eq!(live["overall"], "partial_outage", "{}", r.text);
    assert_eq!(
        live["components"],
        json!({"operational": 0, "degraded": 0, "outage": 1, "maintenance": 1, "unknown": 0})
    );
    assert_eq!(live["active_incidents"], 1);
    assert_eq!(live["active_maintenance"], 1);
    assert_eq!(live["upcoming_maintenance"], 1);
    assert_eq!(live["active_announcements"], 1);
    let snapshot = app
        .board
        .snapshot(meshuptime_domain::ids::ConfigDocId::from_uuid(
            Uuid::parse_str(&world.page).unwrap(),
        ))
        .unwrap();
    assert_eq!(live["summary_etag"], snapshot.etag.as_str());
    assert_eq!(live["status_etag"], snapshot.status_etag.as_str());
    let list = app.call("GET", PAGES, &[], None).await;
    let items = list.body["items"].as_array().unwrap();
    let item = items.iter().find(|i| i["id"] == json!(world.page)).unwrap();
    assert_eq!(&item["live"], live);
    let item = items.iter().find(|i| i["id"] == json!(later)).unwrap();
    assert_eq!(item["live"], Value::Null);

    app.compute_status_pages().await;
    let r = app
        .call("GET", &format!("{PAGES}/{later}"), &[], None)
        .await;
    assert_eq!(r.body["live"]["overall"], "maintenance");
}

/// The summary counts the computed pages by overall state, and the list filters by it (F24).
#[tokio::test]
async fn summary_counts_by_overall() {
    let app = test_app();
    let world = status_world(&app).await;
    let (down, up) = (&world.monitors[0], &world.monitors[1]);
    app.call("POST", PAGES, &[], Some(page("broken", &[down])))
        .await;
    let mut draft = page("quiet", &[up]);
    draft["public"] = json!(false);
    app.call("POST", PAGES, &[], Some(draft)).await;
    app.compute_status_pages().await;
    // A page created since the board's last pass has no state yet.
    app.call("POST", PAGES, &[], Some(page("fresh", &[up])))
        .await;
    let r = app
        .call("GET", &format!("{PAGES}/summary"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    // The world's page and its "other" page, "broken", "quiet" and "fresh".
    assert_eq!(r.body["total"], 5);
    assert_eq!(
        r.body["by_overall"],
        json!({"operational": 0, "degraded": 0, "partial_outage": 1, "major_outage": 2,
            "maintenance": 1, "unknown": 0})
    );
    let slugs = |r: &common::Resp| -> Vec<String> {
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["slug"].as_str().unwrap().to_string())
            .collect()
    };
    let r = app
        .call("GET", &format!("{PAGES}?overall=major_outage"), &[], None)
        .await;
    assert_eq!(slugs(&r), ["broken", "other"]);
    let r = app
        .call(
            "GET",
            &format!("{PAGES}?overall=maintenance&public=false"),
            &[],
            None,
        )
        .await;
    assert_eq!(slugs(&r), ["quiet"]);
    let r = app
        .call("GET", &format!("{PAGES}?overall=unknown"), &[], None)
        .await;
    assert_eq!(slugs(&r), Vec::<String>::new(), "fresh has no state yet");
    app.call("GET", &format!("{PAGES}?overall=fine"), &[], None)
        .await
        .assert_problem(400, "invalid-request");
}

/// Design D23: the page in this node's real theme, for the console's same-origin iframe: the
/// preview banner, assets from the admin listener, and a CSP that allows only that framing.
#[tokio::test]
async fn preview_html_uses_admin_asset_links_and_frame_ancestors_self() {
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let mut draft = page("draft", &[&m]);
    draft["public"] = json!(false);
    draft["title"] = json!("<b>Draft</b> status");
    let made = app.call("POST", PAGES, &[], Some(draft)).await;
    let id = made.body["id"].as_str().unwrap().to_string();
    let version = app.theme_version();
    for computed in [false, true] {
        if computed {
            app.compute_status_pages().await;
        }
        let r = app
            .call("GET", &format!("{PAGES}/{id}/preview.html"), &[], None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.header("content-type"), Some("text/html; charset=utf-8"));
        assert_eq!(
            r.header("content-security-policy"),
            Some(
                "default-src 'none'; style-src 'self'; img-src 'self' data:; frame-ancestors 'self'; base-uri 'none'; form-action 'none'"
            )
        );
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(r.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        let html = &r.text;
        assert!(html.contains("Preview — not published"), "{html}");
        assert!(
            html.contains("&lt;b&gt;Draft&lt;/b&gt; status"),
            "escaped: {html}"
        );
        assert!(html.contains(&format!(
            r#"<link rel="stylesheet" href="/api/v1/status-pages/assets/{version}/style.css">"#
        )));
        assert!(html.contains(&format!(r#"<a href="/api/v1/status-pages/{id}/preview">"#)));
        assert!(!html.contains("/_assets/"), "no public listener links");
        assert!(!html.contains("<script"));
    }
    // Unknown and malformed ids.
    let r = app
        .call(
            "GET",
            &format!("{PAGES}/{}/preview.html", Uuid::now_v7()),
            &[],
            None,
        )
        .await;
    r.assert_problem(404, "not-found");
    let r = app
        .call("GET", &format!("{PAGES}/nope/preview.html"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

/// The preview's assets: the public theme's files, so no credential; only the current version,
/// for a year.
#[tokio::test]
async fn preview_assets_need_no_auth_and_only_the_current_version() {
    let app = test_app();
    let version = app.theme_version();
    let anonymous = |path: String| {
        let app = &app;
        async move { app.call_as(As::Anonymous, "GET", &path, &[], None).await }
    };
    let r = anonymous(format!("{PAGES}/assets/{version}/style.css")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.header("content-type"), Some("text/css; charset=utf-8"));
    assert_eq!(
        r.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert!(r.text.contains("--mu-green"));
    let r = anonymous(format!("{PAGES}/assets/{version}/mark.svg")).await;
    assert_eq!(r.header("content-type"), Some("image/svg+xml"));
    assert_eq!(
        r.header("content-security-policy"),
        Some(
            "default-src 'none'; style-src 'self'; img-src 'self' data:; frame-ancestors 'self'; base-uri 'none'; form-action 'none'"
        ),
        "an SVG opened on its own runs nothing"
    );
    for path in [
        format!("{PAGES}/assets/000000000000/style.css"),
        format!("{PAGES}/assets/{version}/nope.css"),
        format!("{PAGES}/assets/{version}/..%2Fstyle.css"),
    ] {
        anonymous(path).await.assert_problem(404, "not-found");
    }
}

/// Task 4 review #9: the page's full link on the default host, when this node knows the
/// host's origin (`status_pages.public_url`); `null` otherwise.
#[tokio::test]
async fn urls_default_uses_public_url() {
    let app = common::test_app_with(common::AppOptions {
        public_origin: Some("https://status.example.com".into()),
        ..common::AppOptions::default()
    });
    let m = monitor_id(&app, "api").await;
    let made = app
        .call("POST", PAGES, &[], Some(page("acme", &[&m])))
        .await;
    assert_eq!(
        made.body["urls"]["default"],
        "https://status.example.com/acme"
    );
    let id = made.body["id"].as_str().unwrap();
    let one = app.call("GET", &format!("{PAGES}/{id}"), &[], None).await;
    assert_eq!(
        one.body["urls"]["default"],
        "https://status.example.com/acme"
    );
    let list = app.call("GET", PAGES, &[], None).await;
    assert_eq!(
        list.body["items"][0]["urls"]["default"],
        "https://status.example.com/acme"
    );
    // Unknown: null, and still sent.
    let app = test_app();
    let m = monitor_id(&app, "api").await;
    let made = app
        .call("POST", PAGES, &[], Some(page("acme", &[&m])))
        .await;
    assert_eq!(made.body["urls"]["default"], Value::Null);
    assert!(
        made.body["urls"]
            .as_object()
            .unwrap()
            .contains_key("default")
    );
}
