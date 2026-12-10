#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Monitor health, this node's history, and heartbeat pings over HTTP.

mod common;

use axum::http::StatusCode;
use common::{As, monitor, test_app};
use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
use meshuptime_domain::monitor::{ProbeState, ProbeVerdict};
use meshuptime_storage::{MonitoringState, MonitoringWrite};
use serde_json::json;
use uuid::Uuid;

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// A monitor every node checks, so health is the vote across nodes (the API default is one runner).
fn all_eligible(name: &str) -> serde_json::Value {
    let mut body = monitor(name);
    body["policy"] = json!({"mode": "all_eligible"});
    body
}

fn uuid(v: &serde_json::Value) -> Uuid {
    v.as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn health_reflects_every_probe_nodes_verdict() {
    let app = test_app();
    let created = app.create(all_eligible("api")).await;
    let id = uuid(&created["id"]);
    let revision = uuid(&created["revision"]["id"]);
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/health"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        (r.body["state"].as_str(), r.body["reason"].as_str()),
        (Some("unknown"), Some("no_observations"))
    );

    // What the monitor probes, as the API stored it.
    let written: meshuptime_api::dto::monitor::MonitorWrite =
        serde_json::from_value(all_eligible("api")).unwrap();
    let fingerprint = meshuptime_domain::monitor::probe_fingerprint(
        &meshuptime_domain::monitor::MonitorSpec::from(written),
    );
    let state = |node: u128, verdict| {
        MonitoringWrite::PutProbeState(ProbeState {
            monitor_id: MonitorId::from_uuid(id),
            node_id: NodeId::from_uuid(Uuid::from_u128(node)),
            region: "eu-west".into(),
            revision_id: RevisionId::from_uuid(revision),
            verdict,
            observed_at_ms: now_ms(),
            consecutive: 2,
            latency_ms: Some(30),
            message: String::new(),
            fingerprint: fingerprint.clone(),
            window_start_ms: 0,
            failures: 0,
            successes: 0,
            errors: 0,
            target: None,
        })
    };
    app.store
        .apply_monitoring(&[
            state(1, ProbeVerdict::Up),
            state(2, ProbeVerdict::Down),
            state(3, ProbeVerdict::Down),
        ])
        .await
        .unwrap();
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/health"), &[], None)
        .await;
    assert_eq!(
        (
            r.body["state"].as_str(),
            r.body["counted"].as_u64(),
            r.body["failing"].as_u64()
        ),
        (Some("down"), Some(3), Some(2)),
        "{}",
        r.text
    );
    assert_eq!(r.body["probes"].as_array().unwrap().len(), 3);
    let page = app
        .call("GET", "/api/v1/monitors/health?limit=10", &[], None)
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text);
    assert_eq!(page.body["items"][0]["state"].as_str(), Some("down"));
    let missing = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{}/health", Uuid::now_v7()),
            &[],
            None,
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_pending_probe_is_listed_but_never_counted() {
    let app = test_app();
    let created = app.create(monitor("api")).await;
    let id = uuid(&created["id"]);
    let revision = uuid(&created["revision"]["id"]);
    let written: meshuptime_api::dto::monitor::MonitorWrite =
        serde_json::from_value(monitor("api")).unwrap();
    let fingerprint = meshuptime_domain::monitor::probe_fingerprint(
        &meshuptime_domain::monitor::MonitorSpec::from(written),
    );
    // A one-runner node saw a first failure: its streak has not decided yet.
    let pending = ProbeState {
        monitor_id: MonitorId::from_uuid(id),
        node_id: NodeId::from_uuid(Uuid::from_u128(1)),
        region: "eu-west".into(),
        revision_id: RevisionId::from_uuid(revision),
        verdict: ProbeVerdict::Pending,
        observed_at_ms: now_ms(),
        consecutive: 0,
        latency_ms: None,
        message: "refused".into(),
        fingerprint,
        window_start_ms: now_ms() - 1_000,
        failures: 1,
        successes: 0,
        errors: 0,
        target: None,
    };
    app.store
        .apply_monitoring(&[MonitoringWrite::PutProbeState(pending)])
        .await
        .unwrap();
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/health"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        (
            r.body["state"].as_str(),
            r.body["reason"].as_str(),
            r.body["counted"].as_u64()
        ),
        (Some("unknown"), Some("insufficient_data"), Some(0)),
        "{}",
        r.text
    );
    assert_eq!(
        (
            r.body["probes"][0]["verdict"].as_str(),
            r.body["probes"][0]["excluded"].as_str()
        ),
        (Some("pending"), Some("pending"))
    );
}

