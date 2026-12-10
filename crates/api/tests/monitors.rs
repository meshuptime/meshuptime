#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The product API over the in-memory store: monitors, nodes, mesh and system endpoints.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use common::{TOKEN, monitor, test_app};
use meshuptime_application::{RequestContext, keyed_monitor_id};
use meshuptime_domain::ids::{NodeId, PrincipalId};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::PeerView;
use meshuptime_storage::contract::registration;
use meshuptime_storage::{NodeRepository, StorageError};
use serde_json::{Value, json};
use uuid::Uuid;

fn id_of(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

fn rev_of(v: &Value) -> String {
    v["revision"]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn create_get_list_update_delete_flow() {
    let app = test_app();
    let created = app.create(monitor("api")).await;
    assert_eq!(created["name"], "api");
    assert_eq!(created["status"], "active");
    assert_eq!(created["read_only"], false);
    assert_eq!(created["check"]["type"], "http");
    assert_eq!(created["check"]["method"], "get");
    assert_eq!(created["interval_seconds"], 60);
    assert_eq!(created["enabled"], true, "enabled defaults to true");
    assert_eq!(created["policy"]["mode"], "round_robin");
    assert_eq!(created["revision"]["kind"], "create");
    assert_eq!(created["revision"]["parent_id"], Value::Null);
    assert_eq!(created["conflicts"], json!([]));
    assert!(
        created["created_at"].as_str().unwrap().ends_with('Z'),
        "RFC 3339 UTC"
    );
    let id = id_of(&created);

    let got = app
        .call("GET", &format!("/api/v1/monitors/{id}"), &[], None)
        .await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.body, created);
    assert_eq!(
        got.header("etag"),
        Some(format!("\"{}\"", rev_of(&created)).as_str())
    );

    let listed = app.call("GET", "/api/v1/monitors", &[], None).await;
    assert_eq!(listed.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed.body["next_cursor"], Value::Null);

    let etag = format!("\"{}\"", rev_of(&created));
    let updated = app
        .call(
            "PUT",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", &etag)],
            Some(monitor("api v2")),
        )
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.text);
    assert_eq!(updated.body["name"], "api v2");
    assert_eq!(updated.body["revision"]["kind"], "update");
    assert_eq!(updated.body["revision"]["parent_id"], rev_of(&created));

    let etag = format!("\"{}\"", rev_of(&updated.body));
    let deleted = app
        .call(
            "DELETE",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", &etag)],
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text);
    app.call("GET", &format!("/api/v1/monitors/{id}"), &[], None)
        .await
        .assert_problem(410, "monitor-deleted");
    let listed = app.call("GET", "/api/v1/monitors", &[], None).await;
    assert_eq!(listed.body["items"], json!([]));
    let again = app
        .call("DELETE", &format!("/api/v1/monitors/{id}"), &[], None)
        .await;
    assert_eq!(
        again.status,
        StatusCode::NO_CONTENT,
        "deleting a deleted monitor is idempotent"
    );
}

#[tokio::test]
async fn monitor_without_policy_defaults_to_round_robin() {
    let app = test_app();
    let body = monitor("api");
    assert!(body.get("policy").is_none());
    let created = app.create(body).await;
    let id = id_of(&created);
    let got = app
        .call("GET", &format!("/api/v1/monitors/{id}"), &[], None)
        .await;
    assert_eq!(got.body["policy"]["mode"], "round_robin");
}

fn heartbeat(name: &str) -> Value {
    json!({
        "name": name,
        "check": {"type": "heartbeat", "grace_seconds": 300},
        "interval_seconds": 3600,
        "timeout_ms": 1000
    })
}

#[tokio::test]
async fn heartbeat_monitor_without_policy_defaults_to_all_eligible() {
    // Pinged, never checked: a one-runner mode would only force spec version 3 on it, and
    // nodes on older builds would then refuse its pings.
    let app = test_app();
    let created = app.create(heartbeat("nightly")).await;
    assert_eq!(created["policy"]["mode"], "all_eligible", "{created}");
    // A PUT without `policy` takes the default for its check type too.
    let id = id_of(&created);
    let etag = format!("\"{}\"", rev_of(&created));
    let put = app
        .call(
            "PUT",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", &etag)],
            Some(heartbeat("nightly v2")),
        )
        .await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
    assert_eq!(put.body["policy"]["mode"], "all_eligible");
}

