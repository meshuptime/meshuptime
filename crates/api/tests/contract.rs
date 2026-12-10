#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Contract tests: every response the API produces matches what the OpenAPI document says
//! for that path, method and status; the schema's limits agree with domain validation; and
//! the committed `openapi/openapi.json` is current.

mod common;

use axum::body::Body;
use axum::http::Request;
use common::{
    AppOptions, As, Resp, TOKEN, TestApp, monitor, request_as, status_world, test_app,
    test_app_with,
};
use meshuptime_api::{StreamSettings, openapi_doc, openapi_json};
use meshuptime_domain::auth::{Role, Scope};
use meshuptime_domain::ids::RevisionId;
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::{PeerView, TransportSignals};
use meshuptime_domain::monitor::{
    MAX_INTERVAL_SECS, MAX_TIMEOUT_MS, MONITOR_NAME_MAX_CHARS, MonitorRevision, MonitorSpec,
    RevisionBody, RevisionKind, spec_hash, validate_spec,
};
use meshuptime_domain::node::GeoPoint;
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::contract::{registration, spec};
use meshuptime_storage::{MonitorRevisionRepository, NodeRepository, StorageError};
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

fn doc() -> Value {
    serde_json::to_value(openapi_doc()).unwrap()
}

/// Validate `r` against the schema documented for `method path` with `r`'s status.
fn assert_documented(doc: &Value, method: &str, path: &str, r: &Resp) {
    let status = r.status.as_u16().to_string();
    let response = &doc["paths"][path][method]["responses"][&status];
    let response = response
        .get("$ref")
        .and_then(Value::as_str)
        .map(|r| doc.pointer(r.strip_prefix('#').unwrap()).unwrap())
        .unwrap_or(response);
    assert!(
        !response.is_null(),
        "{method} {path} returned undocumented status {status}: {}",
        r.text
    );
    if r.text.is_empty() {
        assert!(
            response.get("content").is_none(),
            "{method} {path} {status} documents a body but sent none"
        );
        return;
    }
    let content_type = r.header("content-type").unwrap_or_default().to_string();
    let schema = response["content"][&content_type]["schema"].clone();
    assert!(
        !schema.is_null(),
        "{method} {path} {status}: content type {content_type} not documented"
    );
    // Put the response schema next to the components so its `$ref`s resolve in place.
    let mut resource = doc.clone();
    resource["components"]["schemas"]["__under_test"] = schema;
    let registry = jsonschema::Registry::new()
        .add(
            "urn:meshuptime:openapi",
            jsonschema::Resource::from_contents(resource),
        )
        .unwrap()
        .prepare()
        .unwrap();
    let validator = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({"$ref": "urn:meshuptime:openapi#/components/schemas/__under_test"}))
        .unwrap();
    let errors: Vec<String> = validator
        .iter_errors(&r.body)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    assert!(
        errors.is_empty(),
        "{method} {path} {status} does not match its schema: {errors:#?}\nbody: {}",
        r.text
    );
}

#[tokio::test]
async fn contract_includes_the_shared_principal_limit_only_for_authenticated_operations() {
    let doc = doc();
    let app = test_app_with(AppOptions {
        principal_limit: Some(meshuptime_auth::ratelimit::RateLimit {
            per_minute: 1,
            burst: 1,
        }),
        ..Default::default()
    });
    assert_eq!(
        app.call("GET", "/api/v1/monitors", &[], None).await.status,
        200
    );
    let limited = app.call("GET", "/api/v1/monitors", &[], None).await;
    limited.assert_problem(429, "rate-limited");
    assert_documented(&doc, "get", "/api/v1/monitors", &limited);
    assert!(doc["paths"]["/livez"]["get"]["responses"]["429"].is_null());
}

async fn seed_nodes_and_mesh(app: &TestApp) {
    let mut local = registration(0xA, "node-a");
    local.node_id = app.node_id;
    local.geo = Some(GeoPoint {
        lat: 52.37,
        lon: 4.9,
    });
    app.store.upsert_registration(&local).await.unwrap();
    let peer = registration(0xB, "node-b");
    app.store.upsert_registration(&peer).await.unwrap();
    let mut mesh = app.mesh.0.lock().unwrap();
    mesh.peers = vec![PeerView {
        node_id: peer.node_id,
        name: "node-b".into(),
        region: "eu-west".into(),
        liveness: Liveness::Suspect,
        since_change_ms: None,
        skew_estimate_ms: None,
        ready: None,
        app_version: "0.1.0".into(),
        schema_version: 1,
    }];
    mesh.transport = Some(TransportSignals {
        gaps: Some(0),
        members: Some(2),
        p99_lag_secs: None,
        queue_size: Some(0),
        observed_at: TimestampMs(1_700_000_000_000),
    });
}

