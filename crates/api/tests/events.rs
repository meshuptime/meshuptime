#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `GET /api/v1/events`: the node's live events over Server-Sent Events. Topics need their
//! read scope, `Last-Event-ID` replays from the ring, an idle stream gets a comment every 15 s,
//! a stream ends after an hour, once its credential is revoked, or when the node shuts down,
//! and a node serves at most 1000 streams at once, 100 per caller (`[streams]`).
//!
//! Time is paused in the tests that read streams: an idle runtime jumps to the next timer, so
//! "nothing else is pending" shows as the next frame being the 15 s heartbeat.

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use common::*;
use http_body_util::BodyExt;
use meshuptime_api::{NODE_HEADER, StreamSettings, openapi_doc};
use meshuptime_application::{
    EVENT_CLIENT_QUEUE, HealthSnapshot, MESH_POLL, Topic, WatchedHealth, health_source,
    incident_source, mesh_source,
};
use meshuptime_domain::auth::{Role, Scope};
use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::PeerView;
use meshuptime_domain::monitor::{
    Exclusion, HealthReason, HealthState, MonitorHealth, MonitorType, ProbeAssessment, ProbeVerdict,
};
use meshuptime_storage::StorageError;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const EVENTS: &str = "/api/v1/events";
const KEEP_ALIVE: &str = ": keep-alive";

/// An open event stream, read one frame (the lines before a blank line) at a time.
struct Stream {
    headers: HeaderMap,
    body: Body,
    buf: String,
}

impl Stream {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// The next frame, or `None` once the stream has ended.
    async fn frame(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let frame = self.buf[..end].to_string();
                self.buf.drain(..end + 2);
                return Some(frame);
            }
            match self.body.frame().await {
                Some(frame) => {
                    if let Ok(data) = frame.unwrap().into_data() {
                        self.buf.push_str(std::str::from_utf8(&data).unwrap());
                    }
                }
                None => {
                    assert!(self.buf.is_empty(), "a partial frame: {:?}", self.buf);
                    return None;
                }
            }
        }
    }

    /// The next frame, which must be an event: `(id, kind, data)`.
    async fn event(&mut self) -> (String, String, Value) {
        let frame = self.frame().await.expect("the stream ended");
        parse_event(&frame)
    }

    /// Frames until one that is not a heartbeat; how many heartbeats came before it.
    async fn past_heartbeats(&mut self) -> (Option<String>, usize) {
        let mut heartbeats = 0;
        loop {
            match self.frame().await {
                Some(f) if f == KEEP_ALIVE => heartbeats += 1,
                other => return (other, heartbeats),
            }
        }
    }
}

/// `id: …`, `event: …` and `data: <one line of JSON>`, in that order and nothing else.
fn parse_event(frame: &str) -> (String, String, Value) {
    let lines: Vec<&str> = frame.split('\n').collect();
    let [id, kind, data] = lines[..] else {
        panic!("not an event frame: {frame:?}");
    };
    (
        id.strip_prefix("id: ").expect(frame).to_string(),
        kind.strip_prefix("event: ").expect(frame).to_string(),
        serde_json::from_str(data.strip_prefix("data: ").expect(frame)).expect(frame),
    )
}

async fn open(app: &TestApp, who: As<'_>, uri: &str, headers: &[(&str, &str)]) -> Stream {
    let resp = app
        .respond(request_as(who, "GET", uri, headers, None))
        .await;
    let (parts, body) = resp.into_parts();
    if parts.status != StatusCode::OK {
        let bytes = body.collect().await.unwrap().to_bytes();
        panic!(
            "GET {uri}: {} {}",
            parts.status,
            String::from_utf8_lossy(&bytes)
        );
    }
    Stream {
        headers: parts.headers,
        body,
        buf: String::new(),
    }
}

fn control(name: &str) -> String {
    format!("event: {name}\ndata: {{}}")
}