#[tokio::test]
async fn heartbeat_tokens_are_shown_once_and_pings_need_no_other_credential() {
    let app = test_app();
    let created = app
        .create(json!({
            "name": "nightly backup",
            "check": {"type": "heartbeat", "grace_seconds": 300},
            "interval_seconds": 86400,
            "timeout_ms": 1000
        }))
        .await;
    let id = uuid(&created["id"]);
    let issued = app
        .call(
            "POST",
            &format!("/api/v1/monitors/{id}/heartbeat-token"),
            &[],
            None,
        )
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.text);
    let path = issued.body["ping_path"].as_str().unwrap().to_string();
    assert!(path.starts_with("/api/v1/heartbeats/muh_"), "{path}");
    let ping = app.call_as(As::Anonymous, "POST", &path, &[], None).await;
    assert_eq!(ping.status, StatusCode::OK, "{}", ping.text);
    assert_eq!(uuid(&ping.body["monitor_id"]), id);
    let health = app
        .call("GET", &format!("/api/v1/monitors/{id}/health"), &[], None)
        .await;
    assert_eq!(
        health.body["state"].as_str(),
        Some("operational"),
        "{}",
        health.text
    );
    // A new token replaces the old one.
    app.call(
        "POST",
        &format!("/api/v1/monitors/{id}/heartbeat-token"),
        &[],
        None,
    )
    .await;
    let stale = app.call_as(As::Anonymous, "GET", &path, &[], None).await;
    assert_eq!(stale.status, StatusCode::NOT_FOUND);
    // Only heartbeat monitors have tokens.
    let http = app.create(monitor("web")).await;
    let refused = app
        .call(
            "POST",
            &format!("/api/v1/monitors/{}/heartbeat-token", uuid(&http["id"])),
            &[],
            None,
        )
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(refused.body["code"].as_str(), Some("not-applicable"));
}

#[tokio::test]
async fn history_needs_a_node_that_checks_and_uptime_validates_its_window() {
    let app = test_app();
    let id = uuid(&app.create(monitor("api")).await["id"]);
    let history = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{id}/observations"),
            &[],
            None,
        )
        .await;
    assert_eq!(history.status, StatusCode::CONFLICT, "{}", history.text);
    assert_eq!(history.body["code"].as_str(), Some("not-applicable"));
    let bad = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{id}/uptime?hours=0"),
            &[],
            None,
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);
}

#[tokio::test]
async fn monitors_carry_their_health_policy_and_response_header_assertions() {
    let app = test_app();
    let mut body = monitor("with policy");
    body["check"]["expect_headers"] = json!({"content-type": "application/json"});
    body["policy"] = json!({"mode": "regions", "regions": ["eu-west"], "per_region": 2});
    body["health"] = json!({"rule": "regions", "regions": ["eu-west"], "fail_after": 3, "recover_after": 1, "min_fresh": 2});
    let created = app.create(body).await;
    assert_eq!(
        created["check"]["expect_headers"]["content-type"].as_str(),
        Some("application/json")
    );
    assert_eq!(created["health"]["rule"].as_str(), Some("regions"));
    assert_eq!(created["health"]["fail_after"].as_u64(), Some(3));
    assert_eq!(created["health"]["min_fresh"].as_u64(), Some(2));
    // A monitor without a policy shows the default one.
    let plain = app.create(monitor("plain")).await;
    assert_eq!(plain["health"]["rule"].as_str(), Some("majority"));
    // Invalid policies are refused with the field named.
    let mut bad = monitor("bad");
    bad["health"] = json!({"rule": "regions"});
    let r = app.call("POST", "/api/v1/monitors", &[], Some(bad)).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert!(r.text.contains("health.regions"), "{}", r.text);
}

#[tokio::test]
async fn pings_are_rate_limited_per_address() {
    let app = test_app();
    let mut limited = 0;
    for _ in 0..80 {
        let r = app
            .call_as(
                As::Anonymous,
                "POST",
                "/api/v1/heartbeats/muh_unknown",
                &[],
                None,
            )
            .await;
        match r.status {
            StatusCode::NOT_FOUND => {}
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("unexpected {other}: {}", r.text),
        }
    }
    assert!(
        limited > 0,
        "a flood of pings from one address was never limited"
    );
}