#[tokio::test]
async fn heartbeat_monitors_refuse_one_runner_policies() {
    let app = test_app();
    for mode in ["round_robin", "single"] {
        let mut body = heartbeat("nightly");
        body["policy"] = json!({ "mode": mode });
        let r = app.call("POST", "/api/v1/monitors", &[], Some(body)).await;
        r.assert_problem(422, "validation-failed");
        let e = &r.body["errors"][0];
        assert_eq!(e["path"], "policy.mode", "{}", r.text);
        assert!(
            e["message"].as_str().unwrap().contains("pinged"),
            "{}",
            r.text
        );
    }
    for policy in [
        json!({"mode": "all_eligible"}),
        json!({"mode": "replicated", "replicas": 2}),
    ] {
        let mut body = heartbeat("nightly");
        body["policy"] = policy;
        let r = app.call("POST", "/api/v1/monitors", &[], Some(body)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }
}

#[tokio::test]
async fn put_without_policy_resets_it_to_the_default() {
    // POST and PUT replace the whole configuration: a stored all_eligible monitor becomes
    // round_robin when a PUT leaves `policy` out (the API documents this).
    let app = test_app();
    let mut body = monitor("api");
    body["policy"] = json!({"mode": "all_eligible"});
    let created = app.create(body).await;
    assert_eq!(created["policy"]["mode"], "all_eligible");
    let id = id_of(&created);
    let etag = format!("\"{}\"", rev_of(&created));
    let put = app
        .call(
            "PUT",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", &etag)],
            Some(monitor("api")),
        )
        .await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text);
    assert_eq!(put.body["policy"]["mode"], "round_robin");
}

#[tokio::test]
async fn create_sets_location_and_node_header() {
    let app = test_app();
    let r = app
        .call("POST", "/api/v1/monitors", &[], Some(monitor("api")))
        .await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(
        r.header("location"),
        Some(format!("/api/v1/monitors/{}", id_of(&r.body)).as_str())
    );
    let node = app.node_id.to_string();
    assert_eq!(r.header("x-meshuptime-node"), Some(node.as_str()));
    let missing = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{}", Uuid::now_v7()),
            &[],
            None,
        )
        .await;
    missing.assert_problem(404, "not-found");
    assert_eq!(missing.header("x-meshuptime-node"), Some(node.as_str()));
    let live = app
        .send(Request::get("/livez").body(Body::empty()).unwrap())
        .await;
    assert_eq!(live.header("x-meshuptime-node"), Some(node.as_str()));
}