#[tokio::test]
async fn responses_validate_against_openapi_schemas() {
    let doc = doc();
    let app = test_app();
    seed_nodes_and_mesh(&app).await;
    let key = [("idempotency-key", "contract-1")];
    let mut body = monitor("api");
    body["check"]["headers"] = json!({"accept": "text/html"});
    body["check"]["body_contains"] = json!("ok");
    let r = app
        .call("POST", "/api/v1/monitors", &key, Some(body.clone()))
        .await;
    assert_documented(&doc, "post", "/api/v1/monitors", &r);
    let id = r.body["id"].as_str().unwrap().to_string();
    assert_documented(
        &doc,
        "post",
        "/api/v1/monitors",
        &app.call("POST", "/api/v1/monitors", &key, Some(body)).await,
    );
    for (i, check) in [
        json!({"type": "tcp", "host": "db.example.com", "port": 5432}),
        json!({"type": "dns", "name": "example.com", "record_type": "aaaa", "expected": ["2001:db8::1"]}),
        json!({"type": "tls", "host": "example.com", "port": 443, "min_days_remaining": 14}),
        json!({"type": "heartbeat", "grace_seconds": 300}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut m = monitor(&format!("m{i}"));
        m["check"] = check;
        m["policy"] = json!({"mode": "regions", "regions": ["eu-west"], "per_region": 2});
        let r = app.call("POST", "/api/v1/monitors", &[], Some(m)).await;
        assert_documented(&doc, "post", "/api/v1/monitors", &r);
    }
    assert_documented(
        &doc,
        "get",
        "/api/v1/monitors",
        &app.call("GET", "/api/v1/monitors?limit=2", &[], None).await,
    );
    let one = format!("/api/v1/monitors/{id}");
    assert_documented(
        &doc,
        "get",
        "/api/v1/monitors/{id}",
        &app.call("GET", &one, &[], None).await,
    );
    let mut replicated = monitor("api v2");
    replicated["policy"] = json!({"mode": "replicated", "replicas": 3});
    assert_documented(
        &doc,
        "put",
        "/api/v1/monitors/{id}",
        &app.call("PUT", &one, &[], Some(replicated)).await,
    );
    let history = format!("{one}/revisions?limit=1");
    assert_documented(
        &doc,
        "get",
        "/api/v1/monitors/{id}/revisions",
        &app.call("GET", &history, &[], None).await,
    );
    assert_documented(
        &doc,
        "delete",
        "/api/v1/monitors/{id}",
        &app.call("DELETE", &one, &[], None).await,
    );
    let all_history = format!("{one}/revisions");
    assert_documented(
        &doc,
        "get",
        "/api/v1/monitors/{id}/revisions",
        &app.call("GET", &all_history, &[], None).await,
    );
    assert_documented(
        &doc,
        "get",
        "/api/v1/nodes",
        &app.call("GET", "/api/v1/nodes", &[], None).await,
    );
    let node = format!("/api/v1/nodes/{}", app.node_id);
    assert_documented(
        &doc,
        "get",
        "/api/v1/nodes/{id}",
        &app.call("GET", &node, &[], None).await,
    );
    assert_documented(
        &doc,
        "get",
        "/api/v1/mesh",
        &app.call("GET", "/api/v1/mesh", &[], None).await,
    );
    assert_documented(
        &doc,
        "get",
        "/api/v1/system",
        &app.call("GET", "/api/v1/system", &[], None).await,
    );
    assert_documented(
        &doc,
        "get",
        "/api/v1/system/health",
        &app.call("GET", "/api/v1/system/health", &[], None).await,
    );
    for path in ["/livez", "/readyz"] {
        let r = app
            .send(Request::get(path).body(Body::empty()).unwrap())
            .await;
        assert_documented(&doc, "get", path, &r);
    }
}

#[tokio::test]
async fn problem_responses_validate() {
    let doc = doc();
    let app = test_app();
    let id = app.create(monitor("api")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let one = format!("/api/v1/monitors/{id}");
    // Setup for the key-reuse case below.
    app.call(
        "POST",
        "/api/v1/monitors",
        &[("idempotency-key", "k")],
        Some(monitor("a")),
    )
    .await;
    let checks: Vec<(&str, &str, Resp)> = vec![
        (
            "get",
            "/api/v1/monitors",
            app.call("GET", "/api/v1/monitors?limit=0", &[], None).await,
        ),
        (
            "get",
            "/api/v1/monitors/{id}",
            app.call("GET", "/api/v1/monitors/nope", &[], None).await,
        ),
        (
            "get",
            "/api/v1/monitors/{id}",
            app.call(
                "GET",
                &format!("/api/v1/monitors/{}", Uuid::now_v7()),
                &[],
                None,
            )
            .await,
        ),
        (
            "put",
            "/api/v1/monitors/{id}",
            app.call(
                "PUT",
                &one,
                &[("if-match", &format!("\"{}\"", Uuid::now_v7()))],
                Some(monitor("x")),
            )
            .await,
        ),
        (
            "post",
            "/api/v1/monitors",
            app.call("POST", "/api/v1/monitors", &[], Some(json!({"name": "x"})))
                .await,
        ),
        (
            "post",
            "/api/v1/monitors",
            app.call(
                "POST",
                "/api/v1/monitors",
                &[("idempotency-key", "k")],
                Some(monitor("b")),
            )
            .await,
        ),
        ("post", "/api/v1/monitors", {
            let mut big = monitor("x");
            big["name"] = json!("n".repeat(20_000));
            app.call("POST", "/api/v1/monitors", &[], Some(big)).await
        }),
        (
            "post",
            "/api/v1/monitors",
            app.send(
                Request::post("/api/v1/monitors")
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .header("content-type", "text/plain")
                    .body(Body::from("x"))
                    .unwrap(),
            )
            .await,
        ),
        (
            "get",
            "/api/v1/nodes",
            app.send(Request::get("/api/v1/nodes").body(Body::empty()).unwrap())
                .await,
        ),
        (
            "get",
            "/api/v1/nodes/{id}",
            app.call(
                "GET",
                &format!("/api/v1/nodes/{}", Uuid::now_v7()),
                &[],
                None,
            )
            .await,
        ),
        (
            "get",
            "/api/v1/events",
            app.call("GET", "/api/v1/events?topics=nope", &[], None)
                .await,
        ),
        (
            "get",
            "/api/v1/events",
            app.send(Request::get("/api/v1/events").body(Body::empty()).unwrap())
                .await,
        ),
        ("get", "/api/v1/events", {
            let nodes_only = app.token_with(Role::Viewer, &[Scope::NodesRead]).await;
            app.call_as(As::Bearer(&nodes_only), "GET", "/api/v1/events", &[], None)
                .await
        }),
    ];
    for (method, path, r) in &checks {
        assert!(r.status.as_u16() >= 400, "{method} {path}: {}", r.text);
        assert_documented(&doc, method, path, r);
    }

    // 409: the current revision was written by a newer build.
    let head = app.call("GET", &one, &[], None).await.body["revision"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let parent = RevisionId::from_uuid(head.parse().unwrap());
    let current = app.store.get(parent).await.unwrap().unwrap().unwrap();
    let future = MonitorRevision {
        revision_id: RevisionId::from_uuid(Uuid::now_v7()),
        parent: Some(parent),
        clock: RevisionClock(current.clock.0 + 1),
        kind: RevisionKind::Update,
        body: RevisionBody::Unsupported {
            spec_version: 9,
            spec_hash: spec_hash("{}"),
        },
        ..current
    };
    app.store.append(&future).await.unwrap();
    let r = app.call("GET", &one, &[], None).await;
    assert_eq!(r.body["status"], "unsupported");
    assert_documented(&doc, "get", "/api/v1/monitors/{id}", &r);
    let r = app.call("PUT", &one, &[], Some(monitor("x"))).await;
    r.assert_problem(409, "spec-unsupported");
    assert_documented(&doc, "put", "/api/v1/monitors/{id}", &r);
    let r = app
        .call("GET", &format!("{one}/revisions"), &[], None)
        .await;
    assert_documented(&doc, "get", "/api/v1/monitors/{id}/revisions", &r);

    // 410, then 503s.
    let other = app.create(monitor("other")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    app.call("DELETE", &format!("/api/v1/monitors/{other}"), &[], None)
        .await;
    let r = app
        .call("GET", &format!("/api/v1/monitors/{other}"), &[], None)
        .await;
    assert_documented(&doc, "get", "/api/v1/monitors/{id}", &r);
    app.store
        .set_write_failure(Some(StorageError::AmbiguousWrite("t".into())));
    let r = app
        .call(
            "POST",
            "/api/v1/monitors",
            &[("idempotency-key", "amb")],
            Some(monitor("z")),
        )
        .await;
    r.assert_problem(503, "write-outcome-unknown");
    assert_documented(&doc, "post", "/api/v1/monitors", &r);
    app.store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    for (method, path, uri) in [
        ("get", "/api/v1/monitors", "/api/v1/monitors".to_string()),
        (
            "get",
            "/api/v1/monitors/{id}/revisions",
            format!("{one}/revisions"),
        ),
        ("delete", "/api/v1/monitors/{id}", one.clone()),
        ("get", "/api/v1/nodes", "/api/v1/nodes".to_string()),
    ] {
        let r = app.call(&method.to_uppercase(), &uri, &[], None).await;
        r.assert_problem(503, "storage-unavailable");
        assert_documented(&doc, method, path, &r);
    }
}

/// Probe where domain validation flips and compare with the published schema limits.
#[test]
fn dto_constraints_match_domain_constants() {
    let doc = doc();
    let props = &doc["components"]["schemas"]["MonitorWrite"]["properties"];
    let valid = |f: &dyn Fn(&mut MonitorSpec)| {
        let mut s = spec("x");
        s.interval_secs = 600;
        s.timeout_ms = 1_000;
        f(&mut s);
        validate_spec(&s).is_ok()
    };
    let int = |v: &Value| u32::try_from(v.as_u64().unwrap()).unwrap();

    let max_name = int(&props["name"]["maxLength"]) as usize;
    assert_eq!(max_name, MONITOR_NAME_MAX_CHARS);
    assert!(valid(&|s| s.name = "é".repeat(max_name)));
    assert!(!valid(&|s| s.name = "é".repeat(max_name + 1)));
    assert_eq!(int(&props["name"]["minLength"]), 1);
    assert!(!valid(&|s| s.name = String::new()));

    let (lo, hi) = (
        int(&props["interval_seconds"]["minimum"]),
        int(&props["interval_seconds"]["maximum"]),
    );
    assert_eq!(hi, MAX_INTERVAL_SECS);
    assert!(valid(&|s| {
        s.interval_secs = lo;
        s.timeout_ms = 100
    }));
    assert!(!valid(&|s| {
        s.interval_secs = lo - 1;
        s.timeout_ms = 100
    }));
    assert!(valid(&|s| s.interval_secs = hi));
    assert!(!valid(&|s| s.interval_secs = hi + 1));

    let (lo, hi) = (
        int(&props["timeout_ms"]["minimum"]),
        int(&props["timeout_ms"]["maximum"]),
    );
    assert_eq!(hi, MAX_TIMEOUT_MS);
    assert!(valid(&|s| {
        s.interval_secs = MAX_INTERVAL_SECS;
        s.timeout_ms = lo
    }));
    assert!(!valid(&|s| {
        s.interval_secs = MAX_INTERVAL_SECS;
        s.timeout_ms = lo - 1
    }));
    assert!(valid(&|s| {
        s.interval_secs = MAX_INTERVAL_SECS;
        s.timeout_ms = hi
    }));
    assert!(!valid(&|s| {
        s.interval_secs = MAX_INTERVAL_SECS;
        s.timeout_ms = hi + 1
    }));
}

/// A node at its event stream limit answers 429 (a 503 would get it benched by a proxy), as
/// documented.
#[tokio::test]
async fn the_stream_limit_problem_validates() {
    let app = test_app_with(AppOptions {
        streams: StreamSettings {
            max_streams: 1,
            per_principal: 1,
            ..StreamSettings::default()
        },
        ..AppOptions::default()
    });
    let _held = app
        .respond(request_as(
            As::Bearer(TOKEN),
            "GET",
            "/api/v1/events",
            &[],
            None,
        ))
        .await;
    // At the node's limit, and at the caller's.
    let other = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
    for who in [As::Bearer(&other), As::Bearer(TOKEN)] {
        let r = app.call_as(who, "GET", "/api/v1/events", &[], None).await;
        r.assert_problem(429, "too-many-streams");
        assert_eq!(r.header("retry-after"), Some("10"));
        assert_documented(&doc(), "get", "/api/v1/events", &r);
    }
}

#[test]
fn operation_ids_are_unique() {
    let doc = doc();
    let mut seen = std::collections::BTreeMap::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            if let Some(id) = op["operationId"].as_str()
                && let Some(prev) = seen.insert(id.to_string(), format!("{method} {path}"))
            {
                panic!("operationId {id} is on both {prev} and {method} {path}");
            }
        }
    }
    assert!(seen.len() > 30);
}

#[test]
fn openapi_check_passes_on_fresh_generate() {
    let committed = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../openapi/openapi.json");
    let on_disk = std::fs::read_to_string(&committed)
        .unwrap_or_else(|e| panic!("{}: {e}; run `cargo xtask openapi`", committed.display()));
    assert!(
        on_disk == openapi_json(),
        "openapi/openapi.json is stale; run `cargo xtask openapi`"
    );
    assert_eq!(
        openapi_json(),
        openapi_json(),
        "generation is deterministic"
    );
}

#[tokio::test]
async fn auth_and_admin_responses_validate_against_openapi_schemas() {
    let doc = doc();
    let app = test_app();
    let check = |method: &str, path: &str, r: &Resp| assert_documented(&doc, method, path, r);

    // Sign-in configuration, a ceremony, and the session as each kind of caller.
    let r = app
        .call_as(As::Anonymous, "GET", "/api/v1/auth/config", &[], None)
        .await;
    check("get", "/api/v1/auth/config", &r);
    let r = app
        .call_as(
            As::Anonymous,
            "POST",
            "/api/v1/auth/passkey/login/start",
            &[],
            None,
        )
        .await;
    check("post", "/api/v1/auth/passkey/login/start", &r);
    let admin = app.session_for(Role::Admin).await;
    let token = app.token_with(Role::Editor, &[Scope::MonitorsRead]).await;
    for who in [
        admin.as_(),
        As::Bearer(&token),
        As::Bearer(TOKEN),
        As::Anonymous,
    ] {
        let r = app
            .call_as(who, "GET", "/api/v1/auth/session", &[], None)
            .await;
        check("get", "/api/v1/auth/session", &r);
    }

    // Users: create (and its replay), list, get, patch, enrollment, passkeys, problems, delete.
    let key = [("idempotency-key", "contract-user-1")];
    let body = json!({"username": "contract-user", "role": "editor", "display_name": "C", "email": "c@example.com"});
    let r = app
        .call_as(
            admin.as_(),
            "POST",
            "/api/v1/users",
            &key,
            Some(body.clone()),
        )
        .await;
    check("post", "/api/v1/users", &r);
    let id = r.body["user"]["id"].as_str().unwrap().to_string();
    check(
        "post",
        "/api/v1/users",
        &app.call_as(admin.as_(), "POST", "/api/v1/users", &key, Some(body))
            .await,
    );
    check(
        "post",
        "/api/v1/users",
        &app.call_as(
            admin.as_(),
            "POST",
            "/api/v1/users",
            &[],
            Some(json!({"username": "contract-user", "role": "editor"})),
        )
        .await,
    );
    check(
        "get",
        "/api/v1/users",
        &app.call_as(admin.as_(), "GET", "/api/v1/users?limit=1", &[], None)
            .await,
    );
    let user = format!("/api/v1/users/{id}");
    check(
        "get",
        "/api/v1/users/{id}",
        &app.call_as(admin.as_(), "GET", &user, &[], None).await,
    );
    for patch in [
        json!({"role": "viewer", "email": null}),
        json!({"email": "bad"}),
    ] {
        let r = app
            .call_as(admin.as_(), "PATCH", &user, &[], Some(patch))
            .await;
        check("patch", "/api/v1/users/{id}", &r);
    }
    check(
        "post",
        "/api/v1/users/{id}/enrollments",
        &app.call_as(
            admin.as_(),
            "POST",
            &format!("{user}/enrollments"),
            &[],
            None,
        )
        .await,
    );
    check(
        "get",
        "/api/v1/users/{id}/passkeys",
        &app.call_as(admin.as_(), "GET", &format!("{user}/passkeys"), &[], None)
            .await,
    );
    check(
        "post",
        "/api/v1/users/{id}/sessions/revoke",
        &app.call_as(
            admin.as_(),
            "POST",
            &format!("{user}/sessions/revoke"),
            &[],
            None,
        )
        .await,
    );

    // Tokens: own (created and listed), every user's, revocation; then the audit log.
    let editor = app.session_for(Role::Editor).await;
    let r = app
        .call_as(
            editor.as_(),
            "POST",
            "/api/v1/account/tokens",
            &[],
            Some(json!({"name": "contract", "scopes": ["monitors:read"], "expires_in_days": 7})),
        )
        .await;
    check("post", "/api/v1/account/tokens", &r);
    let token_id = r.body["id"].as_str().unwrap().to_string();
    check(
        "get",
        "/api/v1/account/tokens",
        &app.call_as(editor.as_(), "GET", "/api/v1/account/tokens", &[], None)
            .await,
    );
    // A page whose target carries a label (the token's name).
    let labelled = app
        .call_as(
            admin.as_(),
            "GET",
            "/api/v1/audit-events?limit=3",
            &[],
            None,
        )
        .await;
    check("get", "/api/v1/audit-events", &labelled);
    assert!(
        labelled.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["target"]["label"] == "contract"),
        "the token's audit event carries its name: {}",
        labelled.text
    );
    check(
        "get",
        "/api/v1/account/passkeys",
        &app.call_as(editor.as_(), "GET", "/api/v1/account/passkeys", &[], None)
            .await,
    );
    // The admin list names each token's owner.
    let owners = app
        .call_as(admin.as_(), "GET", "/api/v1/tokens", &[], None)
        .await;
    check("get", "/api/v1/tokens", &owners);
    assert!(
        owners.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "contract" && t["user_label"].is_string()),
        "the token carries its owner's username: {}",
        owners.text
    );
    check(
        "delete",
        "/api/v1/tokens/{id}",
        &app.call_as(
            admin.as_(),
            "DELETE",
            &format!("/api/v1/tokens/{token_id}"),
            &[],
            None,
        )
        .await,
    );
    check(
        "get",
        "/api/v1/audit-events",
        &app.call_as(
            admin.as_(),
            "GET",
            "/api/v1/audit-events?limit=3",
            &[],
            None,
        )
        .await,
    );
    check(
        "delete",
        "/api/v1/users/{id}",
        &app.call_as(admin.as_(), "DELETE", &user, &[], None).await,
    );
    check(
        "patch",
        "/api/v1/users/{id}",
        &app.call_as(
            admin.as_(),
            "PATCH",
            &user,
            &[],
            Some(json!({"role": "editor"})),
        )
        .await,
    );
}