#[tokio::test(start_paused = true)]
async fn events_arrive_at_once_in_id_order_in_the_documented_format() {
    let app = test_app();
    let mut s = open(
        &app,
        As::Bearer(TOKEN),
        EVENTS,
        &[("accept-encoding", "gzip, br")],
    )
    .await;
    assert_eq!(s.header("content-type"), Some("text/event-stream"));
    assert_eq!(s.header("cache-control"), Some("no-cache"));
    assert_eq!(s.header("x-accel-buffering"), Some("no"));
    assert_eq!(s.header("content-encoding"), None);
    assert_eq!(
        s.header(NODE_HEADER),
        Some(app.node_id.to_string().as_str())
    );

    let start = Instant::now();
    let a = app.events.publish(
        Topic::Health,
        "monitor.health",
        json!({"monitor_id": "m1", "state": "down"}),
    );
    assert_eq!(
        s.frame().await.unwrap(),
        format!(
            "id: {a}\nevent: monitor.health\ndata: {{\"monitor_id\":\"m1\",\"state\":\"down\"}}"
        )
    );
    assert_eq!(
        start.elapsed(),
        Duration::ZERO,
        "sent at once, not buffered"
    );

    let b = app.events.publish(
        Topic::Incidents,
        "incident.changed",
        json!({"incident_id": "i1", "note": "line one\nline two"}),
    );
    let c = app
        .events
        .publish(Topic::Mesh, "mesh.local", json!({"isolated": true}));
    assert_eq!(
        s.event().await,
        (
            b.to_string(),
            "incident.changed".to_string(),
            json!({"incident_id": "i1", "note": "line one\nline two"})
        )
    );
    assert_eq!(
        s.event().await,
        (
            c.to_string(),
            "mesh.local".to_string(),
            json!({"isolated": true})
        )
    );
    assert_eq!(s.frame().await.unwrap(), KEEP_ALIVE, "nothing else pending");
}

#[tokio::test(start_paused = true)]
async fn last_event_id_replays_exactly_the_missed_events() {
    let app = test_app();
    let ids: Vec<String> = (0..5)
        .map(|n| {
            app.events
                .publish(Topic::Health, "monitor.health", json!({"n": n}))
                .to_string()
        })
        .collect();

    // The header, as EventSource sends it when it reconnects.
    let mut s = open(
        &app,
        As::Bearer(TOKEN),
        EVENTS,
        &[("last-event-id", &ids[1])],
    )
    .await;
    for id in &ids[2..] {
        assert_eq!(&s.event().await.0, id);
    }
    let live = app
        .events
        .publish(Topic::Health, "monitor.health", json!({"n": 5}))
        .to_string();
    assert_eq!(s.event().await.0, live);
    assert_eq!(s.frame().await.unwrap(), KEEP_ALIVE);

    // The query parameter, for clients that cannot set headers.
    let mut q = open(
        &app,
        As::Bearer(TOKEN),
        &format!("{EVENTS}?last_event_id={}", ids[3]),
        &[],
    )
    .await;
    assert_eq!(q.event().await.0, ids[4]);
    assert_eq!(q.event().await.0, live);
    assert_eq!(q.frame().await.unwrap(), KEEP_ALIVE);

    // The header wins over the query parameter.
    let mut both = open(
        &app,
        As::Bearer(TOKEN),
        &format!("{EVENTS}?last_event_id={}", ids[0]),
        &[("last-event-id", &ids[3])],
    )
    .await;
    assert_eq!(both.event().await.0, ids[4]);
    assert_eq!(both.event().await.0, live);
    assert_eq!(both.frame().await.unwrap(), KEEP_ALIVE);
}