#[tokio::test]
async fn idempotent_replay_is_200_with_header() {
    let app = test_app();
    let key = [("idempotency-key", "create-api-1")];
    let first = app
        .call("POST", "/api/v1/monitors", &key, Some(monitor("api")))
        .await;
    assert_eq!(first.status, StatusCode::CREATED);
    assert_eq!(first.header("idempotent-replayed"), None);
    let replay = app
        .call("POST", "/api/v1/monitors", &key, Some(monitor("api")))
        .await;
    assert_eq!(replay.status, StatusCode::OK);
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(replay.header("location"), first.header("location"));
    assert_eq!(
        (id_of(&replay.body), rev_of(&replay.body)),
        (id_of(&first.body), rev_of(&first.body))
    );
    let reused = app
        .call("POST", "/api/v1/monitors", &key, Some(monitor("other")))
        .await;
    reused.assert_problem(422, "idempotency-key-reused");
    let all = app.call("GET", "/api/v1/monitors", &[], None).await;
    assert_eq!(all.body["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn if_match_mismatch_is_412_problem() {
    let app = test_app();
    let id = id_of(&app.create(monitor("api")).await);
    let stale = format!("\"{}\"", Uuid::now_v7());
    let r = app
        .call(
            "PUT",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", &stale)],
            Some(monitor("x")),
        )
        .await;
    r.assert_problem(412, "precondition-failed");
    let r = app
        .call(
            "DELETE",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", &stale)],
            None,
        )
        .await;
    r.assert_problem(412, "precondition-failed");
    let r = app
        .call(
            "PUT",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", "not-a-revision")],
            Some(monitor("x")),
        )
        .await;
    r.assert_problem(400, "invalid-request");
    let any = app
        .call(
            "PUT",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", "*")],
            Some(monitor("x")),
        )
        .await;
    assert_eq!(
        any.status,
        StatusCode::OK,
        "If-Match: * matches any current revision"
    );
}

#[tokio::test]
async fn deleted_monitor_get_is_410_problem() {
    let app = test_app();
    let id = id_of(&app.create(monitor("api")).await);
    app.call("DELETE", &format!("/api/v1/monitors/{id}"), &[], None)
        .await;
    app.call("GET", &format!("/api/v1/monitors/{id}"), &[], None)
        .await
        .assert_problem(410, "monitor-deleted");
    app.call(
        "PUT",
        &format!("/api/v1/monitors/{id}"),
        &[],
        Some(monitor("x")),
    )
    .await
    .assert_problem(410, "monitor-deleted");
}

#[tokio::test]
async fn revisions_history_paginates() {
    let app = test_app();
    let id = id_of(&app.create(monitor("v0")).await);
    for i in 1..5 {
        let r = app
            .call(
                "PUT",
                &format!("/api/v1/monitors/{id}"),
                &[],
                Some(monitor(&format!("v{i}"))),
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
    }
    let mut names = Vec::new();
    let mut uri = format!("/api/v1/monitors/{id}/revisions?limit=2");
    let mut pages = 0;
    loop {
        let r = app.call("GET", &uri, &[], None).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        pages += 1;
        for item in r.body["items"].as_array().unwrap() {
            names.push(item["spec"]["name"].as_str().unwrap().to_string());
        }
        match r.body["next_cursor"].as_str() {
            Some(c) => uri = format!("/api/v1/monitors/{id}/revisions?limit=2&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(
        names,
        ["v4", "v3", "v2", "v1", "v0"],
        "newest first, no gaps"
    );
    assert_eq!(pages, 3);
    let missing = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{}/revisions", Uuid::now_v7()),
            &[],
            None,
        )
        .await;
    missing.assert_problem(404, "not-found");
}

#[tokio::test]
async fn list_filters_by_type_and_enabled() {
    let app = test_app();
    app.create(monitor("web")).await;
    let mut tcp = monitor("db");
    tcp["check"] = json!({"type": "tcp", "host": "db.example.com", "port": 5432});
    tcp["enabled"] = json!(false);
    app.create(tcp).await;
    let only_tcp = app
        .call("GET", "/api/v1/monitors?type=tcp", &[], None)
        .await;
    assert_eq!(only_tcp.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(only_tcp.body["items"][0]["name"], "db");
    let enabled = app
        .call("GET", "/api/v1/monitors?enabled=true", &[], None)
        .await;
    assert_eq!(enabled.body["items"][0]["name"], "web");
    // Paging with a cursor never repeats or skips.
    let p1 = app.call("GET", "/api/v1/monitors?limit=1", &[], None).await;
    let cursor = p1.body["next_cursor"].as_str().unwrap();
    let p2 = app
        .call(
            "GET",
            &format!("/api/v1/monitors?limit=1&cursor={cursor}"),
            &[],
            None,
        )
        .await;
    assert_ne!(p1.body["items"][0]["id"], p2.body["items"][0]["id"]);
    assert_eq!(p2.body["next_cursor"], Value::Null);
}

#[tokio::test]
async fn invalid_cursor_and_limit_are_400() {
    let app = test_app();
    let id = id_of(&app.create(monitor("api")).await);
    let not_json = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("not json");
    let wrong_version = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"v":2,"after":"0190a0b1-0000-7000-8000-000000000000"}"#);
    for q in [
        "cursor=%25%25garbage".to_string(),
        format!("cursor={not_json}"),
        format!("cursor={wrong_version}"),
        "cursor=".to_string() + &"A".repeat(2000),
        "limit=0".into(),
        "limit=201".into(),
        "limit=abc".into(),
        "limit=-1".into(),
        "type=bogus".into(),
        "enabled=maybe".into(),
    ] {
        app.call("GET", &format!("/api/v1/monitors?{q}"), &[], None)
            .await
            .assert_problem(400, "invalid-request");
    }
    let r = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{id}/revisions?cursor={not_json}"),
            &[],
            None,
        )
        .await;
    r.assert_problem(400, "invalid-request");
    // A monitor cursor is not a revision cursor.
    let list_cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!(r#"{{"v":1,"after":"{id}"}}"#));
    let r = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{id}/revisions?cursor={list_cursor}"),
            &[],
            None,
        )
        .await;
    r.assert_problem(400, "invalid-request");
    app.call("GET", "/api/v1/monitors/not-a-uuid", &[], None)
        .await
        .assert_problem(400, "invalid-request");
    app.call("GET", "/api/v1/nodes/not-a-uuid", &[], None)
        .await
        .assert_problem(400, "invalid-request");
}

#[tokio::test]
async fn invalid_idempotency_key_is_400() {
    let app = test_app();
    let long = "k".repeat(256);
    for key in ["", long.as_str(), "ключ", "has space", "tab\there"] {
        let r = app
            .call(
                "POST",
                "/api/v1/monitors",
                &[("idempotency-key", key)],
                Some(monitor("api")),
            )
            .await;
        r.assert_problem(400, "invalid-request");
    }
    let max = "k".repeat(255);
    let ok = app
        .call(
            "POST",
            "/api/v1/monitors",
            &[("idempotency-key", &max)],
            Some(monitor("api")),
        )
        .await;
    assert_eq!(ok.status, StatusCode::CREATED);
}

#[tokio::test]
async fn unknown_fields_are_422_with_path() {
    let app = test_app();
    let mut body = monitor("api");
    body["colour"] = json!("blue");
    let r = app.call("POST", "/api/v1/monitors", &[], Some(body)).await;
    r.assert_problem(422, "validation-failed");
    assert!(
        r.body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("colour"),
        "{}",
        r.text
    );

    let mut body = monitor("api");
    body["check"]["bogus"] = json!(1);
    let r = app.call("POST", "/api/v1/monitors", &[], Some(body)).await;
    r.assert_problem(422, "validation-failed");
    let e = &r.body["errors"][0];
    assert!(
        e["path"].as_str().unwrap().starts_with("check"),
        "{}",
        r.text
    );
    assert!(
        e["message"].as_str().unwrap().contains("bogus"),
        "{}",
        r.text
    );

    let mut body = monitor("api");
    body["interval_seconds"] = json!("often");
    let r = app.call("POST", "/api/v1/monitors", &[], Some(body)).await;
    r.assert_problem(422, "validation-failed");
    assert_eq!(r.body["errors"][0]["path"], "interval_seconds");

    // Domain rules report API field names.
    let mut body = monitor("api");
    body["interval_seconds"] = json!(5);
    let r = app.call("POST", "/api/v1/monitors", &[], Some(body)).await;
    r.assert_problem(422, "validation-failed");
    let paths: Vec<&str> = r.body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"interval_seconds"), "{paths:?}");

    let r = app
        .send(
            Request::post("/api/v1/monitors")
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from("{\"name\": "))
                .unwrap(),
        )
        .await;
    r.assert_problem(400, "invalid-request");
    let r = app
        .send(
            Request::post("/api/v1/monitors")
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "text/plain")
                .body(Body::from(monitor("api").to_string()))
                .unwrap(),
        )
        .await;
    r.assert_problem(415, "unsupported-media-type");
}