/// First-run setup, at every status a client can reach.
#[tokio::test]
async fn setup_responses_validate_against_openapi_schemas() {
    async fn setup(app: &TestApp, who: As<'_>, body: Value) -> Resp {
        app.call_as(who, "POST", "/api/v1/setup", &[], Some(body))
            .await
    }
    let doc = doc();
    let check = |r: &Resp| assert_documented(&doc, "post", "/api/v1/setup", r);
    let root = json!({"username": "root"});
    // 201 (created, then resumed), 422, 401, and 403 for any other credential: five calls,
    // the address's burst.
    let app = test_app();
    let named = json!({"username": "root", "display_name": "Root"});
    check(&setup(&app, As::Bearer(TOKEN), named).await);
    check(&setup(&app, As::Bearer(TOKEN), root.clone()).await);
    check(&setup(&app, As::Bearer(TOKEN), json!({"username": "No Spaces"})).await);
    check(&setup(&app, As::Anonymous, root.clone()).await);
    let cluster = app.cluster_token_with(&[Scope::UsersWrite]).await;
    check(&setup(&app, As::Bearer(&cluster), root.clone()).await);

    // 409 when the username is someone else's, 409 once a passkey exists, then 429.
    let app = test_app();
    let (viewer, _) = app.new_enrollment(Role::Viewer).await;
    let r = app
        .call_as(
            As::Bearer(TOKEN),
            "GET",
            &format!("/api/v1/users/{viewer}"),
            &[],
            None,
        )
        .await;
    let r = setup(
        &app,
        As::Bearer(TOKEN),
        json!({"username": r.body["username"]}),
    )
    .await;
    r.assert_problem(409, "username-taken");
    check(&r);
    app.session_for(Role::Viewer).await;
    for _ in 0..4 {
        let r = setup(&app, As::Bearer(TOKEN), root.clone()).await;
        r.assert_problem(409, "setup-complete");
        check(&r);
    }
    let r = setup(&app, As::Bearer(TOKEN), root).await;
    r.assert_problem(429, "rate-limited");
    check(&r);
}