#[tokio::test(start_paused = true)]
async fn an_unknown_last_event_id_starts_with_resync_and_the_stream_goes_on() {
    let app = test_app();
    let first = app
        .events
        .publish(Topic::Health, "monitor.health", json!({}))
        .to_string();
    let boot = first.rsplit_once('-').unwrap().0.to_string();
    for last in [
        "nonsense".to_string(),
        format!("{}-1", Uuid::from_u128(0xD1FF)),
        format!("{boot}-99"),
    ] {
        let mut s = open(&app, As::Bearer(TOKEN), EVENTS, &[("last-event-id", &last)]).await;
        assert_eq!(s.frame().await.unwrap(), control("resync"), "{last}");
        let next = app
            .events
            .publish(Topic::Mesh, "mesh.local", json!({"isolated": false}));
        assert_eq!(s.event().await.0, next.to_string(), "{last}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_falls_behind_gets_resync_and_its_stream_ends() {
    let app = test_app();
    let mut slow = open(&app, As::Bearer(TOKEN), EVENTS, &[]).await;
    let mut reading = open(&app, As::Bearer(TOKEN), EVENTS, &[]).await;
    let mut ids = Vec::new();
    for n in 0..=EVENT_CLIENT_QUEUE {
        ids.push(
            app.events
                .publish(Topic::Health, "monitor.health", json!({"n": n})),
        );
        assert_eq!(reading.event().await.0, ids[n].to_string());
    }
    assert_eq!(slow.frame().await.unwrap(), control("resync"));
    assert_eq!(slow.frame().await, None);
    let next = app
        .events
        .publish(Topic::Health, "monitor.health", json!({}));
    assert_eq!(reading.event().await.0, next.to_string(), "others go on");
}

#[tokio::test]
async fn topics_and_their_scopes_are_checked_before_streaming() {
    let app = test_app();
    for uri in [EVENTS.to_string(), format!("{EVENTS}?topics=nope")] {
        app.call_as(As::Anonymous, "GET", &uri, &[], None)
            .await
            .assert_problem(401, "unauthorized");
    }
    for bad in ["nope", "health,nope", "", "health,", "Health", "health%20"] {
        let r = app
            .call("GET", &format!("{EVENTS}?topics={bad}"), &[], None)
            .await;
        r.assert_problem(400, "invalid-request");
    }

    let monitors_only = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    for (topics, missing) in [
        ("mesh", "mesh:read"),
        ("incidents", "incidents:read"),
        ("status_pages", "status_pages:read"),
        ("announcements", "announcements:read"),
        ("health,mesh", "mesh:read"),
        ("incidents,mesh,health", "incidents:read"),
    ] {
        let r = app
            .call_as(
                As::Bearer(&monitors_only),
                "GET",
                &format!("{EVENTS}?topics={topics}"),
                &[],
                None,
            )
            .await;
        r.assert_problem(403, "forbidden");
        assert_eq!(
            r.body["detail"],
            format!("requires `{missing}`"),
            "{topics}"
        );
    }
    let r = app
        .call_as(
            As::Bearer(&monitors_only),
            "GET",
            &format!("{EVENTS}?topics=health"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    // Without `topics`, a caller that may read none of them is told the first scope it lacks.
    let nodes_only = app.token_with(Role::Viewer, &[Scope::NodesRead]).await;
    let r = app
        .call_as(As::Bearer(&nodes_only), "GET", EVENTS, &[], None)
        .await;
    r.assert_problem(403, "forbidden");
    assert_eq!(r.body["detail"], "requires `monitors:read`");
}

#[tokio::test(start_paused = true)]
async fn without_topics_a_caller_gets_the_topics_it_may_read_and_no_other() {
    let app = test_app();
    let token = app
        .token_with(Role::Viewer, &[Scope::MonitorsRead, Scope::IncidentsRead])
        .await;
    let mut s = open(&app, As::Bearer(&token), EVENTS, &[]).await;
    let mut incidents_only = open(
        &app,
        As::Bearer(&token),
        &format!("{EVENTS}?topics=incidents"),
        &[],
    )
    .await;
    let session = app.session_for(Role::Viewer).await;
    let mut viewer = open(&app, session.as_(), EVENTS, &[]).await;

    let h0 = app
        .events
        .publish(Topic::Health, "monitor.health", json!({"n": 0}));
    let m = app
        .events
        .publish(Topic::Mesh, "mesh.local", json!({"isolated": true}));
    let h = app
        .events
        .publish(Topic::Health, "monitor.health", json!({"n": 1}));
    let i = app
        .events
        .publish(Topic::Incidents, "incidents.reload", json!({}));

    for id in [h0, h, i] {
        assert_eq!(s.event().await.0, id.to_string());
    }
    assert_eq!(s.frame().await.unwrap(), KEEP_ALIVE, "no mesh event");
    assert_eq!(incidents_only.event().await.0, i.to_string());
    assert_eq!(incidents_only.frame().await.unwrap(), KEEP_ALIVE);
    // A viewer's session may read every topic.
    for id in [h0, m, h, i] {
        assert_eq!(viewer.event().await.0, id.to_string());
    }

    // A replay leaves out what the caller may not read too.
    let mut resumed = open(
        &app,
        As::Bearer(&token),
        EVENTS,
        &[("last-event-id", &h0.to_string())],
    )
    .await;
    assert_eq!(resumed.event().await.0, h.to_string());
    assert_eq!(resumed.event().await.0, i.to_string());
    assert_eq!(resumed.frame().await.unwrap(), KEEP_ALIVE);
}

#[tokio::test(start_paused = true)]
async fn an_idle_stream_gets_a_comment_every_15_seconds() {
    let app = test_app();
    let mut s = open(&app, As::Bearer(TOKEN), EVENTS, &[]).await;
    let start = Instant::now();
    for n in 1..=4 {
        assert_eq!(s.frame().await.unwrap(), KEEP_ALIVE);
        assert_eq!(start.elapsed(), Duration::from_secs(15 * n));
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_ends_after_an_hour_with_end() {
    let app = test_app();
    // A browser session (all EventSource can send), still valid at every minute's re-check.
    let session = app.session_for(Role::Viewer).await;
    let mut s = open(&app, session.as_(), EVENTS, &[]).await;
    let start = Instant::now();
    let (last, heartbeats) = s.past_heartbeats().await;
    assert_eq!(last, Some(control("end")));
    assert_eq!(start.elapsed(), Duration::from_secs(3600));
    assert_eq!(heartbeats, 239, "every 15 s before the end");
    assert_eq!(s.frame().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_revoked_credential_ends_its_stream_at_the_next_check() {
    let app = test_app();

    // An API token deleted by an administrator.
    let token = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    let mut s = open(&app, As::Bearer(&token), EVENTS, &[]).await;
    let start = Instant::now();
    let listed = app
        .call("GET", "/api/v1/tokens?kind=personal", &[], None)
        .await;
    let id = listed.body["items"][0]["id"].as_str().unwrap().to_string();
    let r = app
        .call("DELETE", &format!("/api/v1/tokens/{id}"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    let (last, heartbeats) = s.past_heartbeats().await;
    assert_eq!(last, Some(control("revoked")));
    assert_eq!(start.elapsed(), Duration::from_secs(60));
    assert_eq!(heartbeats, 3);
    assert_eq!(s.frame().await, None);

    // Every session of a user, ended by an administrator.
    let session = app.session_for(Role::Viewer).await;
    let mut s = open(&app, session.as_(), EVENTS, &[]).await;
    let start = Instant::now();
    // The cutoff falls after the session started.
    app.advance(Duration::from_secs(1));
    let r = app
        .call(
            "POST",
            &format!("/api/v1/users/{}/sessions/revoke", session.user_id),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    let (last, _) = s.past_heartbeats().await;
    assert_eq!(last, Some(control("revoked")));
    assert_eq!(start.elapsed(), Duration::from_secs(60));
    assert_eq!(s.frame().await, None);

    // A bootstrap token, revoked by marking its row.
    let (id, generated) = app.generated_bootstrap().await;
    let mut s = open(&app, As::Bearer(&generated), EVENTS, &[]).await;
    let start = Instant::now();
    app.revoke_bootstrap(id).await;
    let (last, _) = s.past_heartbeats().await;
    assert_eq!(last, Some(control("revoked")));
    assert_eq!(start.elapsed(), Duration::from_secs(60));
    assert_eq!(s.frame().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_check_that_cannot_read_storage_ends_the_stream_without_revoking() {
    let app = test_app();
    let token = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    let mut s = open(&app, As::Bearer(&token), EVENTS, &[]).await;
    let start = Instant::now();
    // The check reads the credential: the identity store is the one down.
    app.auth_store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    let (last, _) = s.past_heartbeats().await;
    assert_eq!(last, Some(control("end")));
    assert_eq!(start.elapsed(), Duration::from_secs(60));
    assert_eq!(s.frame().await, None);
}

#[tokio::test(start_paused = true)]
async fn beyond_the_stream_limit_answers_429_until_a_stream_ends() {
    const MAX: usize = 20;
    let app = test_app_with(AppOptions {
        streams: StreamSettings {
            max_streams: MAX,
            per_principal: MAX,
            ..StreamSettings::default()
        },
        ..AppOptions::default()
    });
    let token = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    let mut revocable = open(&app, As::Bearer(&token), EVENTS, &[]).await;
    let mut held = Vec::new();
    for _ in 1..MAX {
        held.push(open(&app, As::Bearer(TOKEN), EVENTS, &[]).await);
    }
    let full = || async {
        let r = app.call("GET", EVENTS, &[], None).await;
        // Not a 503: a proxy that benches a node after a few 503s would take it out for all
        // traffic.
        r.assert_problem(429, "too-many-streams");
        assert_eq!(r.header("retry-after"), Some("10"));
    };
    full().await;

    // A client that goes away frees its slot.
    drop(held.pop());
    held.push(open(&app, As::Bearer(TOKEN), EVENTS, &[]).await);
    full().await;

    // So does a stream the server ends, while its client still holds the connection.
    let listed = app
        .call("GET", "/api/v1/tokens?kind=personal", &[], None)
        .await;
    let id = listed.body["items"][0]["id"].as_str().unwrap().to_string();
    app.call("DELETE", &format!("/api/v1/tokens/{id}"), &[], None)
        .await;
    assert_eq!(
        revocable.past_heartbeats().await.0,
        Some(control("revoked"))
    );
    assert_eq!(revocable.frame().await, None);
    held.push(open(&app, As::Bearer(TOKEN), EVENTS, &[]).await);
    full().await;

    // And so does the stream of a client that fell behind.
    for n in 0..=EVENT_CLIENT_QUEUE {
        app.events
            .publish(Topic::Health, "monitor.health", json!({"n": n}));
    }
    let behind = held.last_mut().unwrap();
    assert_eq!(behind.frame().await.unwrap(), control("resync"));
    assert_eq!(behind.frame().await, None);
    held.push(open(&app, As::Bearer(TOKEN), EVENTS, &[]).await);
    full().await;
}

#[tokio::test(start_paused = true)]
async fn one_caller_cannot_take_every_stream_slot() {
    const PER_PRINCIPAL: usize = 100;
    let app = test_app();
    let mut mine = Vec::new();
    for _ in 0..PER_PRINCIPAL {
        mine.push(open(&app, As::Bearer(TOKEN), EVENTS, &[]).await);
    }
    let r = app.call("GET", EVENTS, &[], None).await;
    r.assert_problem(429, "too-many-streams");
    assert_eq!(r.header("retry-after"), Some("10"));
    assert_eq!(
        r.body["detail"],
        "this caller holds as many event streams as it may on this node; close one or retry later"
    );

    // Another caller is not affected.
    let other = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    let mut theirs = open(&app, As::Bearer(&other), EVENTS, &[]).await;
    let e = app
        .events
        .publish(Topic::Health, "monitor.health", json!({}));
    assert_eq!(theirs.event().await.0, e.to_string());

    // A stream that ends gives its caller's slot back.
    drop(mine.pop());
    mine.push(open(&app, As::Bearer(TOKEN), EVENTS, &[]).await);
    app.call("GET", EVENTS, &[], None)
        .await
        .assert_problem(429, "too-many-streams");
}

#[tokio::test(start_paused = true)]
async fn stream_timings_come_from_the_settings() {
    let defaults = StreamSettings::default();
    assert_eq!((defaults.max_streams, defaults.per_principal), (1000, 100));
    let app = test_app_with(AppOptions {
        streams: StreamSettings {
            lifetime: Duration::from_secs(120),
            keepalive: Duration::from_secs(5),
            recheck: Duration::from_secs(30),
            ..StreamSettings::default()
        },
        ..AppOptions::default()
    });
    let mut s = open(&app, As::Bearer(TOKEN), EVENTS, &[]).await;
    let start = Instant::now();
    for n in 1..=3 {
        assert_eq!(s.frame().await.unwrap(), KEEP_ALIVE);
        assert_eq!(start.elapsed(), Duration::from_secs(5 * n));
    }
    let (last, heartbeats) = s.past_heartbeats().await;
    assert_eq!(last, Some(control("end")));
    assert_eq!(start.elapsed(), Duration::from_secs(120));
    assert_eq!(heartbeats, 20, "every 5 s until the end at 120 s");

    let token = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    let mut s = open(&app, As::Bearer(&token), EVENTS, &[]).await;
    let start = Instant::now();
    let listed = app
        .call("GET", "/api/v1/tokens?kind=personal", &[], None)
        .await;
    let id = listed.body["items"][0]["id"].as_str().unwrap().to_string();
    app.call("DELETE", &format!("/api/v1/tokens/{id}"), &[], None)
        .await;
    assert_eq!(s.past_heartbeats().await.0, Some(control("revoked")));
    assert_eq!(
        start.elapsed(),
        Duration::from_secs(30),
        "checked again at 30 s"
    );
}

#[tokio::test(start_paused = true)]
async fn closing_ends_every_stream_at_once_with_end() {
    let app = test_app();
    let mut token = open(&app, As::Bearer(TOKEN), EVENTS, &[]).await;
    let session = app.session_for(Role::Viewer).await;
    let mut browser = open(&app, session.as_(), EVENTS, &[]).await;
    assert_eq!(app.streams.open(), 2);
    let start = Instant::now();
    app.streams.close();
    for s in [&mut token, &mut browser] {
        assert_eq!(s.frame().await, Some(control("end")));
        assert_eq!(s.frame().await, None);
    }
    assert_eq!(start.elapsed(), Duration::ZERO, "at once");
    drop((token, browser));
    assert_eq!(app.streams.open(), 0, "their slots are free");

    // A stream opened while the node shuts down ends as soon as it starts.
    let mut late = open(&app, As::Bearer(TOKEN), EVENTS, &[]).await;
    assert_eq!(late.frame().await, Some(control("end")));
    assert_eq!(late.frame().await, None);
}

fn watched(name: &str, state: HealthState, reason: Option<HealthReason>) -> WatchedHealth {
    WatchedHealth {
        name: name.into(),
        monitor_type: MonitorType::Tcp,
        revision_id: RevisionId::from_uuid(Uuid::from_u128(0x500)),
        health: MonitorHealth {
            state,
            reason,
            counted: 2,
            failing: 1,
            last_run: None,
            // Probe detail is for `/monitors/{id}/health`, never for events.
            probes: vec![
                ProbeAssessment {
                    node_id: NodeId::from_uuid(Uuid::from_u128(0x1)),
                    region: "probe-region-secret".into(),
                    verdict: ProbeVerdict::Down,
                    observed_at_ms: 1_800_000_000_000,
                    latency_ms: Some(4321),
                    message: "connect ECONNREFUSED 10.9.8.7:5432".into(),
                    excluded: None,
                },
                ProbeAssessment {
                    node_id: NodeId::from_uuid(Uuid::from_u128(0x2)),
                    region: "eu".into(),
                    verdict: ProbeVerdict::ProbeError,
                    observed_at_ms: 1_800_000_000_000,
                    latency_ms: None,
                    message: "resolver at 192.0.2.53 timed out".into(),
                    excluded: Some(Exclusion::ProbeError),
                },
            ],
        },
        operational_since_ms: None,
        down_since_ms: Some(1_800_000_000_000),
    }
}

fn snapshot(at_ms: i64, monitors: Vec<(u128, WatchedHealth)>) -> Arc<HealthSnapshot> {
    Arc::new(HealthSnapshot {
        at_ms,
        monitors: monitors
            .into_iter()
            .map(|(n, w)| (MonitorId::from_uuid(Uuid::from_u128(n)), w))
            .collect(),
    })
}

#[tokio::test(start_paused = true)]
async fn health_events_carry_the_public_summary_and_no_probe_detail() {
    let app = test_app();
    let (health, watcher) = watch::channel(Arc::new(HealthSnapshot::default()));
    let cancel = CancellationToken::new();
    tokio::spawn(health_source(watcher, app.events.clone(), cancel.clone()));
    let mut s = open(
        &app,
        As::Bearer(TOKEN),
        &format!("{EVENTS}?topics=health"),
        &[],
    )
    .await;
    health
        .send(snapshot(
            1_800_000_000_000,
            vec![(
                7,
                watched("db", HealthState::Down, Some(HealthReason::ProbeErrors)),
            )],
        ))
        .unwrap();
    let frame = s.frame().await.unwrap();
    let (_, kind, data) = parse_event(&frame);
    assert_eq!(kind, "monitor.health");
    let keys: BTreeSet<&str> = data
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "monitor_id",
            "name",
            "state",
            "reason",
            "counted",
            "failing",
            "at"
        ])
    );
    assert_eq!(data["state"], "down");
    assert_eq!(data["reason"], "probe_errors");
    for secret in [
        "ECONNREFUSED",
        "10.9.8.7",
        "192.0.2.53",
        "probe-region-secret",
        "4321",
        "probes",
    ] {
        assert!(!frame.contains(secret), "{secret} leaked: {frame}");
    }
    cancel.cancel();
}

/// Validates `data` against component schema `name`, and checks that it carries no property
/// the schema does not document.
fn assert_schema(doc: &Value, name: &str, data: &Value) {
    let schema = &doc["components"]["schemas"][name];
    assert!(schema.is_object(), "no component schema {name}");
    let registry = jsonschema::Registry::new()
        .add(
            "urn:meshuptime:openapi",
            jsonschema::Resource::from_contents(doc.clone()),
        )
        .unwrap()
        .prepare()
        .unwrap();
    let validator = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({"$ref": format!("urn:meshuptime:openapi#/components/schemas/{name}")}))
        .unwrap();
    let errors: Vec<String> = validator
        .iter_errors(data)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{name}: {errors:#?}\ndata: {data}");
    let documented = schema["properties"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    for key in data.as_object().unwrap().keys() {
        assert!(
            documented.contains_key(key),
            "{name} does not document `{key}`: {data}"
        );
    }
}

/// The schema each event kind's `data` is documented by.
fn schema_of(kind: &str) -> &'static str {
    match kind {
        "monitor.health" => "HealthEvent",
        "monitor.removed" => "MonitorRemovedEvent",
        "health.reload" => "HealthReloadEvent",
        "incident.changed" => "IncidentChangedEvent",
        "incidents.reload" => "IncidentsReloadEvent",
        "mesh.member" => "MeshMemberEvent",
        "mesh.local" => "MeshLocalEvent",
        "status_page.changed" => "StatusPageChangedEvent",
        "status_page.removed" => "StatusPageRemovedEvent",
        "status_pages.reload" => "StatusPagesReloadEvent",
        "announcement.changed" => "AnnouncementChangedEvent",
        "announcement.removed" => "AnnouncementRemovedEvent",
        "announcements.reload" => "AnnouncementsReloadEvent",
        other => panic!("undocumented event kind {other}"),
    }
}

#[tokio::test(start_paused = true)]
async fn page_and_announcement_streams_follow_committed_views_and_the_clock() {
    use meshuptime_application::Clock;
    use meshuptime_domain::time::TimestampMs;
    let app = test_app();
    let doc = serde_json::to_value(openapi_doc()).unwrap();
    let cancel = CancellationToken::new();
    let source = tokio::spawn(
        app.board
            .status_page_source(app.events.clone(), cancel.clone()),
    );
    let mut stream = open(
        &app,
        As::Bearer(TOKEN),
        "/api/v1/events?topics=status_pages,announcements",
        &[],
    )
    .await;
    let monitor = app.create(monitor("edge")).await;
    let page = app.call("POST","/api/v1/status-pages",&[],Some(json!({
        "slug":"edge","title":"Edge","public":true,"sections":[{"name":"API","components":[{"name":"Edge","monitor_id":monitor["id"]}]}]
    }))).await;
    assert_eq!(page.status, StatusCode::CREATED);
    app.compute_status_pages().await;
    assert_eq!(
        stream.frame().await.as_deref(),
        Some(KEEP_ALIVE),
        "the first pass only establishes a baseline"
    );
    app.advance(Duration::from_secs(70));
    app.compute_status_pages().await;
    assert_eq!(
        stream.frame().await.as_deref(),
        Some(KEEP_ALIVE),
        "uptime-only changes do not invalidate views"
    );
    let starts = TimestampMs(app.clock.now().0 + 90_000).to_rfc3339();
    let ann = app.call("POST","/api/v1/announcements",&[],Some(json!({
        "title":"News","body":"Public text","severity":"info","pages":"all","published":true,"starts_at":starts
    }))).await;
    assert_eq!(ann.status, StatusCode::CREATED);
    app.compute_status_pages().await;
    let (_, kind, scheduled) = stream.event().await;
    assert_eq!(kind, "announcement.changed");
    assert_schema(&doc, schema_of(&kind), &scheduled);
    assert_eq!(scheduled["state"], "scheduled");
    app.advance(Duration::from_secs(91));
    app.compute_status_pages().await;
    for (want, id) in [
        ("status_page.changed", &page.body["id"]),
        ("announcement.changed", &ann.body["id"]),
    ] {
        let (_, kind, payload) = stream.event().await;
        assert_eq!(kind, want);
        assert_eq!(&payload["id"], id);
        assert_schema(&doc, schema_of(&kind), &payload);
        if want == "announcement.changed" {
            assert_eq!(payload["state"], "active");
        }
    }
    for r in [&ann, &page] {
        assert_eq!(
            app.call(
                "DELETE",
                r.header("location").unwrap(),
                &[("if-match", r.header("etag").unwrap())],
                None
            )
            .await
            .status,
            StatusCode::NO_CONTENT
        );
    }
    app.compute_status_pages().await;
    for want in ["status_page.removed", "announcement.removed"] {
        let (_, kind, payload) = stream.event().await;
        assert_eq!(kind, want);
        assert_schema(&doc, schema_of(&kind), &payload);
    }
    cancel.cancel();
    source.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn what_the_sources_send_matches_the_documented_schemas() {
    let doc = serde_json::to_value(openapi_doc()).unwrap();
    let app = test_app();
    let cancel = CancellationToken::new();
    let (health, watcher) = watch::channel(Arc::new(HealthSnapshot::default()));
    tokio::spawn(health_source(watcher, app.events.clone(), cancel.clone()));
    tokio::spawn(incident_source(
        app.projection.clone(),
        app.events.clone(),
        cancel.clone(),
    ));
    app.projection.refresh().await.unwrap();
    {
        let mut view = app.mesh.0.lock().unwrap();
        view.local_isolated = true;
        view.peers = vec![PeerView {
            node_id: NodeId::from_uuid(Uuid::from_u128(0xB)),
            name: "node-b".into(),
            region: "eu-west".into(),
            liveness: Liveness::Suspect,
            since_change_ms: Some(1500),
            skew_estimate_ms: Some(2),
            ready: Some(true),
            app_version: "0.1.0".into(),
            schema_version: 1,
        }];
    }
    // Subscribed before the mesh source's first tick, which publishes the view it starts with.
    let mut s = open(&app, As::Bearer(TOKEN), EVENTS, &[]).await;
    tokio::spawn(mesh_source(
        app.mesh.clone(),
        MESH_POLL,
        app.events.clone(),
        cancel.clone(),
    ));

    let api = || watched("api", HealthState::Unknown, Some(HealthReason::Stale));
    health
        .send(snapshot(
            1_800_000_000_000,
            vec![(1, watched("db", HealthState::Down, None)), (2, api())],
        ))
        .unwrap();
    let monitor_id = app.create(monitor("web")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = app
        .call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(json!({"title": "web is slow", "impact": "minor", "monitors": [monitor_id]})),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);

    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for _ in 0..40 {
        let frame = s.frame().await.unwrap();
        if frame == KEEP_ALIVE {
            continue;
        }
        let (_, kind, data) = parse_event(&frame);
        assert_schema(&doc, schema_of(&kind), &data);
        let n = seen.entry(kind.clone()).or_default();
        *n += 1;
        match (kind.as_str(), *n) {
            // Once a peer appeared, it leaves the view.
            ("mesh.member", 1) => app.mesh.0.lock().unwrap().peers.clear(),
            // Once both monitors were reported, one is deleted.
            ("monitor.health", 2) => {
                health
                    .send(snapshot(1_800_000_060_000, vec![(2, api())]))
                    .unwrap();
            }
            _ => {}
        }
        if seen.len() == 5 && seen["mesh.member"] == 2 {
            break;
        }
    }
    assert_eq!(
        seen.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "incident.changed",
            "mesh.local",
            "mesh.member",
            "monitor.health",
            "monitor.removed"
        ],
        "{seen:?}"
    );
    assert_eq!(seen["mesh.member"], 2, "appeared, then left");
    assert_eq!(seen["monitor.health"], 2);
    // Clients are asked to reload incidents only when the hub's feed lagged, and health only
    // when one snapshot changed more than 128 monitors.
    assert_schema(&doc, schema_of("incidents.reload"), &json!({}));
    assert_schema(&doc, schema_of("health.reload"), &json!({}));
    cancel.cancel();
}