#[tokio::test]
async fn monitor_body_over_16k_is_413() {
    let app = test_app();
    let mut body = monitor("api");
    body["check"]["headers"] = json!({"x-pad": "p".repeat(17_000)});
    let r = app.call("POST", "/api/v1/monitors", &[], Some(body)).await;
    r.assert_problem(413, "payload-too-large");
    let id = id_of(&app.create(monitor("api")).await);
    let mut body = monitor("api");
    body["name"] = json!("n".repeat(17_000));
    let r = app
        .call("PUT", &format!("/api/v1/monitors/{id}"), &[], Some(body))
        .await;
    r.assert_problem(413, "payload-too-large");
}

#[tokio::test]
async fn all_api_routes_require_auth() {
    let app = test_app();
    let m = Uuid::now_v7();
    let routes = [
        ("GET", "/api/v1/monitors".to_string()),
        ("POST", "/api/v1/monitors".to_string()),
        ("GET", format!("/api/v1/monitors/{m}")),
        ("PUT", format!("/api/v1/monitors/{m}")),
        ("DELETE", format!("/api/v1/monitors/{m}")),
        ("GET", format!("/api/v1/monitors/{m}/revisions")),
        ("GET", "/api/v1/nodes".to_string()),
        ("GET", format!("/api/v1/nodes/{m}")),
        ("GET", "/api/v1/mesh".to_string()),
        ("GET", "/api/v1/system".to_string()),
        ("GET", "/api/v1/system/health".to_string()),
    ];
    for (method, uri) in &routes {
        for auth in [
            None,
            Some("Bearer wrong-token-wrong-token-wrong-token"),
            Some("Basic Zm9vOmJhcg=="),
        ] {
            let mut b = Request::builder()
                .method(*method)
                .uri(uri)
                .header("content-type", "application/json");
            if let Some(a) = auth {
                b = b.header("authorization", a);
            }
            let r = app
                .send(b.body(Body::from(monitor("x").to_string())).unwrap())
                .await;
            r.assert_problem(401, "unauthorized");
            assert!(r.header("www-authenticate").is_some(), "{method} {uri}");
        }
    }
}

