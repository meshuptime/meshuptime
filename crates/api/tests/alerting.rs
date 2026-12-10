#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Incidents, maintenance, notification channels and notifications over HTTP, on the
//! in-memory store.

mod common;

use axum::http::StatusCode;
use common::{Resp, TestApp, monitor, test_app};
use meshuptime_domain::incident::{Detected, IncidentChange, MergedInto, Resolution, ResolvedBy};
use meshuptime_domain::notify::Outcome;
use meshuptime_storage::contract::{
    attempt, doc_id, incident_event, incident_id, incident_identity, monitor_id, notification,
};
use meshuptime_storage::{AlertingState, AlertingWrite};
use serde_json::{Value, json};
use uuid::Uuid;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn at(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).unwrap().to_string()
}

const HOUR: i64 = 3_600_000;

fn id_of(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn kinds(v: &Value) -> Vec<String> {
    v["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_string())
        .collect()
}

fn ids(v: &Value) -> Vec<String> {
    v["items"].as_array().unwrap().iter().map(id_of).collect()
}

async fn put(app: &TestApp, writes: Vec<AlertingWrite>) {
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        app.store.apply_alerting(&batch).await.unwrap();
    }
}

async fn open_incident(app: &TestApp, monitor_id: &str, title: &str) -> Value {
    let r = app
        .call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(json!({"title": title, "impact": "major", "monitors": [monitor_id]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    r.body
}

fn ok(r: &Resp) -> &Value {
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    &r.body
}

#[tokio::test]
async fn incident_routes_round_trip() {
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let other = id_of(&app.create(monitor("db")).await);

    // Open a manual incident; a keyed replay returns the same incident.
    let key = [("idempotency-key", "open-1")];
    let body = json!({"title": "Checkout is slow", "impact": "major", "monitors": [m],
        "message": "Looking into it.\nSecond line"});
    let created = app
        .call("POST", "/api/v1/incidents", &key, Some(body.clone()))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let id = id_of(&created.body);
    assert_eq!(
        created.header("location"),
        Some(format!("/api/v1/incidents/{id}").as_str())
    );
    let c = &created.body;
    assert_eq!(c["kind"], "manual");
    assert_eq!(c["title"], "Checkout is slow");
    assert_eq!(c["impact"], "major");
    assert_eq!(c["lifecycle"], "open");
    assert_eq!(c["progress"], "investigating");
    assert_eq!(c["monitors"], json!([m]));
    assert_eq!(c["monitor_id"], Value::Null);
    assert_eq!(c["acknowledged"], Value::Null);
    assert_eq!(c["merged_into"], Value::Null);
    assert_eq!(kinds(c), ["opened"]);
    assert_eq!(c["events"][0]["message"], "Looking into it.\nSecond line");
    assert!(c["events"][0]["author_principal"].as_str().is_some());
    let replay = app
        .call("POST", "/api/v1/incidents", &key, Some(body))
        .await;
    assert_eq!(replay.status, StatusCode::OK, "{}", replay.text);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(id_of(&replay.body), id);
    let reused = app
        .call(
            "POST",
            "/api/v1/incidents",
            &key,
            Some(json!({"title": "Another", "impact": "minor", "monitors": [m]})),
        )
        .await;
    reused.assert_problem(422, "idempotency-key-reused");

    // Reads.
    let one = format!("/api/v1/incidents/{id}");
    let got = app.call("GET", &one, &[], None).await;
    assert_eq!(ok(&got), c);
    let listed = app.call("GET", "/api/v1/incidents", &[], None).await;
    let items = ok(&listed)["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], id);
    assert!(items[0].get("events").is_none(), "lists carry no events");
    for (query, expected) in [
        ("state=open", 1),
        ("state=resolved", 0),
        ("state=all", 1),
        ("kind=manual", 1),
        ("kind=auto", 0),
        ("kind=maintenance", 0),
        (&format!("monitor={m}"), 1),
        (&format!("monitor={other}"), 0),
    ] {
        let r = app
            .call("GET", &format!("/api/v1/incidents?{query}"), &[], None)
            .await;
        assert_eq!(ids(ok(&r)).len(), expected, "{query}");
    }

    // Updates, acknowledgement, resolution and reopening.
    let updated = app
        .call(
            "POST",
            &format!("{one}/updates"),
            &[],
            Some(
                json!({"progress": "identified", "message": "Found the cause",
                "impact": "critical", "monitors": [m, other]}),
            ),
        )
        .await;
    let u = ok(&updated);
    assert_eq!(u["progress"], "identified");
    assert_eq!(u["impact"], "critical");
    assert_eq!(u["monitors"].as_array().unwrap().len(), 2);
    assert_eq!(kinds(u), ["opened", "update"]);
    assert_eq!(u["events"][1]["progress"], "identified");

    let acked = app
        .call("POST", &format!("{one}/acknowledge"), &[], None)
        .await;
    let a = ok(&acked);
    assert!(a["acknowledged"]["by"].as_str().is_some());
    assert!(a["acknowledged"]["at"].as_str().unwrap().ends_with('Z'));

    let resolved = app
        .call(
            "POST",
            &format!("{one}/resolve"),
            &[],
            Some(json!({"message": "All good"})),
        )
        .await;
    let r = ok(&resolved);
    assert_eq!(r["lifecycle"], "resolved");
    assert_eq!(r["resolved_by"], "user");
    assert!(r["resolved_at"].as_str().is_some());
    assert_eq!(kinds(r).last().unwrap(), "resolved");
    app.call("POST", &format!("{one}/resolve"), &[], None)
        .await
        .assert_problem(409, "incident-not-open");
    for (query, expected) in [("state=open", 0), ("state=resolved", 1), ("state=all", 1)] {
        let r = app
            .call("GET", &format!("/api/v1/incidents?{query}"), &[], None)
            .await;
        assert_eq!(ids(ok(&r)).len(), expected, "{query}");
    }

    let reopened = app
        .call(
            "POST",
            &format!("{one}/reopen"),
            &[],
            Some(json!({"message": "Back"})),
        )
        .await;
    let r = ok(&reopened);
    assert_eq!(r["lifecycle"], "open");
    assert_eq!(r["resolved_at"], Value::Null);
    app.call("POST", &format!("{one}/reopen"), &[], None)
        .await
        .assert_problem(409, "incident-not-resolved");

    // Mistakes.
    let missing = format!("/api/v1/incidents/{}", Uuid::now_v7());
    app.call("GET", &missing, &[], None)
        .await
        .assert_problem(404, "not-found");
    app.call("POST", &format!("{missing}/acknowledge"), &[], None)
        .await
        .assert_problem(404, "not-found");
    app.call("GET", "/api/v1/incidents/nope", &[], None)
        .await
        .assert_problem(400, "invalid-request");
    app.call("GET", "/api/v1/incidents?state=bogus", &[], None)
        .await
        .assert_problem(400, "invalid-request");
    app.call("GET", "/api/v1/incidents?limit=0", &[], None)
        .await
        .assert_problem(400, "invalid-request");
    let bad = app
        .call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(json!({"title": "", "impact": "major", "monitors": [m]})),
        )
        .await;
    bad.assert_problem(422, "validation-failed");
    assert_eq!(bad.body["errors"][0]["path"], "title");
    let unknown_monitor = app
        .call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(json!({"title": "x", "impact": "major", "monitors": [Uuid::now_v7()]})),
        )
        .await;
    unknown_monitor.assert_problem(422, "validation-failed");
    assert_eq!(unknown_monitor.body["errors"][0]["path"], "monitors");
    app.call(
        "POST",
        "/api/v1/incidents",
        &[],
        Some(json!({"title": "x", "impact": "huge", "monitors": [m]})),
    )
    .await
    .assert_problem(422, "validation-failed");
    app.call(
        "POST",
        &format!("{one}/updates"),
        &[],
        Some(json!({"progress": "monitoring", "message": "m", "surprise": 1})),
    )
    .await
    .assert_problem(422, "validation-failed");
    app.call(
        "POST",
        "/api/v1/incidents",
        &[],
        Some(json!({"title": "x".repeat(20_000), "impact": "major", "monitors": [m]})),
    )
    .await
    .assert_problem(413, "payload-too-large");
}

#[tokio::test]
async fn incident_listing_pages_by_cursor() {
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let mut all = Vec::new();
    for n in 0..3 {
        all.push(id_of(
            &open_incident(&app, &m, &format!("incident {n}")).await,
        ));
    }
    all.sort();
    let first = app
        .call("GET", "/api/v1/incidents?limit=2", &[], None)
        .await;
    let first = ok(&first);
    assert_eq!(ids(first).len(), 2);
    let cursor = first["next_cursor"].as_str().unwrap().to_string();
    let second = app
        .call(
            "GET",
            &format!("/api/v1/incidents?limit=2&cursor={cursor}"),
            &[],
            None,
        )
        .await;
    let second = ok(&second);
    assert_eq!(ids(second).len(), 1);
    assert_eq!(second["next_cursor"], Value::Null);
    let seen: Vec<String> = ids(first).into_iter().chain(ids(second)).collect();
    assert_eq!(seen, all, "id order, no repeats");
    app.call("GET", "/api/v1/incidents?cursor=garbage", &[], None)
        .await
        .assert_problem(400, "invalid-request");
    // Another listing's cursor is rejected.
    app.create(monitor("db")).await;
    let monitors = app.call("GET", "/api/v1/monitors?limit=1", &[], None).await;
    let foreign = monitors.body["next_cursor"].as_str().unwrap().to_string();
    app.call(
        "GET",
        &format!("/api/v1/incidents?cursor={foreign}"),
        &[],
        None,
    )
    .await
    .assert_problem(400, "invalid-request");
}

#[tokio::test]
async fn automatic_and_merged_incidents_are_shown_without_probe_text() {
    let app = test_app();
    let m = monitor_id(7);
    let detected = |n, incident, clock| {
        AlertingWrite::InsertIncidentEvent(incident_event(
            n,
            incident,
            clock,
            IncidentChange::Detected(Detected {
                state: "down".into(),
                reason: "rule_met".into(),
            }),
        ))
    };
    put(
        &app,
        vec![
            AlertingWrite::InsertIncident(incident_identity(1, Some(7))),
            detected(1, 1, 1_100),
            AlertingWrite::InsertIncident(incident_identity(2, Some(7))),
            detected(2, 2, 1_200),
            AlertingWrite::InsertIncidentEvent(incident_event(
                3,
                2,
                1_300,
                IncidentChange::Merged(MergedInto {
                    into: incident_id(1),
                }),
            )),
        ],
    )
    .await;
    app.projection.refresh().await.unwrap();

    let one = app
        .call(
            "GET",
            &format!("/api/v1/incidents/{}", incident_id(1)),
            &[],
            None,
        )
        .await;
    let i = ok(&one);
    assert_eq!(i["kind"], "auto");
    assert_eq!(i["monitor_id"], m.to_string());
    assert_eq!(i["monitors"], json!([m.to_string()]));
    assert_eq!(i["title"], Value::Null, "automatic incidents have no title");
    assert_eq!(i["lifecycle"], "provisional");
    assert!(i["detected_at"].as_str().is_some());
    assert_eq!(i["events"][0]["kind"], "detected");
    assert_eq!(i["events"][0]["state"], "down");
    assert_eq!(i["events"][0]["reason"], "rule_met");

    let merged = app
        .call(
            "GET",
            &format!("/api/v1/incidents/{}", incident_id(2)),
            &[],
            None,
        )
        .await;
    assert_eq!(ok(&merged)["lifecycle"], "merged");
    assert_eq!(merged.body["merged_into"], incident_id(1).to_string());
    app.call(
        "POST",
        &format!("/api/v1/incidents/{}/acknowledge", incident_id(2)),
        &[],
        None,
    )
    .await
    .assert_problem(409, "incident-merged");

    let default = app
        .call("GET", "/api/v1/incidents?kind=auto&state=all", &[], None)
        .await;
    assert_eq!(ids(ok(&default)).len(), 1);
    let with = app
        .call(
            "GET",
            "/api/v1/incidents?kind=auto&state=all&include_merged=true",
            &[],
            None,
        )
        .await;
    assert_eq!(ids(ok(&with)).len(), 2);
    let by_monitor = app
        .call("GET", &format!("/api/v1/incidents?monitor={m}"), &[], None)
        .await;
    assert_eq!(ids(ok(&by_monitor)).len(), 1);

    // A resolved automatic incident reports who resolved it.
    put(
        &app,
        vec![AlertingWrite::InsertIncidentEvent(incident_event(
            4,
            1,
            1_400,
            IncidentChange::Resolved(Resolution {
                by: ResolvedBy::Auto,
                message: None,
            }),
        ))],
    )
    .await;
    app.projection.refresh().await.unwrap();
    let resolved = app
        .call(
            "GET",
            &format!("/api/v1/incidents/{}", incident_id(1)),
            &[],
            None,
        )
        .await;
    assert_eq!(ok(&resolved)["resolved_by"], "auto");
}

/// A merge sorts right after the duplicate's opening, before its own confirmation: the
/// duplicate still shows that it was confirmed (and so announced), as merged.
#[tokio::test]
async fn a_merged_duplicate_shows_that_it_was_announced() {
    let app = test_app();
    let at = |n: u128, incident: u128, clock: i64, change: IncidentChange| {
        AlertingWrite::InsertIncidentEvent(incident_event(n, incident, clock, change))
    };
    let detected = || {
        IncidentChange::Detected(Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        })
    };
    put(
        &app,
        vec![
            AlertingWrite::InsertIncident(incident_identity(1, Some(7))),
            at(1, 1, 1_001, detected()),
            AlertingWrite::InsertIncident(incident_identity(2, Some(7))),
            at(2, 2, 1_002, detected()),
            at(
                3,
                2,
                1_003,
                IncidentChange::Merged(MergedInto {
                    into: incident_id(1),
                }),
            ),
            at(4, 2, 61_002, IncidentChange::Confirmed),
        ],
    )
    .await;
    app.projection.refresh().await.unwrap();
    let one = app
        .call(
            "GET",
            &format!("/api/v1/incidents/{}", incident_id(2)),
            &[],
            None,
        )
        .await;
    let dup = ok(&one);
    assert_eq!(dup["lifecycle"], "merged");
    assert_eq!(dup["merged_into"], incident_id(1).to_string());
    assert_eq!(dup["confirmed_at"], "1970-01-01T00:01:01.002Z");
    let listed = app
        .call(
            "GET",
            "/api/v1/incidents?kind=auto&state=all&include_merged=true",
            &[],
            None,
        )
        .await;
    let listed = ok(&listed)["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == incident_id(2).to_string())
        .cloned()
        .unwrap();
    assert_eq!(listed["lifecycle"], "merged");
    assert_eq!(listed["confirmed_at"], "1970-01-01T00:01:01.002Z");
}

#[tokio::test]
async fn maintenance_routes_round_trip() {
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let now = now_ms();
    let window = |from: i64, to: i64| {
        json!({"title": "Database upgrade", "monitors": [m],
            "starts_at": at(from), "ends_at": at(to), "message": "Planned"})
    };
    let key = [("idempotency-key", "maint-1")];
    let body = window(now + HOUR, now + 2 * HOUR);
    let created = app
        .call("POST", "/api/v1/maintenance", &key, Some(body.clone()))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let id = id_of(&created.body);
    assert_eq!(
        created.header("location"),
        Some(format!("/api/v1/incidents/{id}").as_str())
    );
    let c = &created.body;
    assert_eq!(c["kind"], "maintenance");
    assert_eq!(c["title"], "Database upgrade");
    assert_eq!(c["phase"], "scheduled");
    assert_eq!(c["window"]["starts_at"].as_str().unwrap().len(), 24);
    assert_eq!(kinds(c), ["scheduled"]);
    let replay = app
        .call("POST", "/api/v1/maintenance", &key, Some(body))
        .await;
    assert_eq!(replay.status, StatusCode::OK);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(id_of(&replay.body), id);

    // Listed through the incidents listing.
    let listed = app
        .call("GET", "/api/v1/incidents?kind=maintenance", &[], None)
        .await;
    assert_eq!(ok(&listed)["items"][0]["phase"], "scheduled");
    let one = format!("/api/v1/maintenance/{id}");

    // A new window replaces every field.
    let mut moved = window(now - HOUR, now + HOUR);
    moved["title"] = json!("Database upgrade (moved)");
    let moved = app.call("PUT", &one, &[], Some(moved)).await;
    let r = ok(&moved);
    assert_eq!(r["title"], "Database upgrade (moved)");
    assert_eq!(r["phase"], "in_progress");
    assert_eq!(kinds(r), ["scheduled", "scheduled"]);

    // Actions that do not apply to maintenance, and a window that is not one.
    app.call(
        "POST",
        &format!("/api/v1/incidents/{id}/acknowledge"),
        &[],
        None,
    )
    .await
    .assert_problem(409, "not-applicable-to-maintenance");
    let manual = id_of(&open_incident(&app, &m, "manual").await);
    app.call(
        "PUT",
        &format!("/api/v1/maintenance/{manual}"),
        &[],
        Some(window(now + HOUR, now + 2 * HOUR)),
    )
    .await
    .assert_problem(409, "not-maintenance");
    app.call(
        "POST",
        &format!("/api/v1/maintenance/{manual}/cancel"),
        &[],
        None,
    )
    .await
    .assert_problem(409, "not-maintenance");

    let cancelled = app.call("POST", &format!("{one}/cancel"), &[], None).await;
    assert_eq!(ok(&cancelled)["phase"], "cancelled");
    assert_eq!(cancelled.body["lifecycle"], "resolved");
    assert_eq!(kinds(&cancelled.body).last().unwrap(), "cancelled");
    app.call("POST", &format!("{one}/cancel"), &[], None)
        .await
        .assert_problem(409, "maintenance-ended");
    app.call("PUT", &one, &[], Some(window(now + HOUR, now + 2 * HOUR)))
        .await
        .assert_problem(409, "maintenance-ended");

    // Mistakes.
    let past = app
        .call(
            "POST",
            "/api/v1/maintenance",
            &[],
            Some(window(now - 3 * HOUR, now - 2 * HOUR)),
        )
        .await;
    past.assert_problem(422, "validation-failed");
    assert_eq!(past.body["errors"][0]["path"], "window");
    let mut not_a_time = window(now + HOUR, now + 2 * HOUR);
    not_a_time["starts_at"] = json!("next tuesday");
    let not_a_time = app
        .call("POST", "/api/v1/maintenance", &[], Some(not_a_time))
        .await;
    not_a_time.assert_problem(422, "validation-failed");
    assert_eq!(not_a_time.body["errors"][0]["path"], "starts_at");
    app.call(
        "PUT",
        &format!("/api/v1/maintenance/{}", Uuid::now_v7()),
        &[],
        Some(window(now + HOUR, now + 2 * HOUR)),
    )
    .await
    .assert_problem(404, "not-found");
}

fn slack(name: &str, url_ref: &str) -> Value {
    json!({"name": name, "enabled": true,
        "target": {"type": "slack", "url_ref": url_ref}, "monitors": "all"})
}

#[tokio::test]
async fn channel_routes_never_return_secrets() {
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let key = [("idempotency-key", "chan-1")];
    let channels = "/api/v1/notification-channels";

    let created = app
        .call("POST", channels, &key, Some(slack("ops", "ops-slack")))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let id = id_of(&created.body);
    let etag = created.header("etag").unwrap().to_string();
    assert_eq!(
        created.header("location"),
        Some(format!("{channels}/{id}").as_str())
    );
    let c = &created.body;
    assert_eq!(etag, format!("\"{}\"", c["etag"].as_str().unwrap()));
    assert_eq!(
        c["target"],
        json!({"type": "slack", "url_ref": "ops-slack"})
    );
    assert_eq!(c["monitors"], "all");
    assert_eq!(
        c["events"],
        json!(["opened", "resolved", "reopened", "maintenance"]),
        "events default"
    );
    assert_eq!(c["enabled"], true);
    assert_eq!(c["deliverable_by"], json!([]));
    assert!(c["created_at"].as_str().unwrap().ends_with('Z'));
    assert!(c["updated_at"].as_str().unwrap().ends_with('Z'));
    let replay = app
        .call("POST", channels, &key, Some(slack("ops", "ops-slack")))
        .await;
    assert_eq!(replay.status, StatusCode::OK, "{}", replay.text);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(id_of(&replay.body), id);
    app.call("POST", channels, &key, Some(slack("other", "ops-slack")))
        .await
        .assert_problem(422, "idempotency-key-reused");

    // A Slack or Discord webhook URL is the credential, so it cannot be sent at all.
    for target in [
        json!({"type": "slack", "url_ref": "ops-slack", "url": "https://hooks.slack.com/services/T0/B0/SECRET"}),
        json!({"type": "discord", "url": "https://discord.com/api/webhooks/1/SECRET"}),
        json!({"type": "slack", "url_ref": "ops-slack", "secret": "hunter2"}),
    ] {
        let r = app
            .call(
                "POST",
                channels,
                &[],
                Some(
                    json!({"name": "leaky", "enabled": true, "target": target, "monitors": "all"}),
                ),
            )
            .await;
        r.assert_problem(422, "validation-failed");
        assert!(
            !r.text.contains("SECRET") && !r.text.contains("hunter2"),
            "{}",
            r.text
        );
    }
    let bad_ref = app
        .call("POST", channels, &[], Some(slack("x", "Not A Ref")))
        .await;
    bad_ref.assert_problem(422, "validation-failed");
    assert_eq!(bad_ref.body["errors"][0]["path"], "url_ref");

    // Reads, with the ETag.
    let one = format!("{channels}/{id}");
    let got = app.call("GET", &one, &[], None).await;
    assert_eq!(ok(&got), c);
    assert_eq!(got.header("etag"), Some(etag.as_str()));
    let listed = app.call("GET", channels, &[], None).await;
    assert_eq!(ids(ok(&listed)), std::slice::from_ref(&id));
    assert_eq!(listed.body["items"][0], *c);

    // Replace and delete honour If-Match.
    let hook = json!({"name": "ops hook", "enabled": false,
        "target": {"type": "webhook", "url": "https://example.com/hook", "secret_ref": "hook-key"},
        "monitors": [m], "events": ["opened", "acknowledged"]});
    let stale = format!("\"{}\"", Uuid::now_v7());
    app.call("PUT", &one, &[("if-match", &stale)], Some(hook.clone()))
        .await
        .assert_problem(412, "precondition-failed");
    let replaced = app
        .call("PUT", &one, &[("if-match", &etag)], Some(hook.clone()))
        .await;
    let r = ok(&replaced);
    assert_eq!(r["name"], "ops hook");
    assert_eq!(r["target"]["secret_ref"], "hook-key");
    assert_eq!(r["monitors"], json!([m]));
    assert_eq!(r["events"], json!(["opened", "acknowledged"]));
    assert_ne!(replaced.header("etag"), Some(etag.as_str()));
    app.call("PUT", &one, &[("if-match", "garbage")], Some(hook.clone()))
        .await
        .assert_problem(400, "invalid-request");
    app.call("DELETE", &one, &[("if-match", &etag)], None)
        .await
        .assert_problem(412, "precondition-failed");
    // Without If-Match the write goes through, as for monitors.
    let again = app.call("PUT", &one, &[], Some(hook)).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.text);
    let current = again.header("etag").unwrap().to_string();
    let deleted = app
        .call("DELETE", &one, &[("if-match", &current)], None)
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text);
    app.call("GET", &one, &[], None)
        .await
        .assert_problem(404, "not-found");
    app.call("DELETE", &one, &[], None)
        .await
        .assert_problem(404, "not-found");
    app.call("GET", &format!("{channels}/nope"), &[], None)
        .await
        .assert_problem(400, "invalid-request");
}

#[tokio::test]
async fn channel_listing_pages_by_cursor() {
    let app = test_app();
    let channels = "/api/v1/notification-channels";
    let mut all = Vec::new();
    for n in 0..3 {
        let r = app
            .call("POST", channels, &[], Some(slack(&format!("c{n}"), "r")))
            .await;
        all.push(id_of(&r.body));
    }
    all.sort();
    let first = app
        .call("GET", &format!("{channels}?limit=2"), &[], None)
        .await;
    let cursor = ok(&first)["next_cursor"].as_str().unwrap().to_string();
    let second = app
        .call(
            "GET",
            &format!("{channels}?limit=2&cursor={cursor}"),
            &[],
            None,
        )
        .await;
    assert_eq!(ok(&second)["next_cursor"], Value::Null);
    let seen: Vec<String> = ids(&first.body)
        .into_iter()
        .chain(ids(&second.body))
        .collect();
    assert_eq!(seen, all);
    app.call("GET", &format!("{channels}?cursor=garbage"), &[], None)
        .await
        .assert_problem(400, "invalid-request");
}

#[tokio::test]
async fn notifications_list_and_retry() {
    let app = test_app();
    let channel = id_of(
        &app.call(
            "POST",
            "/api/v1/notification-channels",
            &[],
            Some(slack("ops", "ops-slack")),
        )
        .await
        .body,
    );
    // A test notification is queued, and a keyed replay queues the same one.
    let key = [("idempotency-key", "test-1")];
    let test_uri = format!("/api/v1/notification-channels/{channel}/test");
    let queued = app.call("POST", &test_uri, &key, None).await;
    assert_eq!(queued.status, StatusCode::CREATED, "{}", queued.text);
    let nid = queued.body["notification_id"].as_str().unwrap().to_string();
    let replay = app.call("POST", &test_uri, &key, None).await;
    assert_eq!(replay.status, StatusCode::OK, "{}", replay.text);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(replay.body["notification_id"], nid.as_str());
    app.call(
        "POST",
        &format!("/api/v1/notification-channels/{}/test", Uuid::now_v7()),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");

    let listed = app.call("GET", "/api/v1/notifications", &[], None).await;
    let items = ok(&listed)["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let n = &items[0];
    assert_eq!(n["id"], nid.as_str());
    assert_eq!(n["channel_id"], channel.as_str());
    assert_eq!(n["on"], "test");
    assert_eq!(n["incident_id"], Value::Null);
    assert_eq!(n["state"], "pending");
    assert_eq!(n["attempts"], 0);
    assert_eq!(n["last_detail"], Value::Null);
    assert!(n["next_attempt_at"].as_str().is_some());
    assert!(n["created_at"].as_str().unwrap().ends_with('Z'));

    // Not failed yet.
    app.call(
        "POST",
        &format!("/api/v1/notifications/{nid}/retry"),
        &[],
        None,
    )
    .await
    .assert_problem(409, "notification-not-failed");

    // A notification for an incident, on another channel, that ran out of attempts.
    let seeded = notification(0x51, 0xC0, now_ms() - 1_000);
    let seeded_id = seeded.notification_id.clone();
    put(
        &app,
        vec![
            AlertingWrite::InsertNotification(seeded),
            AlertingWrite::InsertAttempt(attempt(1, &seeded_id, now_ms() - 500, Outcome::Dead)),
        ],
    )
    .await;
    let dead = app
        .call("GET", "/api/v1/notifications?state=dead", &[], None)
        .await;
    let items = ok(&dead)["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], seeded_id.as_str());
    assert_eq!(items[0]["on"], "opened");
    assert_eq!(items[0]["incident_id"], incident_id(1).to_string());
    assert_eq!(items[0]["attempts"], 1);
    assert_eq!(items[0]["last_detail"], "status 503");
    assert_eq!(items[0]["next_attempt_at"], Value::Null);
    let by_channel = app
        .call(
            "GET",
            &format!("/api/v1/notifications?channel={}", doc_id(0xC0)),
            &[],
            None,
        )
        .await;
    assert_eq!(ids(ok(&by_channel)), [seeded_id.to_string()]);
    let nothing = app
        .call("GET", "/api/v1/notifications?state=delivered", &[], None)
        .await;
    assert!(ids(ok(&nothing)).is_empty());

    // Paging, oldest first.
    let page = app
        .call("GET", "/api/v1/notifications?limit=1", &[], None)
        .await;
    assert_eq!(ids(ok(&page)), [seeded_id.to_string()]);
    let cursor = page.body["next_cursor"].as_str().unwrap().to_string();
    let rest = app
        .call(
            "GET",
            &format!("/api/v1/notifications?limit=1&cursor={cursor}"),
            &[],
            None,
        )
        .await;
    assert_eq!(ids(ok(&rest)), std::slice::from_ref(&nid));
    assert_eq!(rest.body["next_cursor"], Value::Null);
    app.call("GET", "/api/v1/notifications?cursor=garbage", &[], None)
        .await
        .assert_problem(400, "invalid-request");
    app.call("GET", "/api/v1/notifications?state=bogus", &[], None)
        .await
        .assert_problem(400, "invalid-request");

    // Retry requeues the dead one.
    let retry = format!("/api/v1/notifications/{seeded_id}/retry");
    let requeued = app.call("POST", &retry, &[], None).await;
    let r = ok(&requeued);
    assert_eq!(r["state"], "pending");
    assert_eq!(r["attempts"], 2);
    app.call("POST", &retry, &[], None)
        .await
        .assert_problem(409, "notification-not-failed");
    app.call(
        "POST",
        &format!("/api/v1/notifications/{}/retry", "0".repeat(32)),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
    app.call("POST", "/api/v1/notifications/not-an-id/retry", &[], None)
        .await
        .assert_problem(400, "invalid-request");
}

/// The console's newest-first view, and its filter by event; oldest first stays the default.
#[tokio::test]
async fn notifications_list_newest_first_and_by_event() {
    let app = test_app();
    let now = now_ms();
    let rows = [
        notification(0x61, 0xC1, now - 3000),
        notification(0x62, 0xC1, now - 2000),
        notification(0x63, 0xC2, now - 1000),
    ];
    put(
        &app,
        rows.iter()
            .cloned()
            .map(AlertingWrite::InsertNotification)
            .collect(),
    )
    .await;
    let channel = id_of(
        &app.call(
            "POST",
            "/api/v1/notification-channels",
            &[],
            Some(slack("ops", "ops-slack")),
        )
        .await
        .body,
    );
    let queued = app
        .call(
            "POST",
            &format!("/api/v1/notification-channels/{channel}/test"),
            &[],
            None,
        )
        .await;
    assert_eq!(queued.status, StatusCode::CREATED, "{}", queued.text);
    let test = queued.body["notification_id"].as_str().unwrap().to_string();
    let id = |i: usize| rows[i].notification_id.to_string();
    let list = |query: &str| {
        let uri = format!("/api/v1/notifications?{query}");
        let app = &app;
        async move { app.call("GET", &uri, &[], None).await }
    };

    let oldest = [id(0), id(1), id(2), test.clone()];
    assert_eq!(ids(ok(&list("").await)), oldest, "oldest first by default");
    assert_eq!(ids(ok(&list("order=oldest").await)), oldest);

    // Newest first, page by page.
    let first = list("order=newest&limit=2").await;
    assert_eq!(ids(ok(&first)), [test.clone(), id(2)]);
    let newest_cursor = first.body["next_cursor"].as_str().unwrap().to_string();
    let rest = list(&format!("order=newest&limit=2&cursor={newest_cursor}")).await;
    assert_eq!(ids(ok(&rest)), [id(1), id(0)]);
    assert_eq!(rest.body["next_cursor"], Value::Null);

    // A cursor pages only in the order it came from.
    let oldest_cursor = list("limit=1").await.body["next_cursor"]
        .as_str()
        .unwrap()
        .to_string();
    for query in [
        format!("cursor={newest_cursor}"),
        format!("order=oldest&cursor={newest_cursor}"),
        format!("order=newest&cursor={oldest_cursor}"),
    ] {
        list(&query).await.assert_problem(400, "invalid-request");
    }

    // By event: a test send is followed with `on=test`.
    assert_eq!(ids(ok(&list("on=test").await)), std::slice::from_ref(&test));
    assert_eq!(
        ids(ok(&list("on=opened&order=newest").await)),
        [id(2), id(1), id(0)]
    );
    assert!(ids(ok(&list("on=resolved").await)).is_empty());
    for bad in ["on=bogus", "order=sideways", "on=", "order="] {
        list(bad).await.assert_problem(400, "invalid-request");
    }
}

/// A list shows an incident's latest word: the message of its newest `opened`, `update` or
/// `scheduled` event, the same text its detail shows.
#[tokio::test]
async fn incident_lists_carry_the_latest_message() {
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let item = |list: &Value, id: &str| {
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .cloned()
            .unwrap()
    };
    let listed = |query: &'static str| {
        let app = &app;
        async move {
            let r = app
                .call("GET", &format!("/api/v1/incidents?{query}"), &[], None)
                .await;
            ok(&r).clone()
        }
    };

    // A manual incident: its opening message, then its latest update's.
    let opened = app
        .call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(
                json!({"title": "Slow checkout", "impact": "minor", "monitors": [m],
                        "message": "Looking into it"}),
            ),
        )
        .await;
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.text);
    let id = id_of(&opened.body);
    assert_eq!(opened.body["message"], "Looking into it");
    assert_eq!(item(&listed("").await, &id)["message"], "Looking into it");
    let one = format!("/api/v1/incidents/{id}");
    let r = app
        .call(
            "POST",
            &format!("{one}/updates"),
            &[],
            Some(json!({"progress": "identified", "message": "A missing index"})),
        )
        .await;
    assert_eq!(ok(&r)["message"], "A missing index");
    assert_eq!(item(&listed("").await, &id)["message"], "A missing index");
    // A resolve's note is not part of it.
    let r = app
        .call(
            "POST",
            &format!("{one}/resolve"),
            &[],
            Some(json!({"message": "Index added"})),
        )
        .await;
    ok(&r);
    assert_eq!(
        item(&listed("state=all").await, &id)["message"],
        "A missing index"
    );
    let detail = app.call("GET", &one, &[], None).await;
    assert_eq!(ok(&detail)["message"], "A missing index");

    // Maintenance: the current window's message; a new window without one has none.
    let now = now_ms();
    let window = json!({"title": "Database upgrade", "monitors": [m],
        "starts_at": at(now + HOUR), "ends_at": at(now + 2 * HOUR),
        "message": "Postgres 18"});
    let created = app
        .call("POST", "/api/v1/maintenance", &[], Some(window.clone()))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let maint = id_of(&created.body);
    assert_eq!(
        item(&listed("kind=maintenance").await, &maint)["message"],
        "Postgres 18"
    );
    let mut moved = window;
    moved.as_object_mut().unwrap().remove("message");
    let r = app
        .call(
            "PUT",
            &format!("/api/v1/maintenance/{maint}"),
            &[],
            Some(moved),
        )
        .await;
    ok(&r);
    let listed_item = item(&listed("kind=maintenance").await, &maint);
    assert!(listed_item.get("message").is_none(), "{listed_item}");

    // Nothing said, no message.
    let quiet = id_of(&open_incident(&app, &m, "quiet").await);
    assert!(item(&listed("").await, &quiet).get("message").is_none());
}

#[tokio::test]
async fn untrusted_text_round_trips_and_optional_bodies_are_checked() {
    use axum::body::Body;
    use axum::http::Request;

    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let title = "x'); DROP TABLE incidents; -- \"q\" 😀 Ünï 中文";
    let created = open_incident(&app, &m, title).await;
    let got = app
        .call(
            "GET",
            &format!("/api/v1/incidents/{}", id_of(&created)),
            &[],
            None,
        )
        .await;
    assert_eq!(ok(&got)["title"], title, "byte-exact");
    let channel = app
        .call(
            "POST",
            "/api/v1/notification-channels",
            &[],
            Some(slack(title, "ops")),
        )
        .await;
    assert_eq!(channel.body["name"], title);

    // A resolve body may be left out, but a body that is sent must be a valid JSON note.
    let resolve = format!("/api/v1/incidents/{}/resolve", id_of(&created));
    let request = |content_type: Option<&str>, body: &'static str| {
        let mut b =
            Request::post(&resolve).header("authorization", format!("Bearer {}", common::TOKEN));
        if let Some(ct) = content_type {
            b = b.header("content-type", ct);
        }
        b.body(Body::from(body)).unwrap()
    };
    app.send(request(None, "not json"))
        .await
        .assert_problem(415, "unsupported-media-type");
    app.send(request(Some("application/json"), "{nope"))
        .await
        .assert_problem(400, "invalid-request");
    app.send(request(
        Some("application/json"),
        r#"{"message": "", "x": 1}"#,
    ))
    .await
    .assert_problem(422, "validation-failed");
    app.send(request(Some("application/json"), r#"{"message": ""}"#))
        .await
        .assert_problem(422, "validation-failed");
    let done = app.send(request(Some("application/json"), "{}")).await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text);
}

#[tokio::test]
async fn incidents_list_newest_first_and_pages_in_either_order() {
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    // Distinct opening times, whatever order the ids sort in.
    let mut opened = Vec::new();
    for n in 0..5 {
        opened.push(id_of(
            &open_incident(&app, &m, &format!("incident {n}")).await,
        ));
        app.advance(std::time::Duration::from_millis(5));
    }
    let newest: Vec<String> = opened.iter().rev().cloned().collect();
    let list = |query: String| {
        let app = &app;
        async move {
            app.call("GET", &format!("/api/v1/incidents?{query}"), &[], None)
                .await
        }
    };
    // The default is oldest first, as `order=oldest`.
    assert_eq!(ids(ok(&list(String::new()).await)), opened);
    assert_eq!(ids(ok(&list("order=oldest".into()).await)), opened);
    assert_eq!(ids(ok(&list("order=newest".into()).await)), newest);

    // Pages follow the order, with no gap or repeat.
    let mut seen = Vec::new();
    let mut cursor = String::new();
    loop {
        let page = list(format!("order=newest&limit=2{cursor}")).await;
        let page = ok(&page);
        seen.extend(ids(page));
        match page["next_cursor"].as_str() {
            Some(c) => cursor = format!("&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(seen, newest);

    // A cursor pages only in the order it came from; defaults and bad values.
    let first_new = list("order=newest&limit=2".into()).await;
    let new_cursor = ok(&first_new)["next_cursor"].as_str().unwrap().to_string();
    let first_old = list("limit=2".into()).await;
    let old_cursor = ok(&first_old)["next_cursor"].as_str().unwrap().to_string();
    for bad in [
        format!("order=oldest&cursor={new_cursor}"),
        format!("cursor={new_cursor}"),
        format!("order=newest&cursor={old_cursor}"),
        "order=sideways".to_string(),
        "order=".to_string(),
    ] {
        list(bad).await.assert_problem(400, "invalid-request");
    }
    assert_eq!(
        ids(ok(&list(format!("limit=2&cursor={old_cursor}")).await)),
        opened[2..4]
    );
}

#[tokio::test]
async fn maintenance_ends_by_the_clock_and_filters_by_phase() {
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let now = now_ms();
    let schedule = |title: &str, from: i64, to: i64| {
        let body =
            json!({"title": title, "monitors": [m], "starts_at": at(from), "ends_at": at(to)});
        let app = &app;
        async move {
            let r = app
                .call("POST", "/api/v1/maintenance", &[], Some(body))
                .await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
            r.body
        }
    };
    let later = schedule("later", now + 2 * HOUR, now + 3 * HOUR).await;
    let soon = schedule("soon", now + HOUR, now + 2 * HOUR).await;
    let cancelled = schedule("cancelled", now + 4 * HOUR, now + 5 * HOUR).await;
    app.call(
        "POST",
        &format!("/api/v1/maintenance/{}/cancel", id_of(&cancelled)),
        &[],
        None,
    )
    .await;
    let list = |query: &'static str| {
        let app = &app;
        async move {
            let r = app
                .call(
                    "GET",
                    &format!("/api/v1/incidents?kind=maintenance&{query}"),
                    &[],
                    None,
                )
                .await;
            ids(ok(&r))
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        }
    };
    let set = |incidents: &[&Value]| -> std::collections::BTreeSet<String> {
        incidents.iter().map(|v| id_of(v)).collect()
    };
    assert_eq!(list("phase=scheduled").await, set(&[&later, &soon]));
    assert_eq!(list("phase=cancelled").await, set(&[&cancelled]));
    assert_eq!(
        list("phase=cancelled&state=open").await,
        set(&[]),
        "an explicit state still applies"
    );
    assert_eq!(
        list("phase=in_progress,completed").await,
        set(&[]),
        "none has started"
    );
    // The cancelled window is already resolved; the others are open.
    assert_eq!(list("state=open").await, set(&[&later, &soon]));
    assert_eq!(list("state=resolved").await, set(&[&cancelled]));
    let one = |id: &str| format!("/api/v1/incidents/{id}");
    let got = app.call("GET", &one(&id_of(&cancelled)), &[], None).await;
    assert_eq!(ok(&got)["lifecycle"], "resolved");
    assert_eq!(ok(&got)["phase"], "cancelled");
    let cancel_event = got.body["events"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    // Resolved when the cancel was written (its ordering clock, within a few milliseconds of
    // the event's own time).
    let ms = |v: &Value| {
        v.as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_millisecond()
    };
    assert!((ms(&got.body["resolved_at"]) - ms(&cancel_event["at"])).abs() < 1000);
    let got = app.call("GET", &one(&id_of(&soon)), &[], None).await;
    assert_eq!(ok(&got)["lifecycle"], "open");
    assert_eq!(got.body["resolved_at"], Value::Null);

    let summary = || async {
        let r = app
            .call("GET", "/api/v1/incidents/summary", &[], None)
            .await;
        ok(&r).clone()
    };
    let s = summary().await;
    assert_eq!(s["open"]["total"], 2);
    assert_eq!(s["open"]["by_impact"]["none"], 2);
    assert_eq!(s["maintenance"], json!({"scheduled": 2, "in_progress": 0}));

    // 90 minutes later "soon" is under way; 150 minutes later it is over, "later" is under way.
    app.advance(std::time::Duration::from_secs(90 * 60));
    assert_eq!(list("phase=in_progress").await, set(&[&soon]));
    assert_eq!(
        summary().await["maintenance"],
        json!({"scheduled": 1, "in_progress": 1})
    );
    app.advance(std::time::Duration::from_secs(60 * 60));
    assert_eq!(list("phase=completed").await, set(&[&soon]));
    assert_eq!(
        list("phase=completed,cancelled").await,
        set(&[&soon, &cancelled])
    );
    assert_eq!(list("state=resolved").await, set(&[&soon, &cancelled]));
    assert_eq!(list("state=open").await, set(&[&later]));
    let got = app.call("GET", &one(&id_of(&soon)), &[], None).await;
    assert_eq!(ok(&got)["lifecycle"], "resolved");
    assert_eq!(got.body["resolved_at"], got.body["window"]["ends_at"]);
    assert_eq!(summary().await["open"]["total"], 1, "one window is left");
    app.call(
        "GET",
        "/api/v1/incidents?phase=in_progress,bogus",
        &[],
        None,
    )
    .await
    .assert_problem(400, "invalid-request");
    for bad in ["phase=", "phase=scheduled,", "phase=Scheduled"] {
        app.call("GET", &format!("/api/v1/incidents?{bad}"), &[], None)
            .await
            .assert_problem(400, "invalid-request");
    }
}

#[tokio::test]
async fn the_incident_summary_counts_open_incidents_by_impact_and_monitor() {
    let app = test_app();
    let a = id_of(&app.create(monitor("api")).await);
    let b = id_of(&app.create(monitor("db")).await);
    let open = |monitor: &str, impact: &str| {
        let body = json!({"title": "t", "impact": impact, "monitors": [monitor]});
        let app = &app;
        async move {
            let r = app.call("POST", "/api/v1/incidents", &[], Some(body)).await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
            id_of(&r.body)
        }
    };
    open(&a, "critical").await;
    open(&a, "minor").await;
    let resolved = open(&b, "major").await;
    open(&b, "major").await;
    app.call(
        "POST",
        &format!("/api/v1/incidents/{resolved}/resolve"),
        &[],
        None,
    )
    .await;
    let summary = |query: String| {
        let app = &app;
        async move {
            let r = app
                .call(
                    "GET",
                    &format!("/api/v1/incidents/summary{query}"),
                    &[],
                    None,
                )
                .await;
            ok(&r).clone()
        }
    };
    let all = summary(String::new()).await;
    assert_eq!(
        all["open"],
        json!({
            "total": 3,
            "by_impact": {"critical": 1, "major": 1, "minor": 1, "none": 0},
            "by_kind": {"auto": 0, "manual": 3, "maintenance": 0}
        })
    );
    assert_eq!(
        all["maintenance"],
        json!({"scheduled": 0, "in_progress": 0})
    );
    let for_b = summary(format!("?monitor={b}")).await;
    assert_eq!(for_b["open"]["total"], 1);
    assert_eq!(for_b["open"]["by_impact"]["major"], 1);
    // The summary agrees with the default listing.
    let listed = app
        .call("GET", &format!("/api/v1/incidents?monitor={b}"), &[], None)
        .await;
    assert_eq!(ids(ok(&listed)).len(), 1);
    let nobody = summary(format!("?monitor={}", Uuid::now_v7())).await;
    assert_eq!(nobody["open"]["total"], 0);

    // `summary` is its own route, and an incident id still reaches the incident.
    let one = app
        .call("GET", &format!("/api/v1/incidents/{resolved}"), &[], None)
        .await;
    assert_eq!(ok(&one)["id"], resolved.as_str());
    app.call("GET", "/api/v1/incidents/summary?monitor=nope", &[], None)
        .await
        .assert_problem(400, "invalid-request");
    // The summary is not a place to write.
    let post = app
        .call("POST", "/api/v1/incidents/summary", &[], Some(json!({})))
        .await;
    assert_ne!(post.status, StatusCode::OK, "{}", post.text);
}

#[tokio::test]
async fn an_incident_cursor_for_an_incident_this_node_lacks_is_refused_or_continues_by_its_time() {
    use base64::Engine;
    let app = test_app();
    let m = id_of(&app.create(monitor("api")).await);
    let first = id_of(&open_incident(&app, &m, "first").await);
    app.advance(std::time::Duration::from_millis(20));
    open_incident(&app, &m, "second").await;
    let cursor = |json: String| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json);
    let unknown = Uuid::now_v7();
    let list = |c: String| {
        let app = &app;
        async move {
            app.call("GET", &format!("/api/v1/incidents?cursor={c}"), &[], None)
                .await
        }
    };
    // An older cursor (no opening time) for an incident not held here cannot be placed: 400,
    // not an empty last page.
    let legacy = list(cursor(format!(r#"{{"v":1,"incident_after":"{unknown}"}}"#))).await;
    legacy.assert_problem(400, "invalid-request");
    // Waiting would not help (the cursor carries no time to place it by): no retry advice.
    assert_eq!(
        legacy.body["detail"],
        "this cursor names an incident this node doesn't hold; restart the listing"
    );
    // An older cursor for a known incident still works.
    let known = list(cursor(format!(r#"{{"v":1,"incident_after":"{first}"}}"#))).await;
    assert_eq!(ids(ok(&known)).len(), 1);
    // A cursor that carries the opening time continues without knowing the incident.
    let timed = list(cursor(format!(
        r#"{{"v":1,"incident_after":"{unknown}","opened_at":0}}"#
    )))
    .await;
    assert_eq!(
        ids(ok(&timed)).len(),
        2,
        "everything opened after the epoch"
    );
    // Pages issued by the API carry it.
    let page = app
        .call("GET", "/api/v1/incidents?limit=1", &[], None)
        .await;
    let issued = page.body["next_cursor"].as_str().unwrap();
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(issued)
        .unwrap();
    assert!(String::from_utf8(raw).unwrap().contains("opened_at"));
}

/// An announcement's notifications: listed by `announcement=<id>`, named by
/// `announcement_id`, and of the event `announcement`, which channels opt into.
#[tokio::test]
async fn notifications_filter_by_announcement() {
    use meshuptime_storage::contract::announcement_notification;
    let app = test_app();
    let now = now_ms();
    let rows = [
        announcement_notification(0x71, 0xA1, 0xC1, now - 3000),
        announcement_notification(0x71, 0xA1, 0xC2, now - 3000),
        announcement_notification(0x72, 0xA2, 0xC1, now - 2000),
        notification(0x73, 0xC1, now - 1000),
    ];
    put(
        &app,
        rows.iter()
            .cloned()
            .map(AlertingWrite::InsertNotification)
            .collect(),
    )
    .await;
    let list = |query: String| {
        let app = &app;
        async move {
            app.call("GET", &format!("/api/v1/notifications?{query}"), &[], None)
                .await
        }
    };
    let mut first: Vec<String> = rows[..2]
        .iter()
        .map(|n| n.notification_id.to_string())
        .collect();
    first.sort();
    let r = list(format!("announcement={}", doc_id(0xA1))).await;
    assert_eq!(ids(ok(&r)), first);
    for item in r.body["items"].as_array().unwrap() {
        assert_eq!(item["announcement_id"], doc_id(0xA1).to_string());
        assert_eq!(item["on"], "announcement");
        assert!(item.get("incident_id").is_none(), "{item}");
    }
    let narrow = list(format!(
        "announcement={}&channel={}",
        doc_id(0xA1),
        doc_id(0xC2)
    ))
    .await;
    assert_eq!(ids(ok(&narrow)), [rows[1].notification_id.to_string()]);
    assert_eq!(
        ids(ok(&list("on=announcement&order=newest".into()).await)),
        [
            rows[2].notification_id.to_string(),
            first[1].clone(),
            first[0].clone()
        ]
    );
    // An incident's row names no announcement.
    let all = list(String::new()).await;
    let incident = &ok(&all)["items"][3];
    assert!(incident.get("announcement_id").is_none(), "{incident}");
    assert!(incident["incident_id"].is_string());
    assert!(ids(ok(&list(format!("announcement={}", Uuid::now_v7())).await)).is_empty());
    list("announcement=not-a-uuid".into())
        .await
        .assert_problem(400, "invalid-request");

    // A channel opts in with `announcement`; it is not a default.
    let mut hook = slack("announcements", "ops-slack");
    hook["events"] = json!(["opened", "announcement"]);
    let created = app
        .call("POST", "/api/v1/notification-channels", &[], Some(hook))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    assert_eq!(created.body["events"], json!(["opened", "announcement"]));
    let defaults = app
        .call(
            "POST",
            "/api/v1/notification-channels",
            &[],
            Some(slack("defaults", "ops-slack")),
        )
        .await;
    assert_eq!(defaults.status, StatusCode::CREATED, "{}", defaults.text);
    assert!(
        !defaults.body["events"]
            .as_array()
            .unwrap()
            .contains(&json!("announcement"))
    );
}