#[tokio::test]
async fn incident_and_notification_responses_validate_against_openapi_schemas() {
    use meshuptime_domain::incident::{Detected, IncidentChange, MergedInto};
    use meshuptime_domain::notify::Outcome;
    use meshuptime_storage::contract::{
        announcement_notification, attempt, incident_event, incident_id, incident_identity,
        notification,
    };
    use meshuptime_storage::{AlertingState, AlertingWrite};

    let doc = doc();
    let app = test_app();
    let check = |method: &str, path: &str, r: &Resp| assert_documented(&doc, method, path, r);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let at = |ms: i64| jiff::Timestamp::from_millisecond(ms).unwrap().to_string();
    let hour = 3_600_000;
    let monitor_id = app.create(monitor("api")).await["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Incidents: open (and its replay), list, get, every action, and the mistakes.
    let key = [("idempotency-key", "contract-incident")];
    let body =
        json!({"title": "Slow", "impact": "major", "monitors": [monitor_id], "message": "Looking"});
    let r = app
        .call("POST", "/api/v1/incidents", &key, Some(body.clone()))
        .await;
    check("post", "/api/v1/incidents", &r);
    let id = r.body["id"].as_str().unwrap().to_string();
    check(
        "post",
        "/api/v1/incidents",
        &app.call("POST", "/api/v1/incidents", &key, Some(body.clone()))
            .await,
    );
    check(
        "post",
        "/api/v1/incidents",
        &app.call(
            "POST",
            "/api/v1/incidents",
            &key,
            Some(json!({"title": "Other", "impact": "minor", "monitors": [monitor_id]})),
        )
        .await,
    );
    let one = format!("/api/v1/incidents/{id}");
    check(
        "get",
        "/api/v1/incidents/{id}",
        &app.call("GET", &one, &[], None).await,
    );
    check(
        "get",
        "/api/v1/incidents",
        &app.call("GET", "/api/v1/incidents?state=all&limit=1", &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/incidents",
        &app.call(
            "GET",
            "/api/v1/incidents?state=all&order=newest&phase=scheduled,completed",
            &[],
            None,
        )
        .await,
    );
    check(
        "get",
        "/api/v1/incidents",
        &app.call("GET", "/api/v1/incidents?phase=later", &[], None)
            .await,
    );
    let summary = app
        .call("GET", "/api/v1/incidents/summary", &[], None)
        .await;
    check("get", "/api/v1/incidents/summary", &summary);
    assert_eq!(summary.body["open"]["total"], 1);
    check(
        "get",
        "/api/v1/incidents/summary",
        &app.call(
            "GET",
            &format!("/api/v1/incidents/summary?monitor={monitor_id}"),
            &[],
            None,
        )
        .await,
    );
    check(
        "get",
        "/api/v1/incidents/summary",
        &app.call("GET", "/api/v1/incidents/summary?monitor=nope", &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/monitors/summary",
        &app.call("GET", "/api/v1/monitors/summary", &[], None).await,
    );
    for (method, path, suffix, body) in [
        (
            "post",
            "/api/v1/incidents/{id}/updates",
            "updates",
            Some(json!({"progress": "identified", "message": "Found", "impact": "critical"})),
        ),
        (
            "post",
            "/api/v1/incidents/{id}/acknowledge",
            "acknowledge",
            None,
        ),
        (
            "post",
            "/api/v1/incidents/{id}/resolve",
            "resolve",
            Some(json!({"message": "Done"})),
        ),
        ("post", "/api/v1/incidents/{id}/resolve", "resolve", None),
        ("post", "/api/v1/incidents/{id}/reopen", "reopen", None),
        ("post", "/api/v1/incidents/{id}/reopen", "reopen", None),
        (
            "post",
            "/api/v1/incidents/{id}/updates",
            "updates",
            Some(json!({"progress": "monitoring", "message": ""})),
        ),
    ] {
        let r = app
            .call("POST", &format!("{one}/{suffix}"), &[], body)
            .await;
        check(method, path, &r);
    }
    let missing = format!("/api/v1/incidents/{}", Uuid::now_v7());
    check(
        "get",
        "/api/v1/incidents/{id}",
        &app.call("GET", &missing, &[], None).await,
    );
    check(
        "post",
        "/api/v1/incidents/{id}/acknowledge",
        &app.call("POST", &format!("{missing}/acknowledge"), &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/incidents",
        &app.call("GET", "/api/v1/incidents?cursor=garbage", &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/incidents/{id}",
        &app.call("GET", "/api/v1/incidents/nope", &[], None).await,
    );
    check(
        "post",
        "/api/v1/incidents",
        &app.call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(json!({"title": "x".repeat(20_000), "impact": "major", "monitors": [monitor_id]})),
        )
        .await,
    );

    // Automatic and merged incidents carry the optional fields.
    for batch in meshuptime_storage::pack_alerting(vec![
        AlertingWrite::InsertIncident(incident_identity(1, Some(1))),
        AlertingWrite::InsertIncidentEvent(incident_event(
            1,
            1,
            1_100,
            IncidentChange::Detected(Detected {
                state: "down".into(),
                reason: "rule_met".into(),
            }),
        )),
        AlertingWrite::InsertIncident(incident_identity(2, Some(1))),
        AlertingWrite::InsertIncidentEvent(incident_event(
            2,
            2,
            1_200,
            IncidentChange::Merged(MergedInto {
                into: incident_id(1),
            }),
        )),
    ])
    .unwrap()
    {
        app.store.apply_alerting(&batch).await.unwrap();
    }
    app.projection.refresh().await.unwrap();
    for n in [1, 2] {
        check(
            "get",
            "/api/v1/incidents/{id}",
            &app.call(
                "GET",
                &format!("/api/v1/incidents/{}", incident_id(n)),
                &[],
                None,
            )
            .await,
        );
    }
    check(
        "post",
        "/api/v1/incidents/{id}/resolve",
        &app.call(
            "POST",
            &format!("/api/v1/incidents/{}/resolve", incident_id(2)),
            &[],
            None,
        )
        .await,
    );
    check(
        "get",
        "/api/v1/incidents",
        &app.call(
            "GET",
            "/api/v1/incidents?include_merged=true&state=all",
            &[],
            None,
        )
        .await,
    );

    // Maintenance: schedule (and its replay), move, cancel, and the mistakes.
    let window = |from: i64, to: i64| {
        json!({"title": "Upgrade", "monitors": [monitor_id], "starts_at": at(from),
            "ends_at": at(to), "message": "Planned"})
    };
    let key = [("idempotency-key", "contract-maintenance")];
    let body = window(now + hour, now + 2 * hour);
    let r = app
        .call("POST", "/api/v1/maintenance", &key, Some(body.clone()))
        .await;
    check("post", "/api/v1/maintenance", &r);
    let window_id = r.body["id"].as_str().unwrap().to_string();
    check(
        "post",
        "/api/v1/maintenance",
        &app.call("POST", "/api/v1/maintenance", &key, Some(body))
            .await,
    );
    let item = format!("/api/v1/maintenance/{window_id}");
    check(
        "put",
        "/api/v1/maintenance/{id}",
        &app.call("PUT", &item, &[], Some(window(now - hour, now + hour)))
            .await,
    );
    check(
        "put",
        "/api/v1/maintenance/{id}",
        &app.call(
            "PUT",
            &item,
            &[],
            Some(window(now - 3 * hour, now - 2 * hour)),
        )
        .await,
    );
    check(
        "post",
        "/api/v1/maintenance/{id}/cancel",
        &app.call("POST", &format!("{item}/cancel"), &[], None).await,
    );
    check(
        "post",
        "/api/v1/maintenance/{id}/cancel",
        &app.call("POST", &format!("{item}/cancel"), &[], None).await,
    );
    check(
        "get",
        "/api/v1/incidents",
        &app.call(
            "GET",
            "/api/v1/incidents?kind=maintenance&state=all",
            &[],
            None,
        )
        .await,
    );

    // Channels: create (and its replay), list, get, replace, test, delete, and the mistakes.
    let key = [("idempotency-key", "contract-channel")];
    let channel = json!({"name": "ops", "target": {"type": "webhook", "url": "https://example.com/h", "secret_ref": "k"},
        "monitors": [monitor_id], "events": ["opened", "resolved"]});
    let r = app
        .call(
            "POST",
            "/api/v1/notification-channels",
            &key,
            Some(channel.clone()),
        )
        .await;
    check("post", "/api/v1/notification-channels", &r);
    let channel_id = r.body["id"].as_str().unwrap().to_string();
    let etag = r.header("etag").unwrap().to_string();
    check(
        "post",
        "/api/v1/notification-channels",
        &app.call(
            "POST",
            "/api/v1/notification-channels",
            &key,
            Some(channel.clone()),
        )
        .await,
    );
    for target in [
        json!({"type": "email", "to": ["ops@example.com"]}),
        json!({"type": "discord", "url_ref": "chat"}),
    ] {
        check(
            "post",
            "/api/v1/notification-channels",
            &app.call(
                "POST",
                "/api/v1/notification-channels",
                &[],
                Some(json!({"name": "other", "target": target, "monitors": "all"})),
            )
            .await,
        );
    }
    check(
        "post",
        "/api/v1/notification-channels",
        &app.call(
            "POST",
            "/api/v1/notification-channels",
            &[],
            Some(json!({"name": "leak", "target": {"type": "slack", "url_ref": "x", "url": "https://hooks.slack.com/y"}, "monitors": "all"})),
        )
        .await,
    );
    let channel_uri = format!("/api/v1/notification-channels/{channel_id}");
    check(
        "get",
        "/api/v1/notification-channels",
        &app.call("GET", "/api/v1/notification-channels?limit=2", &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/notification-channels/{id}",
        &app.call("GET", &channel_uri, &[], None).await,
    );
    check(
        "put",
        "/api/v1/notification-channels/{id}",
        &app.call(
            "PUT",
            &channel_uri,
            &[("if-match", &etag)],
            Some(channel.clone()),
        )
        .await,
    );
    check(
        "put",
        "/api/v1/notification-channels/{id}",
        &app.call(
            "PUT",
            &channel_uri,
            &[("if-match", &etag)],
            Some(channel.clone()),
        )
        .await,
    );
    let key = [("idempotency-key", "contract-test")];
    let test_uri = format!("{channel_uri}/test");
    let r = app.call("POST", &test_uri, &key, None).await;
    check("post", "/api/v1/notification-channels/{id}/test", &r);
    check(
        "post",
        "/api/v1/notification-channels/{id}/test",
        &app.call("POST", &test_uri, &key, None).await,
    );
    check(
        "post",
        "/api/v1/notification-channels/{id}/test",
        &app.call(
            "POST",
            &format!("/api/v1/notification-channels/{}/test", Uuid::now_v7()),
            &[],
            None,
        )
        .await,
    );

    // Notifications: list, retry (409 while pending, 200 once dead), the mistakes.
    let seeded = notification(0x51, 0xC0, now - 1_000);
    let seeded_id = seeded.notification_id.clone();
    let announced = announcement_notification(0x52, 0xA0, 0xC0, now - 900);
    for batch in meshuptime_storage::pack_alerting(vec![
        AlertingWrite::InsertNotification(seeded),
        AlertingWrite::InsertAttempt(attempt(1, &seeded_id, now - 500, Outcome::Dead)),
        AlertingWrite::InsertNotification(announced),
    ])
    .unwrap()
    {
        app.store.apply_alerting(&batch).await.unwrap();
    }
    // An announcement's notification, by announcement and by event.
    for query in [
        format!(
            "announcement={}",
            meshuptime_storage::contract::doc_id(0xA0)
        ),
        "on=announcement".to_string(),
    ] {
        let r = app
            .call("GET", &format!("/api/v1/notifications?{query}"), &[], None)
            .await;
        assert_eq!(r.body["items"][0]["on"], "announcement", "{}", r.text);
        assert!(
            r.body["items"][0]["announcement_id"].is_string(),
            "{}",
            r.text
        );
        check("get", "/api/v1/notifications", &r);
    }
    check(
        "get",
        "/api/v1/notifications",
        &app.call("GET", "/api/v1/notifications?announcement=nope", &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/notifications",
        &app.call("GET", "/api/v1/notifications?limit=1", &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/notifications",
        &app.call("GET", "/api/v1/notifications?state=nope", &[], None)
            .await,
    );
    let retry = format!("/api/v1/notifications/{seeded_id}/retry");
    check(
        "post",
        "/api/v1/notifications/{id}/retry",
        &app.call("POST", &retry, &[], None).await,
    );
    check(
        "post",
        "/api/v1/notifications/{id}/retry",
        &app.call("POST", &retry, &[], None).await,
    );
    check(
        "post",
        "/api/v1/notifications/{id}/retry",
        &app.call("POST", "/api/v1/notifications/zz/retry", &[], None)
            .await,
    );
    check(
        "post",
        "/api/v1/notifications/{id}/retry",
        &app.call(
            "POST",
            &format!("/api/v1/notifications/{}/retry", "0".repeat(32)),
            &[],
            None,
        )
        .await,
    );

    // Deleting a channel: 412 for a stale version, 204, then 404.
    check(
        "delete",
        "/api/v1/notification-channels/{id}",
        &app.call("DELETE", &channel_uri, &[("if-match", &etag)], None)
            .await,
    );
    check(
        "delete",
        "/api/v1/notification-channels/{id}",
        &app.call("DELETE", &channel_uri, &[], None).await,
    );
    check(
        "delete",
        "/api/v1/notification-channels/{id}",
        &app.call("DELETE", &channel_uri, &[], None).await,
    );
}

/// Every status page route, at every status a client can reach, answers as documented.
#[tokio::test]
async fn status_page_responses_validate_against_openapi_schemas() {
    let doc = doc();
    let app = test_app();
    let check = |method: &str, path: &str, r: &Resp| assert_documented(&doc, method, path, r);
    let m = app.create(monitor("api")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gone = app.create(monitor("old")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let page = |slug: &str| {
        json!({"slug": slug, "title": "Acme", "description": "All systems", "public": true,
            "domains": [format!("{slug}.acme.example")],
            "sections": [{"name": "API", "components": [{"monitor_id": m, "name": "REST"}]}]})
    };
    // The first page also shows a monitor that is deleted later.
    let mut first = page("status");
    first["sections"][0]["components"]
        .as_array_mut()
        .unwrap()
        .push(json!({"monitor_id": gone, "name": "Old"}));
    const PAGES: &str = "/api/v1/status-pages";
    const PAGE: &str = "/api/v1/status-pages/{id}";

    // Create: 201, a replay, a reused key, a clash, invalid, malformed, not JSON, too big.
    let key = [("idempotency-key", "contract-page")];
    let r = app.call("POST", PAGES, &key, Some(first.clone())).await;
    assert_eq!(r.status.as_u16(), 201, "{}", r.text);
    check("post", PAGES, &r);
    let id = r.body["id"].as_str().unwrap().to_string();
    let etag = r.header("etag").unwrap().to_string();
    check(
        "post",
        PAGES,
        &app.call("POST", PAGES, &key, Some(first)).await,
    );
    app.call("POST", PAGES, &[], Some(page("second"))).await;
    check(
        "post",
        PAGES,
        &app.call("POST", PAGES, &key, Some(page("other"))).await,
    );
    let clash = app.call("POST", PAGES, &[], Some(page("status"))).await;
    clash.assert_problem(409, "slug-taken");
    check("post", PAGES, &clash);
    let mut invalid = page("api");
    invalid["title"] = json!("");
    check(
        "post",
        PAGES,
        &app.call("POST", PAGES, &[], Some(invalid.clone())).await,
    );
    check(
        "post",
        PAGES,
        &app.send(
            Request::post(PAGES)
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from("{"))
                .unwrap(),
        )
        .await,
    );
    check(
        "post",
        PAGES,
        &app.send(
            Request::post(PAGES)
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "text/plain")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await,
    );
    let mut huge = page("huge");
    huge["description"] = json!("x".repeat(17 * 1024));
    let r = app.call("POST", PAGES, &[], Some(huge)).await;
    r.assert_problem(413, "payload-too-large");
    check("post", PAGES, &r);

    // A monitor deleted after the page was written is a problem, shown in every view.
    app.call("DELETE", &format!("/api/v1/monitors/{gone}"), &[], None)
        .await;
    let one = format!("{PAGES}/{id}");
    let r = app.call("GET", &one, &[], None).await;
    assert_eq!(r.body["problems"][0]["code"], "monitor-missing");
    check("get", PAGE, &r);
    check(
        "get",
        PAGE,
        &app.call("GET", &format!("{PAGES}/{}", Uuid::now_v7()), &[], None)
            .await,
    );
    check(
        "get",
        PAGE,
        &app.call("GET", &format!("{PAGES}/nope"), &[], None).await,
    );

    // Listing and counting.
    let r = app
        .call("GET", &format!("{PAGES}?limit=1&sort=updated"), &[], None)
        .await;
    assert!(r.body["next_cursor"].is_string());
    check("get", PAGES, &r);
    check(
        "get",
        PAGES,
        &app.call("GET", &format!("{PAGES}?problems=true&q=sta"), &[], None)
            .await,
    );
    let cursor = r.body["next_cursor"].as_str().unwrap().to_string();
    check(
        "get",
        PAGES,
        &app.call("GET", &format!("{PAGES}?cursor={cursor}"), &[], None)
            .await,
    );
    check(
        "get",
        PAGES,
        &app.call("GET", &format!("{PAGES}?limit=0"), &[], None)
            .await,
    );
    check(
        "get",
        "/api/v1/status-pages/summary",
        &app.call("GET", "/api/v1/status-pages/summary", &[], None)
            .await,
    );

    // Replace: 200, 412, 409, 422, 404, a malformed If-Match.
    let r = app
        .call("PUT", &one, &[("if-match", &etag)], Some(page("status")))
        .await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text);
    check("put", PAGE, &r);
    check(
        "put",
        PAGE,
        &app.call("PUT", &one, &[("if-match", &etag)], Some(page("status")))
            .await,
    );
    check(
        "put",
        PAGE,
        &app.call("PUT", &one, &[], Some(page("second"))).await,
    );
    check(
        "put",
        PAGE,
        &app.call("PUT", &one, &[], Some(invalid)).await,
    );
    check(
        "put",
        PAGE,
        &app.call(
            "PUT",
            &format!("{PAGES}/{}", Uuid::now_v7()),
            &[],
            Some(page("x1")),
        )
        .await,
    );
    check(
        "put",
        PAGE,
        &app.call(
            "PUT",
            &one,
            &[("if-match", "\"nope\"")],
            Some(page("status")),
        )
        .await,
    );

    // Delete: 412, 204, 404.
    check(
        "delete",
        PAGE,
        &app.call("DELETE", &one, &[("if-match", &etag)], None).await,
    );
    check("delete", PAGE, &app.call("DELETE", &one, &[], None).await);
    check("delete", PAGE, &app.call("DELETE", &one, &[], None).await);

    // Storage unavailable: 503 on every route that reads it.
    app.store
        .set_failure(Some(StorageError::Unavailable("connection refused".into())));
    for (method, path, uri, body) in [
        ("get", PAGES, PAGES.to_string(), None),
        (
            "get",
            "/api/v1/status-pages/summary",
            "/api/v1/status-pages/summary".to_string(),
            None,
        ),
        ("get", PAGE, one.clone(), None),
        ("post", PAGES, PAGES.to_string(), Some(page("down"))),
        ("put", PAGE, one.clone(), Some(page("down"))),
        ("delete", PAGE, one.clone(), None),
    ] {
        let r = app.call(&method.to_uppercase(), &uri, &[], body).await;
        r.assert_problem(503, "storage-unavailable");
        check(method, path, &r);
    }
    app.store.set_failure(None);
}

/// Previews, live blocks, counts by overall state and the 409 `conflicts` extension, over a
/// page with something of every public kind: each response validates against its schema, and
/// the public summary's schemas are closed, so a field the summary gains without its mirror
/// (`PublicSummaryDto`) fails here.
#[tokio::test]
async fn status_page_previews_and_live_states_validate_against_openapi_schemas() {
    let doc = doc();
    let app = test_app();
    let check = |method: &str, path: &str, r: &Resp| assert_documented(&doc, method, path, r);
    let world = status_world(&app).await;
    const PAGES: &str = "/api/v1/status-pages";
    const PREVIEW: &str = "/api/v1/status-pages/{id}/preview";
    const DRAFT: &str = "/api/v1/status-pages/preview";
    let one = format!("{PAGES}/{}", world.page);
    let saved = format!("{one}/preview");
    let page = |slug: &str, uptime_days: u32| {
        json!({"slug": slug, "title": "Draft", "public": false, "uptime_days": uptime_days,
            "sections": [{"name": "S", "components": [{"monitor_id": world.monitors[0], "name": "API"}]}]})
    };

    // Saved: a rich summary, every optional field both set and null somewhere.
    let r = app.call("GET", &saved, &[], None).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text);
    assert!(r.body["incidents"]["active"].as_array().unwrap().len() == 1);
    assert!(r.body["incidents"]["recent"].as_array().unwrap().len() == 2);
    assert!(r.body["maintenance"]["active"].as_array().unwrap().len() == 1);
    assert!(r.body["maintenance"]["upcoming"].as_array().unwrap().len() == 1);
    assert!(r.body["announcements"].as_array().unwrap().len() == 1);
    check("get", PREVIEW, &r);
    check(
        "get",
        PREVIEW,
        &app.call(
            "GET",
            &format!("{PAGES}/{}/preview", Uuid::now_v7()),
            &[],
            None,
        )
        .await,
    );
    check(
        "get",
        PREVIEW,
        &app.call("GET", &format!("{PAGES}/nope/preview"), &[], None)
            .await,
    );
    // The HTML preview and its assets: documented statuses and content types; their problems
    // validate.
    const HTML: &str = "/api/v1/status-pages/{id}/preview.html";
    const ASSET: &str = "/api/v1/status-pages/assets/{version}/{file}";
    let r = app
        .call("GET", &format!("{one}/preview.html"), &[], None)
        .await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text);
    assert!(
        doc["paths"][HTML]["get"]["responses"]["200"]["content"]["text/html; charset=utf-8"]
            .is_object()
    );
    for uri in [
        format!("{PAGES}/{}/preview.html", Uuid::now_v7()),
        format!("{PAGES}/nope/preview.html"),
    ] {
        check("get", HTML, &app.call("GET", &uri, &[], None).await);
    }
    let version = app.theme_version();
    let r = app
        .call(
            "GET",
            &format!("{PAGES}/assets/{version}/style.css"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status.as_u16(), 200);
    assert!(doc["paths"][ASSET]["get"]["responses"]["200"].is_object());
    assert!(
        doc["paths"][ASSET]["get"].get("security").is_none(),
        "public"
    );
    check(
        "get",
        ASSET,
        &app.call(
            "GET",
            &format!("{PAGES}/assets/{version}/nope.css"),
            &[],
            None,
        )
        .await,
    );

    // Unsaved: without uptime, with a clash, as an edit, and every refusal.
    let r = app.call("POST", DRAFT, &[], Some(page("draft", 0))).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text);
    assert!(
        r.body["summary"]["sections"][0]["components"][0]
            .get("uptime")
            .is_none()
    );
    check("post", DRAFT, &r);
    let r = app.call("POST", DRAFT, &[], Some(page("acme", 3))).await;
    assert_eq!(r.body["conflicts"][0]["field"], "slug", "{}", r.text);
    check("post", DRAFT, &r);
    check(
        "post",
        DRAFT,
        &app.call(
            "POST",
            &format!("{DRAFT}?id={}", world.page),
            &[],
            Some(page("acme", 3)),
        )
        .await,
    );
    for q in [format!("?id={}", Uuid::now_v7()), "?id=nope".to_string()] {
        check(
            "post",
            DRAFT,
            &app.call("POST", &format!("{DRAFT}{q}"), &[], Some(page("x1", 3)))
                .await,
        );
    }
    let mut invalid = page("draft", 3);
    invalid["uptime_days"] = json!(91);
    let r = app.call("POST", DRAFT, &[], Some(invalid)).await;
    r.assert_problem(422, "validation-failed");
    check("post", DRAFT, &r);
    let mut huge = page("huge", 3);
    huge["description"] = json!("x".repeat(17 * 1024));
    check(
        "post",
        DRAFT,
        &app.call("POST", DRAFT, &[], Some(huge)).await,
    );
    for (content_type, body) in [("application/json", "{"), ("text/plain", "{}")] {
        check(
            "post",
            DRAFT,
            &app.send(
                Request::post(DRAFT)
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .header("content-type", content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await,
        );
    }

    // Live blocks (set and null), the overall filter and the counts by overall state.
    let r = app.call("GET", &one, &[], None).await;
    assert!(r.body["live"].is_object(), "{}", r.text);
    check("get", "/api/v1/status-pages/{id}", &r);
    let made = app.call("POST", PAGES, &[], Some(page("later", 3))).await;
    assert!(made.body["live"].is_null());
    check("post", PAGES, &made);
    let r = app.call("GET", PAGES, &[], None).await;
    assert!(
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["live"].is_null())
    );
    assert!(
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["live"].is_object())
    );
    check("get", PAGES, &r);
    check(
        "get",
        PAGES,
        &app.call("GET", &format!("{PAGES}?overall=partial_outage"), &[], None)
            .await,
    );
    check(
        "get",
        PAGES,
        &app.call("GET", &format!("{PAGES}?overall=nope"), &[], None)
            .await,
    );
    let r = app
        .call("GET", &format!("{PAGES}/summary"), &[], None)
        .await;
    assert_eq!(r.body["by_overall"]["partial_outage"], 1, "{}", r.text);
    check("get", "/api/v1/status-pages/summary", &r);

    // A clash on create and on replace: 409 with `conflicts`.
    let mut clash = page("acme", 3);
    clash["domains"] = json!(["later.acme.example"]);
    let r = app.call("POST", PAGES, &[], Some(clash.clone())).await;
    r.assert_problem(409, "slug-taken");
    assert_eq!(r.body["conflicts"][0]["path"], "slug");
    check("post", PAGES, &r);
    let r = app
        .call(
            "PUT",
            &format!("{PAGES}/{}", made.body["id"].as_str().unwrap()),
            &[],
            Some(clash),
        )
        .await;
    r.assert_problem(409, "slug-taken");
    check("put", "/api/v1/status-pages/{id}", &r);

    // Storage unavailable.
    app.store
        .set_failure(Some(StorageError::Unavailable("connection refused".into())));
    let r = app.call("GET", &saved, &[], None).await;
    r.assert_problem(503, "storage-unavailable");
    check("get", PREVIEW, &r);
    let r = app.call("POST", DRAFT, &[], Some(page("down", 3))).await;
    r.assert_problem(503, "storage-unavailable");
    check("post", DRAFT, &r);
    app.store.set_failure(None);

    // Every object schema the public summary reaches is closed.
    let schemas = &doc["components"]["schemas"];
    let mut todo = vec!["PublicSummaryDto".to_string()];
    let mut seen = std::collections::BTreeSet::new();
    while let Some(name) = todo.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let schema = &schemas[&name];
        assert!(!schema.is_null(), "{name} is not a component");
        if schema["type"] == "object" {
            assert_eq!(
                schema["additionalProperties"],
                json!(false),
                "{name} must be closed"
            );
            // Every key is always sent (`null` when empty), but `uptime` (absent without bars).
            let required: Vec<&str> = schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.as_str().unwrap())
                .collect();
            for key in schema["properties"].as_object().unwrap().keys() {
                assert!(
                    required.contains(&key.as_str()) || key == "uptime",
                    "{name}.{key} must be required"
                );
            }
        }
        let text = schema.to_string();
        for part in text.split("#/components/schemas/").skip(1) {
            todo.push(part.split('"').next().unwrap().to_string());
        }
    }
    assert!(seen.len() >= 12, "{seen:?}");
}

/// The 409 `slug-taken` and `domain-taken` bodies list every clashing value of the request by
/// its path: documented on the problem schema and on both writes.
#[test]
fn claim_conflicts_are_documented() {
    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    let conflicts = &schemas["Problem"]["properties"]["conflicts"];
    assert!(!conflicts.is_null(), "{}", schemas["Problem"]);
    assert!(
        conflicts.to_string().contains("ProblemConflict"),
        "{conflicts}"
    );
    let item = &schemas["ProblemConflict"];
    assert_eq!(item["required"], json!(["path", "value"]));
    for (method, path) in [
        ("post", "/api/v1/status-pages"),
        ("put", "/api/v1/status-pages/{id}"),
    ] {
        let text = doc["paths"][path][method]["responses"]["409"]["description"]
            .as_str()
            .unwrap();
        assert!(text.contains("`conflicts`"), "{method} {path}: {text}");
    }
}

/// What announcement notifications (design §D6) add to the contract is documented: the
/// `announcement` event (for channels and notifications), a notification's
/// `announcement_id`, the `announcement` filter and an announcement's `notified_at`.
#[test]
fn announcement_notifications_are_documented() {
    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    for enumeration in ["NotifyOnDto", "ChannelEventDto"] {
        assert!(
            schemas[enumeration]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("announcement")),
            "{enumeration}"
        );
    }
    let id = &schemas["NotificationResponse"]["properties"]["announcement_id"];
    assert_eq!(id["format"], "uuid");
    let at = &schemas["AnnouncementResponse"]["properties"]["notified_at"];
    assert_eq!(at["type"], json!(["string", "null"]));
    let params = doc["paths"]["/api/v1/notifications"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let filter = params
        .iter()
        .find(|p| p["name"] == "announcement")
        .expect("the announcement filter is documented");
    assert_eq!(filter["schema"]["format"], "uuid");
}

/// Every announcement route, at every status a client can reach, answers as documented.
#[tokio::test]
async fn announcement_responses_validate_against_openapi_schemas() {
    let doc = doc();
    let app = test_app();
    let check = |method: &str, path: &str, r: &Resp| assert_documented(&doc, method, path, r);
    let m = app.create(monitor("api")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let page = app
        .call(
            "POST",
            "/api/v1/status-pages",
            &[],
            Some(json!({"slug": "status", "title": "Acme", "public": true,
                "sections": [{"name": "API", "components": [{"monitor_id": m, "name": "REST"}]}]})),
        )
        .await;
    let page_id = page.body["id"].as_str().unwrap().to_string();
    let announcement = |title: &str| {
        json!({"title": title, "body": "Expect brief errors.\nSee https://status.acme.example/",
            "severity": "critical", "pages": [page_id], "published": true,
            "starts_at": "2999-01-01T00:00:00Z", "ends_at": "2999-01-02T00:00:00Z", "notify": true})
    };
    const ALL: &str = "/api/v1/announcements";
    const ONE: &str = "/api/v1/announcements/{id}";
    const EXPIRE: &str = "/api/v1/announcements/{id}/expire";
    const SUMMARY: &str = "/api/v1/announcements/summary";

    // Create: 201, a replay, a reused key, invalid, malformed, not JSON, too big.
    let key = [("idempotency-key", "contract-announcement")];
    let r = app
        .call("POST", ALL, &key, Some(announcement("Upgrade")))
        .await;
    assert_eq!(r.status.as_u16(), 201, "{}", r.text);
    assert!(
        r.body["notified_at"].is_string(),
        "published with notify: {}",
        r.text
    );
    check("post", ALL, &r);
    let id = r.body["id"].as_str().unwrap().to_string();
    let etag = r.header("etag").unwrap().to_string();
    check(
        "post",
        ALL,
        &app.call("POST", ALL, &key, Some(announcement("Upgrade")))
            .await,
    );
    check(
        "post",
        ALL,
        &app.call("POST", ALL, &key, Some(announcement("Other")))
            .await,
    );
    let mut invalid = announcement("");
    invalid["pages"] = json!([Uuid::now_v7()]);
    let r = app.call("POST", ALL, &[], Some(invalid.clone())).await;
    r.assert_problem(422, "validation-failed");
    check("post", ALL, &r);
    for (content_type, body) in [("application/json", "{"), ("text/plain", "{}")] {
        check(
            "post",
            ALL,
            &app.send(
                Request::post(ALL)
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .header("content-type", content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await,
        );
    }
    let mut huge = announcement("Huge");
    huge["body"] = json!("x".repeat(17 * 1024));
    let r = app.call("POST", ALL, &[], Some(huge)).await;
    r.assert_problem(413, "payload-too-large");
    check("post", ALL, &r);

    // Read, list, count.
    let one = format!("{ALL}/{id}");
    check("get", ONE, &app.call("GET", &one, &[], None).await);
    check(
        "get",
        ONE,
        &app.call("GET", &format!("{ALL}/{}", Uuid::now_v7()), &[], None)
            .await,
    );
    check(
        "get",
        ONE,
        &app.call("GET", &format!("{ALL}/nope"), &[], None).await,
    );
    app.call("POST", ALL, &[], Some(announcement("Second")))
        .await;
    let r = app.call("GET", &format!("{ALL}?limit=1"), &[], None).await;
    assert!(r.body["next_cursor"].is_string());
    check("get", ALL, &r);
    let cursor = r.body["next_cursor"].as_str().unwrap().to_string();
    check(
        "get",
        ALL,
        &app.call(
            "GET",
            &format!("{ALL}?cursor={cursor}&state=scheduled,draft&page={page_id}"),
            &[],
            None,
        )
        .await,
    );
    for bad in [
        "limit=0",
        "state=live",
        &format!("order=oldest&cursor={cursor}"),
    ] {
        let r = app.call("GET", &format!("{ALL}?{bad}"), &[], None).await;
        r.assert_problem(400, "invalid-request");
        check("get", ALL, &r);
    }
    let r = app.call("GET", SUMMARY, &[], None).await;
    assert_eq!(r.body["total"], 2);
    check("get", SUMMARY, &r);
    check(
        "get",
        SUMMARY,
        &app.call("GET", &format!("{SUMMARY}?page={page_id}"), &[], None)
            .await,
    );
    check(
        "get",
        SUMMARY,
        &app.call("GET", &format!("{SUMMARY}?page=nope"), &[], None)
            .await,
    );

    // Replace: 200, 412, 422, 404, a malformed If-Match.
    let r = app
        .call(
            "PUT",
            &one,
            &[("if-match", &etag)],
            Some(announcement("Edited")),
        )
        .await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text);
    check("put", ONE, &r);
    check(
        "put",
        ONE,
        &app.call(
            "PUT",
            &one,
            &[("if-match", &etag)],
            Some(announcement("Stale")),
        )
        .await,
    );
    check("put", ONE, &app.call("PUT", &one, &[], Some(invalid)).await);
    check(
        "put",
        ONE,
        &app.call(
            "PUT",
            &format!("{ALL}/{}", Uuid::now_v7()),
            &[],
            Some(announcement("Nowhere")),
        )
        .await,
    );
    check(
        "put",
        ONE,
        &app.call(
            "PUT",
            &one,
            &[("if-match", "\"nope\"")],
            Some(announcement("Bad")),
        )
        .await,
    );

    // Expire: 412, 200, 409, 404.
    let expire = format!("{one}/expire");
    check(
        "post",
        EXPIRE,
        &app.call("POST", &expire, &[("if-match", &etag)], None)
            .await,
    );
    let r = app.call("POST", &expire, &[], None).await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text);
    check("post", EXPIRE, &r);
    let r = app.call("POST", &expire, &[], None).await;
    r.assert_problem(409, "announcement-not-live");
    check("post", EXPIRE, &r);
    check(
        "post",
        EXPIRE,
        &app.call(
            "POST",
            &format!("{ALL}/{}/expire", Uuid::now_v7()),
            &[],
            None,
        )
        .await,
    );

    // Delete: 412, 204, 404. A page deleted since is a problem, in every view.
    app.call(
        "DELETE",
        &format!("/api/v1/status-pages/{page_id}"),
        &[],
        None,
    )
    .await;
    let r = app.call("GET", &one, &[], None).await;
    assert_eq!(r.body["problems"][0]["code"], "page-missing");
    assert_eq!(r.body["problems"][0]["path"], "pages.0");
    check("get", ONE, &r);
    let current = app.call("GET", &one, &[], None).await;
    let current = current.header("etag").unwrap().to_string();
    check(
        "delete",
        ONE,
        &app.call("DELETE", &one, &[("if-match", &etag)], None).await,
    );
    check(
        "delete",
        ONE,
        &app.call("DELETE", &one, &[("if-match", &current)], None)
            .await,
    );
    check("delete", ONE, &app.call("DELETE", &one, &[], None).await);

    // Storage unavailable: 503 on every route; a write of unknown outcome: 503 naming it.
    app.store
        .set_failure(Some(StorageError::Unavailable("connection refused".into())));
    for (method, path, uri, body) in [
        ("get", ALL, ALL.to_string(), None),
        ("get", SUMMARY, SUMMARY.to_string(), None),
        ("get", ONE, one.clone(), None),
        ("post", ALL, ALL.to_string(), Some(announcement("down"))),
        ("put", ONE, one.clone(), Some(announcement("down"))),
        ("delete", ONE, one.clone(), None),
        ("post", EXPIRE, expire.clone(), None),
    ] {
        let r = app.call(&method.to_uppercase(), &uri, &[], body).await;
        r.assert_problem(503, "storage-unavailable");
        check(method, path, &r);
    }
    app.store.set_failure(None);
}

/// A write of unknown outcome answers 503 `write-outcome-unknown` with the resource to check,
/// as documented, for both config resources (and never carries the store's text).
#[tokio::test]
async fn config_write_failures_match_the_documented_503() {
    let doc = doc();
    let app = test_app();
    let check = |method: &str, path: &str, r: &Resp| assert_documented(&doc, method, path, r);
    let m = app.create(monitor("api")).await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let page = json!({"slug": "status", "title": "Acme", "public": true,
        "sections": [{"name": "API", "components": [{"monitor_id": m, "name": "REST"}]}]});
    let announcement = json!({"title": "A", "body": "B", "severity": "info", "pages": "all",
        "published": true});
    let made = app
        .call("POST", "/api/v1/status-pages", &[], Some(page.clone()))
        .await;
    let page_uri = format!("/api/v1/status-pages/{}", made.body["id"].as_str().unwrap());
    let made = app
        .call(
            "POST",
            "/api/v1/announcements",
            &[],
            Some(announcement.clone()),
        )
        .await;
    let ann_uri = format!(
        "/api/v1/announcements/{}",
        made.body["id"].as_str().unwrap()
    );
    app.store
        .set_write_failure(Some(StorageError::AmbiguousWrite(
            "SELECT * FROM config_doc_events: timed out".into(),
        )));
    let mut other_page = page.clone();
    other_page["slug"] = json!("other");
    for (method, path, uri, body) in [
        (
            "post",
            "/api/v1/status-pages",
            "/api/v1/status-pages".to_string(),
            Some(other_page),
        ),
        (
            "put",
            "/api/v1/status-pages/{id}",
            page_uri.clone(),
            Some(page),
        ),
        ("delete", "/api/v1/status-pages/{id}", page_uri, None),
        (
            "post",
            "/api/v1/announcements",
            "/api/v1/announcements".to_string(),
            Some(announcement.clone()),
        ),
        (
            "put",
            "/api/v1/announcements/{id}",
            ann_uri.clone(),
            Some(announcement),
        ),
        (
            "delete",
            "/api/v1/announcements/{id}",
            ann_uri.clone(),
            None,
        ),
        (
            "post",
            "/api/v1/announcements/{id}/expire",
            format!("{ann_uri}/expire"),
            None,
        ),
    ] {
        let r = app.call(&method.to_uppercase(), &uri, &[], body).await;
        r.assert_problem(503, "write-outcome-unknown");
        assert!(
            r.body["resource_id"].is_string(),
            "{method} {uri}: {}",
            r.text
        );
        assert!(!r.text.contains("SELECT"), "{}", r.text);
        check(method, path, &r);
    }
    app.store.set_write_failure(None);
}

/// The published limits of announcement writes are the domain's, where its validation flips.
#[test]
fn announcement_limits_match_domain_constants() {
    use meshuptime_domain::ids::ConfigDocId;
    use meshuptime_domain::status::{
        AnnouncementSpec, MAX_ANNOUNCEMENT_BODY_CHARS, MAX_ANNOUNCEMENT_PAGES,
        MAX_ANNOUNCEMENT_TITLE_CHARS, MAX_ANNOUNCEMENTS, MIN_ANNOUNCEMENT_PAGES, PageSelector,
        Severity,
    };

    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    let n = |v: &Value| usize::try_from(v.as_u64().unwrap()).unwrap();
    let write = &schemas["AnnouncementWrite"]["properties"];
    let base = || AnnouncementSpec {
        title: "t".into(),
        body: "b".into(),
        severity: Severity::Info,
        pages: PageSelector::All,
        published: true,
        starts_at_ms: None,
        ends_at_ms: None,
        notify: false,
    };
    let valid = |f: &dyn Fn(&mut AnnouncementSpec)| {
        let mut s = base();
        f(&mut s);
        s.validate().is_ok()
    };
    // The character limits flip where the schema says; ASCII keeps the body inside the
    // document's byte budget (4096), which is its own violation.
    for (field, max, ch, set) in [
        (
            "title",
            MAX_ANNOUNCEMENT_TITLE_CHARS,
            "é",
            (|s: &mut AnnouncementSpec, v: String| s.title = v)
                as fn(&mut AnnouncementSpec, String),
        ),
        ("body", MAX_ANNOUNCEMENT_BODY_CHARS, "a", |s, v| s.body = v),
    ] {
        assert_eq!(n(&write[field]["maxLength"]), max, "{field}");
        assert_eq!(n(&write[field]["minLength"]), 1, "{field}");
        assert!(valid(&|s| set(s, ch.repeat(max))), "{field}");
        assert!(!valid(&|s| set(s, ch.repeat(max + 1))), "{field}");
        assert!(!valid(&|s| set(s, String::new())), "{field}");
    }
    // Pages: "all", or 1-20 distinct ids.
    let pages = write["pages"]["oneOf"].as_array().unwrap();
    assert_eq!(pages[0]["enum"], json!(["all"]));
    assert_eq!(n(&pages[1]["minItems"]), MIN_ANNOUNCEMENT_PAGES);
    assert_eq!(n(&pages[1]["maxItems"]), MAX_ANNOUNCEMENT_PAGES);
    assert_eq!(pages[1]["uniqueItems"], true);
    let ids = |k: usize| {
        PageSelector::Only(
            (0..k)
                .map(|i| ConfigDocId::from_uuid(Uuid::from_u128(i as u128 + 1)))
                .collect(),
        )
    };
    assert!(valid(&|s| s.pages = ids(MAX_ANNOUNCEMENT_PAGES)));
    assert!(!valid(&|s| s.pages = ids(MAX_ANNOUNCEMENT_PAGES + 1)));
    assert!(valid(&|s| s.pages = ids(MIN_ANNOUNCEMENT_PAGES)));
    assert!(!valid(&|s| s.pages = ids(MIN_ANNOUNCEMENT_PAGES - 1)));
    // The summary says how many an install may have, and the response carries every state.
    assert!(
        schemas["AnnouncementsSummaryResponse"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("max"))
    );
    assert_eq!(
        schemas["AnnouncementStateDto"]["enum"],
        json!(["draft", "scheduled", "active", "expired"])
    );
    assert_eq!(MAX_ANNOUNCEMENTS, 500);
    // The listing's parameters.
    let params = doc["paths"]["/api/v1/announcements"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let names: Vec<&str> = params.iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["limit", "cursor", "order", "state", "page"]);
    assert_eq!(
        schemas["AnnouncementOrderDto"]["enum"],
        json!(["newest", "oldest"])
    );
}

/// The status page schema lists the reserved slugs and the shape of a domain, where a client
/// can read them (review #7), and they are the domain's.
#[test]
fn status_page_schema_lists_reserved_slugs_and_hostname_shapes() {
    use meshuptime_domain::status::{
        HOSTNAME_PATTERN, Hostname, RESERVED_SLUGS, SLUG_PATTERN, Slug,
    };

    let doc = doc();
    let write = &doc["components"]["schemas"]["StatusPageWrite"]["properties"];
    // Reserved slugs: the list is the domain's, every one is refused, and each is otherwise
    // well-formed (so only the list keeps it out).
    let listed: Vec<&str> = write["slug"]["x-reserved-slugs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(listed, RESERVED_SLUGS);
    // The prose points at the list rather than repeating it (the two would drift).
    let description = write["slug"]["description"].as_str().unwrap();
    assert!(description.contains("x-reserved-slugs"));
    for slug in RESERVED_SLUGS {
        assert!(!description.contains(&format!("`{slug}`")), "{slug}");
    }
    let shape =
        jsonschema::validator_for(&json!({"type": "string", "pattern": SLUG_PATTERN})).unwrap();
    for slug in &listed {
        assert!(shape.is_valid(&json!(slug)), "{slug}");
        assert!(Slug::parse(slug).is_err(), "{slug}");
    }
    assert!(Slug::parse("status").is_ok());

    // Domains: the pattern keeps out what the domain refuses by shape, and lets in what it
    // accepts, in any case and with a trailing dot.
    let items = &write["domains"]["items"];
    assert_eq!(items["pattern"], HOSTNAME_PATTERN);
    let pattern =
        jsonschema::validator_for(&json!({"type": "string", "pattern": HOSTNAME_PATTERN})).unwrap();
    let accepted = [
        "status.example.com",
        "Status.Example.COM.",
        "a.b",
        "xn--bcher-kva.example",
        "a-b.c-d.example",
        "1.example",
        "a.b.c.d.e.f.g",
        &format!("{}.example", "a".repeat(63)),
    ];
    for name in accepted {
        assert!(pattern.is_valid(&json!(name)), "pattern refuses {name}");
        assert!(Hostname::parse(name).is_ok(), "domain refuses {name}");
    }
    let refused_by_shape = [
        "",
        "example",
        "-a.example",
        "a-.example",
        "a..example",
        ".example.com",
        "a_b.example.com",
        "*.example.com",
        "bücher.example",
        "a.example.com..",
        "exa mple.com",
        "https://a.example",
        "a.example/path",
        "a.example:443",
        &format!("{}.example", "a".repeat(64)),
    ];
    for name in refused_by_shape {
        assert!(!pattern.is_valid(&json!(name)), "pattern accepts {name:?}");
        assert!(Hostname::parse(name).is_err(), "domain accepts {name:?}");
    }
    // What the pattern lets through and the domain still refuses, stated in the description.
    for name in ["1.2.3.4", "foo.localhost", "a.b.123"] {
        assert!(pattern.is_valid(&json!(name)), "{name}");
        assert!(Hostname::parse(name).is_err(), "{name}");
    }
    let description = items["description"].as_str().unwrap();
    assert!(description.contains("all digits") && description.contains("localhost"));
}

/// The published limits of status page writes are the domain's, where its validation flips.
#[test]
fn status_page_limits_match_domain_constants() {
    use meshuptime_domain::ids::MonitorId;
    use meshuptime_domain::status::{
        Component, DEFAULT_UPTIME_DAYS, MAX_COMPONENT_NAME_CHARS, MAX_COMPONENTS,
        MAX_DESCRIPTION_CHARS, MAX_DOMAINS, MAX_HOME_URL_CHARS, MAX_HOSTNAME_LEN,
        MAX_SECTION_NAME_CHARS, MAX_SECTIONS, MAX_SLUG_LEN, MAX_TITLE_CHARS, MAX_UPTIME_DAYS,
        MIN_SLUG_LEN, SLUG_PATTERN, Section, StatusPageInput,
    };

    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    let n = |v: &Value| usize::try_from(v.as_u64().unwrap()).unwrap();
    let write = &schemas["StatusPageWrite"]["properties"];
    let section = &schemas["StatusPageSectionWrite"]["properties"];
    let component = &schemas["StatusPageComponentWrite"]["properties"];
    let base = || StatusPageInput {
        slug: "status".into(),
        title: "Acme".into(),
        description: String::new(),
        home_url: None,
        public: true,
        uptime_days: DEFAULT_UPTIME_DAYS,
        domains: vec![],
        sections: vec![Section {
            name: "s".into(),
            components: vec![Component {
                monitor_id: MonitorId::from_uuid(Uuid::from_u128(1)),
                name: "c".into(),
            }],
        }],
    };
    let valid = |f: &dyn Fn(&mut StatusPageInput)| {
        let mut i = base();
        f(&mut i);
        i.into_spec().is_ok()
    };
    let components = |count: usize| -> Vec<Section> {
        (0..count)
            .collect::<Vec<_>>()
            .chunks(10)
            .map(|chunk| Section {
                name: "s".into(),
                components: chunk
                    .iter()
                    .map(|&c| Component {
                        monitor_id: MonitorId::from_uuid(Uuid::from_u128(c as u128 + 1)),
                        name: "c".into(),
                    })
                    .collect(),
            })
            .collect()
    };

    // Slug.
    assert_eq!(write["slug"]["pattern"], SLUG_PATTERN);
    let (lo, hi) = (
        n(&write["slug"]["minLength"]),
        n(&write["slug"]["maxLength"]),
    );
    assert_eq!((lo, hi), (MIN_SLUG_LEN, MAX_SLUG_LEN));
    assert!(valid(&|i| i.slug = "a".repeat(lo)) && !valid(&|i| i.slug = "a".repeat(lo - 1)));
    assert!(valid(&|i| i.slug = "a".repeat(hi)) && !valid(&|i| i.slug = "a".repeat(hi + 1)));
    // Text fields, in characters.
    for (field, max, set) in [
        (
            "title",
            MAX_TITLE_CHARS,
            (|i: &mut StatusPageInput, v: String| i.title = v) as fn(&mut StatusPageInput, String),
        ),
        ("description", MAX_DESCRIPTION_CHARS, |i, v| {
            i.description = v
        }),
    ] {
        assert_eq!(n(&write[field]["maxLength"]), max, "{field}");
        assert!(valid(&|i| set(i, "é".repeat(max))), "{field}");
        assert!(!valid(&|i| set(i, "é".repeat(max + 1))), "{field}");
    }
    assert_eq!(n(&write["title"]["minLength"]), 1);
    assert!(!valid(&|i| i.title = String::new()));
    let url_max = n(&write["home_url"]["maxLength"]);
    assert_eq!(url_max, MAX_HOME_URL_CHARS);
    let url = |len: usize| format!("https://acme.example/{}", "a".repeat(len - 21));
    assert!(valid(&|i| i.home_url = Some(url(url_max))));
    assert!(!valid(&|i| i.home_url = Some(url(url_max + 1))));
    // Uptime days.
    assert_eq!(
        n(&write["uptime_days"]["maximum"]),
        usize::from(MAX_UPTIME_DAYS)
    );
    assert_eq!(n(&write["uptime_days"]["minimum"]), 0);
    assert_eq!(
        n(&write["uptime_days"]["default"]),
        usize::from(DEFAULT_UPTIME_DAYS)
    );
    assert!(valid(&|i| i.uptime_days = MAX_UPTIME_DAYS));
    assert!(!valid(&|i| i.uptime_days = MAX_UPTIME_DAYS + 1));
    // Domains.
    let domains = &write["domains"];
    assert_eq!(n(&domains["maxItems"]), MAX_DOMAINS);
    assert_eq!(n(&domains["items"]["maxLength"]), MAX_HOSTNAME_LEN);
    let hosts = |k: usize| {
        (0..k)
            .map(|d| format!("s{d}.acme.example"))
            .collect::<Vec<_>>()
    };
    assert!(valid(&|i| i.domains = hosts(MAX_DOMAINS)));
    assert!(!valid(&|i| i.domains = hosts(MAX_DOMAINS + 1)));
    let host = |len: usize| {
        let mut labels = Vec::new();
        let mut left = len;
        while left > 0 {
            let take = left.min(63);
            labels.push("a".repeat(take));
            left = left.saturating_sub(take + 1);
        }
        let mut name = labels.join(".");
        name.truncate(len - 2);
        format!("{name}.x")
    };
    assert_eq!(host(MAX_HOSTNAME_LEN).len(), MAX_HOSTNAME_LEN);
    assert!(valid(&|i| i.domains = vec![host(MAX_HOSTNAME_LEN)]));
    assert!(!valid(&|i| i.domains = vec![host(MAX_HOSTNAME_LEN + 1)]));
    // Sections and components.
    assert_eq!(n(&write["sections"]["maxItems"]), MAX_SECTIONS);
    assert_eq!(n(&write["sections"]["minItems"]), 1);
    assert!(!valid(&|i| i.sections.clear()));
    assert!(valid(&|i| i.sections = components(MAX_SECTIONS)
        .chunks(1)
        .map(|c| Section {
            name: "s".into(),
            components: c[0].components[..1].to_vec()
        })
        .collect()));
    assert_eq!(n(&section["name"]["maxLength"]), MAX_SECTION_NAME_CHARS);
    assert!(valid(
        &|i| i.sections[0].name = "é".repeat(MAX_SECTION_NAME_CHARS)
    ));
    assert!(!valid(
        &|i| i.sections[0].name = "é".repeat(MAX_SECTION_NAME_CHARS + 1)
    ));
    assert_eq!(n(&section["components"]["maxItems"]), MAX_COMPONENTS);
    assert_eq!(n(&section["components"]["minItems"]), 1);
    assert!(valid(&|i| i.sections = components(MAX_COMPONENTS)));
    assert!(!valid(&|i| i.sections = components(MAX_COMPONENTS + 1)));
    assert_eq!(n(&component["name"]["maxLength"]), MAX_COMPONENT_NAME_CHARS);
    assert!(valid(
        &|i| i.sections[0].components[0].name = "é".repeat(MAX_COMPONENT_NAME_CHARS)
    ));
    assert!(!valid(
        &|i| i.sections[0].components[0].name = "é".repeat(MAX_COMPONENT_NAME_CHARS + 1)
    ));
    // The listing's `q`.
    let q = doc["paths"]["/api/v1/status-pages"]["get"]["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "q")
        .unwrap();
    assert_eq!(
        n(&q["schema"]["maxLength"]),
        meshuptime_api::dto::status_pages::MAX_QUERY_CHARS
    );
}

/// The published limits of incident and channel writes are the domain's.
#[test]
fn incident_and_channel_limits_match_domain_constants() {
    use meshuptime_domain::incident::{MAX_MESSAGE_CHARS, MAX_MONITORS, MAX_TITLE_CHARS};
    use meshuptime_domain::notify::{MAX_NAME_CHARS, MAX_RECIPIENTS, MAX_URL_CHARS};

    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    let n = |v: &Value| v.as_u64().unwrap() as usize;
    for schema in ["IncidentOpen", "MaintenanceWrite"] {
        let props = &schemas[schema]["properties"];
        assert_eq!(n(&props["title"]["maxLength"]), MAX_TITLE_CHARS, "{schema}");
        assert_eq!(n(&props["monitors"]["maxItems"]), MAX_MONITORS, "{schema}");
        assert_eq!(n(&props["monitors"]["minItems"]), 1, "{schema}");
    }
    for schema in ["IncidentOpen", "MaintenanceWrite", "IncidentNote"] {
        let message = &schemas[schema]["properties"]["message"];
        assert_eq!(n(&message["maxLength"]), MAX_MESSAGE_CHARS, "{schema}");
    }
    assert_eq!(
        n(&schemas["IncidentUpdateWrite"]["properties"]["message"]["maxLength"]),
        MAX_MESSAGE_CHARS
    );
    assert_eq!(
        n(&schemas["ChannelWrite"]["properties"]["name"]["maxLength"]),
        MAX_NAME_CHARS
    );
    let webhook = schemas["ChannelTargetDto"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["properties"]["type"]["enum"][0] == "webhook")
        .unwrap();
    assert_eq!(n(&webhook["properties"]["url"]["maxLength"]), MAX_URL_CHARS);
    let email = schemas["ChannelTargetDto"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["properties"]["type"]["enum"][0] == "email")
        .unwrap();
    assert_eq!(n(&email["properties"]["to"]["maxItems"]), MAX_RECIPIENTS);
}

#[test]
fn every_schema_reference_resolves() {
    fn walk(v: &Value, doc: &Value, dangling: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                if let Some(Value::String(r)) = map.get("$ref") {
                    let pointer = r.trim_start_matches('#');
                    if doc.pointer(pointer).is_none() {
                        dangling.push(r.clone());
                    }
                }
                map.values().for_each(|v| walk(v, doc, dangling));
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, doc, dangling)),
            _ => {}
        }
    }
    let doc = doc();
    let mut dangling = Vec::new();
    walk(&doc, &doc, &mut dangling);
    dangling.sort();
    dangling.dedup();
    assert!(dangling.is_empty(), "unresolved references: {dangling:?}");
}

/// Generated clients key operations by id (openapi-typescript's `operations`): two operations
/// with one id collide, and one of them is typed as the other.
#[test]
fn every_operation_id_is_unique() {
    let doc = doc();
    let mut seen: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            let Some(id) = op.get("operationId").and_then(Value::as_str) else {
                continue;
            };
            seen.entry(id.to_string())
                .or_default()
                .push(format!("{} {path}", method.to_uppercase()));
        }
    }
    let operations: usize = seen.values().map(Vec::len).sum();
    assert!(operations > 50, "every operation has an id: {operations}");
    let duplicated: Vec<_> = seen.iter().filter(|(_, ops)| ops.len() > 1).collect();
    assert!(
        duplicated.is_empty(),
        "duplicate operationIds: {duplicated:?}"
    );
}