#[tokio::test]
async fn storage_unavailable_maps_to_503_with_retry_after() {
    let app = test_app();
    let id = id_of(&app.create(monitor("api")).await);
    app.store
        .set_failure(Some(StorageError::Unavailable("connection refused".into())));
    for (method, uri) in [
        ("GET", "/api/v1/monitors".to_string()),
        ("GET", format!("/api/v1/monitors/{id}")),
        ("GET", "/api/v1/nodes".into()),
    ] {
        let r = app.call(method, &uri, &[], None).await;
        r.assert_problem(503, "storage-unavailable");
        assert!(r.header("retry-after").is_some());
        assert!(
            !r.text.contains("connection refused"),
            "storage detail leaked: {}",
            r.text
        );
    }
    let r = app
        .call("POST", "/api/v1/monitors", &[], Some(monitor("x")))
        .await;
    r.assert_problem(503, "storage-unavailable");
}

#[tokio::test]
async fn ambiguous_write_maps_to_503_write_outcome_unknown_with_resource_id() {
    let app = test_app();
    app.store
        .set_write_failure(Some(StorageError::AmbiguousWrite(
            "no response within 10s".into(),
        )));
    let key = [("idempotency-key", "retry-me")];
    let r = app
        .call("POST", "/api/v1/monitors", &key, Some(monitor("api")))
        .await;
    r.assert_problem(503, "write-outcome-unknown");
    let ctx = RequestContext {
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
        node_id: app.node_id,
        idempotency_key: Some("retry-me".into()),
        method: "POST",
        route: "/api/v1/monitors",
    };
    let expected = keyed_monitor_id(&ctx).unwrap().to_string();
    assert_eq!(r.body["resource_id"], expected);
    assert!(r.header("retry-after").is_some());
    // Retrying with the same key converges on that resource.
    app.store.set_write_failure(None);
    let retried = app
        .call("POST", "/api/v1/monitors", &key, Some(monitor("api")))
        .await;
    assert_eq!(retried.status, StatusCode::CREATED);
    assert_eq!(id_of(&retried.body), expected);
}