fn candidate(n: u128, region: &str) -> meshuptime_domain::monitor::placement::Candidate {
    meshuptime_domain::monitor::placement::Candidate {
        node_id: NodeId::from_uuid(Uuid::from_u128(n)),
        region: region.into(),
        weight: 1,
        types: meshuptime_domain::monitor::MonitorType::ALL
            .into_iter()
            .collect(),
        rotation: true,
    }
}

#[tokio::test]
async fn schedule_lists_rank_and_next_owners() {
    let app = test_app();
    app.candidates.0.lock().unwrap().nodes =
        vec![candidate(1, "eu"), candidate(2, "us"), candidate(3, "ap")];
    app.candidates.0.lock().unwrap().settled = true;
    let created = app.create(monitor("api")).await;
    let id = uuid(&created["id"]);
    let before = now_ms();
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/schedule"), &[], None)
        .await;
    let after = now_ms();
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["mode"], "round_robin");
    assert_eq!(r.body["settled"], true);
    let rank: Vec<Uuid> = r.body["rank"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| uuid(&n["node_id"]))
        .collect();
    assert_eq!(rank.len(), 3);
    // Without a registration the name falls back to the node id.
    assert_eq!(r.body["rank"][0]["name"], rank[0].to_string());
    let windows = r.body["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 4);
    // The first window is the one containing the moment of the request, on the monitor's phase.
    let monitor_id = MonitorId::from_uuid(id);
    let interval = 60_000;
    let phase = meshuptime_domain::monitor::monitor_phase_ms(monitor_id, interval);
    let first_candidates: Vec<i64> = [before, after]
        .iter()
        .map(|t| meshuptime_domain::monitor::window_start(phase, interval, *t))
        .collect();
    let first = (0..4)
        .map(|i| {
            let start = first_candidates[0] + i * interval;
            (
                start,
                windows[i as usize]["start"].as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
    let start0 = first_candidates
        .iter()
        .copied()
        .find(|s| first[0].1 == meshuptime_domain::time::TimestampMs(*s).to_rfc3339())
        .unwrap_or_else(|| {
            panic!(
                "first window {} does not contain now ({before}..{after}, phase {phase})",
                first[0].1
            )
        });
    for (i, w) in windows.iter().enumerate() {
        let start = start0 + i as i64 * interval;
        assert_eq!(
            w["start"].as_str().unwrap(),
            meshuptime_domain::time::TimestampMs(start).to_rfc3339(),
            "window {i}"
        );
        // The owner is rank[k mod n] for the window's index k.
        let k = meshuptime_domain::monitor::window_index(phase, interval, start);
        assert_eq!(
            uuid(&w["owner"]),
            rank[usize::try_from(k.rem_euclid(3)).unwrap()],
            "window {i}"
        );
    }
    assert!(r.body["assigned"].as_array().is_none_or(Vec::is_empty));
    assert!(r.body["last_run"].is_null());
}

#[tokio::test]
async fn schedule_with_no_candidates() {
    let app = test_app();
    let created = app.create(monitor("api")).await;
    let id = uuid(&created["id"]);
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/schedule"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["rank"], json!([]));
    let windows = r.body["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 4);
    assert!(windows.iter().all(|w| w["owner"].is_null()));
}

#[tokio::test]
async fn schedule_for_a_multi_runner_monitor_lists_the_assigned_set() {
    let app = test_app();
    app.candidates.0.lock().unwrap().nodes = vec![candidate(1, "eu"), candidate(2, "us")];
    let mut body = monitor("api");
    body["policy"] = json!({"mode": "all_eligible"});
    let created = app.create(body).await;
    let id = uuid(&created["id"]);
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/schedule"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.body["mode"], "all_eligible");
    assert_eq!(r.body["assigned"].as_array().unwrap().len(), 2);
    assert!(
        r.body["windows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["owner"].is_null())
    );
}

#[tokio::test]
async fn schedule_of_an_unknown_monitor_is_not_found() {
    let app = test_app();
    let id = Uuid::now_v7();
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/schedule"), &[], None)
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text);
}

#[tokio::test]
async fn schedule_when_the_candidates_cannot_be_read_is_503() {
    let app = test_app();
    let created = app.create(monitor("api")).await;
    let id = uuid(&created["id"]);
    app.candidates.fail(true);
    let r = app
        .call("GET", &format!("/api/v1/monitors/{id}/schedule"), &[], None)
        .await;
    r.assert_problem(503, "storage-unavailable");
    assert!(
        !r.text.contains("registrations unreadable"),
        "detail leaked: {}",
        r.text
    );
}