#[tokio::test]
async fn nodes_list_includes_liveness_from_mesh_view() {
    let app = test_app();
    let mut local = registration(0xA, "node-a");
    local.node_id = app.node_id;
    app.store.upsert_registration(&local).await.unwrap();
    let peer = registration(0xB, "node-b");
    app.store.upsert_registration(&peer).await.unwrap();
    app.mesh.0.lock().unwrap().peers = vec![PeerView {
        node_id: peer.node_id,
        name: "node-b".into(),
        region: "eu-west".into(),
        liveness: Liveness::Alive,
        since_change_ms: Some(1_500),
        skew_estimate_ms: Some(12),
        ready: Some(true),
        app_version: "0.1.0".into(),
        schema_version: 1,
    }];
    let r = app.call("GET", "/api/v1/nodes", &[], None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let items = r.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let find = |id: NodeId| items.iter().find(|n| n["id"] == id.to_string()).unwrap();
    let (a, b) = (find(app.node_id), find(peer.node_id));
    assert_eq!(
        (a["local"].as_bool(), a["liveness"].as_str()),
        (Some(true), Some("self"))
    );
    assert_eq!(
        (b["local"].as_bool(), b["liveness"].as_str()),
        (Some(false), Some("alive"))
    );
    assert_eq!(b["since_change_ms"], 1_500);
    assert_eq!(b["roles"], json!(["api", "worker"]));
    let one = app
        .call("GET", &format!("/api/v1/nodes/{}", peer.node_id), &[], None)
        .await;
    assert_eq!(one.body["liveness"], "alive");
    app.call(
        "GET",
        &format!("/api/v1/nodes/{}", Uuid::now_v7()),
        &[],
        None,
    )
    .await
    .assert_problem(404, "not-found");
}

#[tokio::test]
async fn mesh_endpoint_reports_local_isolated_flag() {
    let app = test_app();
    let r = app.call("GET", "/api/v1/mesh", &[], None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["local_isolated"], false);
    assert_eq!(r.body["local_node_id"], app.node_id.to_string());
    app.mesh.0.lock().unwrap().local_isolated = true;
    let r = app.call("GET", "/api/v1/mesh", &[], None).await;
    assert_eq!(r.body["local_isolated"], true);
    assert_eq!(r.body["peers"], json!([]));
}

#[tokio::test]
async fn system_reports_versions_and_schema() {
    let app = test_app();
    let r = app.call("GET", "/api/v1/system", &[], None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body["app_version"], "0.1.0");
    assert_eq!(r.body["schema_version"], 1);
    assert_eq!(r.body["corrosion_version"], "v1.0.0");
    assert_eq!(r.body["node_id"], app.node_id.to_string());
    assert_eq!(r.body["mesh_mode"], "standalone");
    let h = app.call("GET", "/api/v1/system/health", &[], None).await;
    assert_eq!(h.status, StatusCode::OK, "{}", h.text);
    assert_eq!(h.body["status"], "ok");
    assert_eq!(h.body["readiness"]["ready"], true);
    assert_eq!(h.body["readiness"]["warmup"], "not_required");
    assert_eq!(h.body["monitoring"]["status"], "not_running");
    assert_eq!(h.body["mesh"]["peers"], 0);
}

#[tokio::test]
async fn system_health_reports_monitoring_on_nodes_that_run_checks() {
    let dir = tempfile::tempdir().unwrap();
    let app = common::test_app_running_checks(dir.path()).await;
    let h = app.call("GET", "/api/v1/system/health", &[], None).await;
    assert_eq!(h.status, StatusCode::OK, "{}", h.text);
    assert_eq!(h.body["monitoring"]["status"], "running");
}

#[tokio::test]
async fn unreadable_monitor_is_shown_and_replaceable() {
    use meshuptime_domain::ids::RevisionId;
    use meshuptime_domain::monitor::{MonitorRevision, RevisionBody, RevisionKind, spec_hash};
    use meshuptime_domain::time::RevisionClock;
    use meshuptime_storage::MonitorRevisionRepository;
    let app = test_app();
    let created = app.create(monitor("api")).await;
    let id = id_of(&created);
    let parent = RevisionId::from_uuid(rev_of(&created).parse().unwrap());
    let current = app.store.get(parent).await.unwrap().unwrap().unwrap();
    let broken = MonitorRevision {
        revision_id: RevisionId::from_uuid(Uuid::now_v7()),
        parent: Some(parent),
        clock: RevisionClock(current.clock.0 + 1),
        kind: RevisionKind::Update,
        body: RevisionBody::Unreadable {
            spec_version: 1,
            spec_hash: spec_hash("{}"),
            reason: "check.url: not allowed by this build".into(),
        },
        ..current
    };
    app.store.append(&broken).await.unwrap();
    let got = app
        .call("GET", &format!("/api/v1/monitors/{id}"), &[], None)
        .await;
    assert_eq!(got.status, StatusCode::OK, "{}", got.text);
    assert_eq!(got.body["status"], "unreadable");
    assert_eq!(got.body["read_only"], false);
    assert_eq!(
        got.body["name"],
        Value::Null,
        "no spec fields this build cannot read"
    );
    assert!(
        got.body["unreadable_reason"]
            .as_str()
            .unwrap()
            .contains("check.url")
    );
    let etag = format!("\"{}\"", broken.revision_id);
    let fixed = app
        .call(
            "PUT",
            &format!("/api/v1/monitors/{id}"),
            &[("if-match", &etag)],
            Some(monitor("fixed")),
        )
        .await;
    assert_eq!(fixed.status, StatusCode::OK, "{}", fixed.text);
    assert_eq!(
        (fixed.body["status"].as_str(), fixed.body["name"].as_str()),
        (Some("active"), Some("fixed"))
    );
}

#[tokio::test]
async fn the_monitor_summary_counts_live_monitors() {
    let app = test_app();
    let empty = app.call("GET", "/api/v1/monitors/summary", &[], None).await;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.text);
    assert_eq!(
        empty.body,
        json!({
            "total": 0, "enabled": 0, "disabled": 0, "conflicted": 0,
            "by_type": {"http": 0, "tcp": 0, "dns": 0, "tls": 0, "heartbeat": 0},
            "by_health": {"operational": 0, "degraded": 0, "down": 0, "unknown": 0,
                "maintenance": 0, "paused": 0}
        })
    );
    app.create(monitor("api")).await;
    app.create(monitor("web")).await;
    let mut off = monitor("off");
    off["enabled"] = json!(false);
    app.create(off).await;
    let gone = app.create(monitor("gone")).await;
    app.call(
        "DELETE",
        &format!("/api/v1/monitors/{}", id_of(&gone)),
        &[],
        None,
    )
    .await;

    let s = app.call("GET", "/api/v1/monitors/summary", &[], None).await;
    assert_eq!(s.status, StatusCode::OK, "{}", s.text);
    assert_eq!(s.body["total"], 3, "deleted monitors are left out");
    assert_eq!(
        (&s.body["enabled"], &s.body["disabled"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(s.body["conflicted"], 0);
    assert_eq!(s.body["by_type"]["http"], 3);
    assert_eq!(s.body["by_type"]["tcp"], 0);
    // No probe has reported: the two enabled monitors are unknown, the disabled one paused.
    assert_eq!(s.body["by_health"]["unknown"], 2);
    assert_eq!(s.body["by_health"]["paused"], 1);
    // It agrees with the health listing.
    let health = app.call("GET", "/api/v1/monitors/health", &[], None).await;
    let states: Vec<&str> = health.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["state"].as_str().unwrap())
        .collect();
    assert_eq!(states.iter().filter(|s| **s == "unknown").count(), 2);

    // The summary is its own route; a monitor id still reaches the monitor.
    let got = app
        .call(
            "GET",
            &format!("/api/v1/monitors/{}", id_of(&s_first(&app).await)),
            &[],
            None,
        )
        .await;
    assert_eq!(got.status, StatusCode::OK);
    let put = app
        .call("PUT", "/api/v1/monitors/summary", &[], Some(monitor("x")))
        .await;
    assert_ne!(put.status, StatusCode::OK, "{}", put.text);
}

async fn s_first(app: &common::TestApp) -> Value {
    let listed = app.call("GET", "/api/v1/monitors?limit=1", &[], None).await;
    listed.body["items"][0].clone()
}
