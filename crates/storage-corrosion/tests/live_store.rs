#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `CorrosionStore` against the real pinned Corrosion binary.

use corrosion_client::{ClientConfig, CorrosionClient, Idempotency, SqlValue, Statement};
use meshuptime_domain::ids::{ActorId, OperationId, PrincipalId};
use meshuptime_domain::monitor::{
    Author, CheckSpec, HttpCheck, HttpMethod, MonitorRevision, MonitorSpec, MonitorType,
    MonitoringPolicy, RevisionBody, RevisionKind, SPEC_JSON_MAX_BYTES, canonical_json, spec_hash,
    validate_spec,
};
use meshuptime_domain::node::{
    GeoPoint, NODE_LABELS_JSON_MAX_BYTES, NODE_LABELS_MAX, NodeRole, validate_registration,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_observability::names::REPLICATED_ROWS_INVALID_TOTAL;
use meshuptime_storage::contract::{
    self, identity, monitor_id, op, registration, revision, revision_id, spec_body,
};
use meshuptime_storage::{
    InsertOutcome, MonitorRepository, MonitorRevisionRepository, NodeRepository, StorageError,
    StorageHealth,
};
use meshuptime_storage_corrosion::map::revision_params;
use meshuptime_storage_corrosion::schema::FILES;
use meshuptime_storage_corrosion::{CorrosionStore, sql};
use meshuptime_testkit::{CorrosionBinary, CorrosionNode, NodeOptions};
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Corrosion v1.0.0 splits a version into broadcast chunks of this many estimated bytes
/// (`corro-types/src/change.rs`, `MAX_CHANGES_BYTE_SIZE`).
const CHUNK_BYTES: usize = 8 * 1024;
/// Our budget: every write must stay a single chunk with this much to spare (#628).
const HEADROOM: usize = 1024;

fn client_for(node: &CorrosionNode, timeout: Duration) -> CorrosionClient {
    let mut cfg = ClientConfig::new(node.api_url());
    cfg.bearer_token = Some(node.token().to_string().into());
    cfg.query_timeout = timeout;
    cfg.write_timeout = timeout;
    CorrosionClient::new(cfg).unwrap()
}

fn store(node: &CorrosionNode) -> CorrosionStore {
    CorrosionStore::new(client_for(node, Duration::from_secs(10)))
}

async fn node() -> CorrosionNode {
    CorrosionNode::start(&CorrosionBinary::locate().unwrap(), NodeOptions::default())
        .await
        .unwrap()
}

fn statement(sql: &'static str, params: Vec<SqlValue>) -> Statement {
    params
        .into_iter()
        .fold(Statement::new(sql), Statement::bind)
}

#[tokio::test]
async fn contract_suite_passes_on_corrosion() {
    let bin = CorrosionBinary::locate().unwrap();
    // One fresh node per check; the previous check's node is stopped before the next starts.
    let slot: Arc<tokio::sync::Mutex<Option<CorrosionNode>>> = Arc::default();
    contract::run_all(|| {
        let (bin, slot) = (bin.clone(), slot.clone());
        async move {
            let mut current = slot.lock().await;
            *current = None;
            let node = CorrosionNode::start(&bin, NodeOptions::default())
                .await
                .unwrap();
            let s = store(&node);
            *current = Some(node);
            s
        }
    })
    .await;
}

/// The schema files with `monitor_revisions.op_id` (and its index) removed.
fn schema_without_op_id() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mu-schema-no-op-id-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in FILES {
        let mut text = text.to_string();
        if *name == "0001_monitors.sql" {
            for line in [
                "    op_id TEXT NOT NULL DEFAULT '',\n",
                "CREATE INDEX monitor_revisions_by_op ON monitor_revisions (op_id);\n",
            ] {
                assert!(text.contains(line), "fixture out of date: {line:?}");
                text = text.replace(line, "");
            }
        }
        std::fs::write(dir.join(name), text).unwrap();
    }
    dir
}

#[tokio::test]
async fn schema_status_detects_missing_column() {
    let dir = schema_without_op_id();
    let node = CorrosionNode::start(
        &CorrosionBinary::locate().unwrap(),
        NodeOptions {
            schema_dirs: vec![dir.clone()],
            ..NodeOptions::default()
        },
    )
    .await
    .unwrap();
    let status = store(&node).schema_status().await.unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert!(!status.compatible);
    assert_eq!(status.missing, vec!["monitor_revisions.op_id".to_string()]);
}

#[tokio::test]
async fn invalid_rows_are_quarantined() {
    let node = node().await;
    let s = store(&node);
    let m = monitor_id(1);
    let good = revision(m, revision_id(1), None, 1_000, spec_body("good"), None);
    s.create(&identity(m), &good).await.unwrap();
    // A replicated row whose stored spec_hash does not match its spec (forged or corrupt).
    let forged = revision(
        m,
        revision_id(2),
        Some(revision_id(1)),
        2_000,
        spec_body("forged"),
        None,
    );
    let mut params = revision_params(&forged).unwrap();
    params[7] = SqlValue::Text("f".repeat(64));
    client_for(&node, Duration::from_secs(10))
        .transaction(
            &[statement(sql::INSERT_REVISION, params)],
            Idempotency::Idempotent,
        )
        .await
        .unwrap();

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let loaded = {
        let _local = metrics::set_default_local_recorder(&recorder);
        s.revisions_for(&[m]).await.unwrap()
    };
    assert_eq!(loaded.len(), 2);
    assert!(loaded.contains(&Ok(good)));
    let bad = loaded
        .iter()
        .find_map(|r| r.as_ref().err())
        .expect("the forged row is returned as invalid");
    assert_eq!(
        (bad.table, bad.key.as_str()),
        ("monitor_revisions", revision_id(2).to_string().as_str())
    );
    assert!(bad.reason.contains("spec_hash"), "{bad:?}");
    let counted: u64 = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(k, ..)| {
            k.key().name() == REPLICATED_ROWS_INVALID_TOTAL
                && k.key()
                    .labels()
                    .any(|l| l.key() == "table" && l.value() == "monitor_revisions")
        })
        .map(|(.., v)| if let DebugValue::Counter(n) = v { n } else { 0 })
        .sum();
    assert_eq!(counted, 1);
}

#[tokio::test]
async fn sql_metacharacters_round_trip() {
    let node = node().await;
    let s = store(&node);
    let nasty = "x'); DROP TABLE monitors; -- \"q\" /* \\ % _ ` ? :n @p $1 😀";
    let m = monitor_id(7);
    let mut rev = revision(
        m,
        revision_id(70),
        None,
        1_000,
        spec_body(nasty),
        Some(op('d')),
    );
    // Principals are visible ASCII only; keep every SQL metacharacter that allows.
    rev.author.principal =
        PrincipalId::new("x');DROP_TABLE_monitors;--\"q\"/*\\%_`?:n@p$1").unwrap();
    assert_eq!(
        s.create(&identity(m), &rev).await.unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(s.get(rev.revision_id).await.unwrap(), Some(Ok(rev.clone())));
    let mut reg = registration(3, nasty);
    reg.labels.insert(nasty.into(), nasty.into());
    s.upsert_registration(&reg).await.unwrap();
    assert_eq!(s.registration(reg.node_id).await.unwrap(), Some(Ok(reg)));
    assert_eq!(
        s.count_monitors().await.unwrap(),
        1,
        "nothing was interpreted as SQL"
    );
}

/// Running cost, tables seen and (table, pk) pairs seen, for one version.
type VersionTally = (usize, BTreeSet<String>, BTreeSet<(String, String)>);

/// Corrosion's own estimate of each version's broadcast size: per change, the column name,
/// the value (1 + 8 for numbers, 1 + 4 + length for text and blobs, 1 + 1 for NULL) and 24
/// bytes of counters; plus every table name and every primary key once
/// (`estimated_column_byte_size` and `ChangesetPerTable::insert` at v1.0.0).
async fn version_costs(raw: &CorrosionClient) -> BTreeMap<i64, usize> {
    let q = Statement::new(
        "SELECT db_version, \"table\" AS tbl, hex(pk) AS pk_hex, length(pk) AS pk_len, cid, typeof(val) AS vtype, length(CAST(val AS BLOB)) AS vlen FROM crsql_changes",
    );
    let mut per_version: BTreeMap<i64, VersionTally> = BTreeMap::new();
    for row in raw.query(&q).await.unwrap().rows {
        let (db_version, tbl): (i64, String) =
            (row.get("db_version").unwrap(), row.get("tbl").unwrap());
        let (pk_hex, pk_len): (String, i64) =
            (row.get("pk_hex").unwrap(), row.get("pk_len").unwrap());
        let cid: String = row.get("cid").unwrap();
        let vtype: String = row.get("vtype").unwrap();
        let vlen: Option<i64> = row.get("vlen").unwrap();
        let val = 1 + match vtype.as_str() {
            "null" => 1,
            "integer" | "real" => 8,
            _ => 4 + usize::try_from(vlen.unwrap_or(0)).unwrap(),
        };
        let entry = per_version.entry(db_version).or_default();
        entry.0 += cid.len() + val + 24;
        if entry.1.insert(tbl.clone()) {
            entry.0 += tbl.len();
        }
        if entry.2.insert((tbl, pk_hex)) {
            entry.0 += usize::try_from(pk_len).unwrap();
        }
    }
    per_version
        .into_iter()
        .map(|(v, (cost, ..))| (v, cost))
        .collect()
}

/// The cost of the one version a write created.
async fn cost_of_write<F: Future<Output = ()>>(raw: &CorrosionClient, write: F) -> usize {
    let before = version_costs(raw).await;
    write.await;
    let after = version_costs(raw).await;
    let new: Vec<usize> = after
        .iter()
        .filter(|(v, _)| !before.contains_key(v))
        .map(|(_, c)| *c)
        .collect();
    assert_eq!(new.len(), 1, "one write, one version: {after:?}");
    new[0]
}

/// The largest monitor spec validation accepts: a 200-character name of 4-byte characters,
/// padded to exactly `SPEC_JSON_MAX_BYTES`.
fn largest_spec() -> MonitorSpec {
    let mut spec = MonitorSpec {
        name: "😀".repeat(200),
        check: CheckSpec::Http(HttpCheck {
            url: "https://example.com/".into(),
            method: HttpMethod::Get,
            expected_status: (200..220).collect(),
            headers: BTreeMap::from([("x-pad".to_string(), "b".to_string())]),
            expect_headers: Default::default(),
            body_contains: Some("c".into()),
            follow_redirects: true,
        }),
        interval_secs: 86_400,
        timeout_ms: 60_000,
        enabled: true,
        policy: MonitoringPolicy::AllEligible,
        health: Default::default(),
    };
    let mut missing = SPEC_JSON_MAX_BYTES - canonical_json(&spec).len();
    if let CheckSpec::Http(h) = &mut spec.check {
        let body = missing.min(1023);
        h.body_contains
            .as_mut()
            .unwrap()
            .push_str(&"c".repeat(body));
        missing -= body;
        let header = missing.min(1023);
        h.headers
            .get_mut("x-pad")
            .unwrap()
            .push_str(&"b".repeat(header));
        missing -= header;
        h.url.push_str(&"a".repeat(missing));
    }
    assert_eq!(canonical_json(&spec).len(), SPEC_JSON_MAX_BYTES);
    validate_spec(&spec).unwrap();
    spec
}

#[tokio::test]
async fn largest_valid_write_fits_one_chunk() {
    let node = node().await;
    let s = store(&node);
    let raw = client_for(&node, Duration::from_secs(10));
    let big_principal = PrincipalId::new(&"~".repeat(PrincipalId::MAX_LEN)).unwrap();
    let spec = largest_spec();
    let hash = spec_hash(&canonical_json(&spec));
    let m = monitor_id(9);
    let create = MonitorRevision {
        revision_id: revision_id(90),
        monitor_id: m,
        parent: None,
        clock: RevisionClock(4_102_444_800_000),
        kind: RevisionKind::Create,
        body: RevisionBody::Spec {
            spec: Box::new(spec.clone()),
            spec_hash: hash.clone(),
        },
        author: Author {
            node_id: contract::node_id(900),
            principal: big_principal.clone(),
        },
        op_id: Some(op('a')),
        created_at: TimestampMs(4_102_444_800_000),
    };
    let mut ident = identity(m);
    ident.created_op = Some(OperationId::parse(&"b".repeat(64)).unwrap());
    let create_cost = cost_of_write(&raw, async {
        s.create(&ident, &create).await.map(|_| ()).unwrap()
    })
    .await;
    let update = MonitorRevision {
        revision_id: revision_id(91),
        parent: Some(revision_id(90)),
        kind: RevisionKind::Update,
        ..create.clone()
    };
    let update_cost =
        cost_of_write(&raw, async { s.append(&update).await.map(|_| ()).unwrap() }).await;

    // The largest registration validation accepts: every text field at its limit, then as
    // many full-size labels as fit; the label bytes still unused are added to the measured
    // cost (each byte of labels_json costs exactly one byte).
    let wide = "😀".repeat(64);
    let mut reg = registration(1, &wide);
    (reg.region, reg.deployment_id, reg.app_version) = (wide.clone(), wide.clone(), wide.clone());
    reg.corrosion_actor_id = Some(ActorId::parse(&"e".repeat(32)).unwrap());
    reg.roles = vec![NodeRole::Api, NodeRole::Worker];
    reg.capabilities = MonitorType::ALL.to_vec();
    reg.geo = Some(GeoPoint {
        lat: -89.123_456_789,
        lon: 179.987_654_321,
    });
    for i in 0..NODE_LABELS_MAX {
        let key = format!("{i:02}{}", "😀".repeat(62));
        reg.labels.insert(key.clone(), wide.clone());
        if validate_registration(&reg).is_err() {
            reg.labels.remove(&key);
            break;
        }
    }
    validate_registration(&reg).unwrap();
    let unused = NODE_LABELS_JSON_MAX_BYTES - serde_json::to_string(&reg.labels).unwrap().len();
    let reg_cost = cost_of_write(&raw, async {
        s.upsert_registration(&reg).await.map(|_| ()).unwrap()
    })
    .await
        + unused;

    println!(
        "chunk estimate: create {create_cost} B, update {update_cost} B, registration {reg_cost} B (limit {CHUNK_BYTES} B)"
    );
    for (what, cost) in [
        ("create", create_cost),
        ("update", update_cost),
        ("registration", reg_cost),
    ] {
        assert!(
            cost + HEADROOM <= CHUNK_BYTES,
            "{what}: {cost} bytes leaves less than {HEADROOM} bytes of headroom"
        );
    }
}

#[tokio::test]
async fn replication_signals_on_single_node() {
    let node = node().await;
    let signals = store(&node)
        .replication()
        .await
        .unwrap()
        .expect("corrosion reports signals");
    assert_eq!(
        signals.p99_lag_secs, None,
        "no remote changes on a single node"
    );
}

#[tokio::test]
async fn stopped_corrosion_maps_to_unavailable() {
    let mut node = node().await;
    let s = CorrosionStore::new(client_for(&node, Duration::from_millis(1500)));
    s.ping().await.unwrap();
    node.stop().await.unwrap();
    assert!(
        matches!(s.ping().await, Err(StorageError::Unavailable(_))),
        "read"
    );
    let rev = revision(
        monitor_id(1),
        revision_id(1),
        None,
        1_000,
        spec_body("x"),
        None,
    );
    let write = s.create(&identity(monitor_id(1)), &rev).await;
    assert!(
        matches!(write, Err(StorageError::Unavailable(_))),
        "a refused connection never sent the write: {write:?}"
    );
}

#[tokio::test]
async fn invalid_rows_do_not_end_pagination() {
    // Rows that fail validation come back as `Err` in their key position, so paging steps over
    // them: a garbage key, and an id spelled in uppercase (not canonical).
    let node = node().await;
    let s = store(&node);
    let raw = client_for(&node, Duration::from_secs(10));
    let ids: Vec<_> = [0xA1u128, 0xB2, 0xC3, 0xD4]
        .into_iter()
        .map(monitor_id)
        .collect();
    for (i, m) in ids.iter().enumerate() {
        let rev = revision(
            *m,
            revision_id(0x100 + i as u128),
            None,
            1_000,
            spec_body("x"),
            None,
        );
        s.create(&identity(*m), &rev).await.unwrap();
    }
    for bad in [format!("{}~", ids[0]), ids[2].to_string().to_uppercase()] {
        raw.transaction(
            &[statement(
                sql::INSERT_MONITOR,
                vec![bad.into(), 0.into(), "".into(), "".into()],
            )],
            Idempotency::Idempotent,
        )
        .await
        .unwrap();
    }
    let (mut valid, mut invalid, mut after) = (Vec::new(), 0, None);
    loop {
        let page = s.list_identities(after.clone(), 2).await.unwrap();
        for row in &page.rows {
            match row {
                Ok(identity) => valid.push(identity.monitor_id),
                Err(_) => invalid += 1,
            }
        }
        if page.rows.len() < 2 {
            break;
        }
        after = page.last_key;
    }
    assert_eq!(
        (valid, invalid),
        (ids.clone(), 2),
        "every row reached, invalid ones flagged"
    );

    // History: a forged revision (hash does not match) between valid ones, pages of one row.
    let m = ids[0];
    for (n, clock) in [(1u128, 2_000), (2, 3_000)] {
        let parent = if n == 1 {
            revision_id(0x100)
        } else {
            revision_id(0x200 + n - 1)
        };
        s.append(&revision(
            m,
            revision_id(0x200 + n),
            Some(parent),
            clock,
            spec_body(&n.to_string()),
            None,
        ))
        .await
        .unwrap();
    }
    let forged = revision(
        m,
        revision_id(0x2FF),
        Some(revision_id(0x201)),
        2_500,
        spec_body("forged"),
        None,
    );
    let mut params = revision_params(&forged).unwrap();
    params[7] = SqlValue::Text("f".repeat(64));
    raw.transaction(
        &[statement(sql::INSERT_REVISION, params)],
        Idempotency::Idempotent,
    )
    .await
    .unwrap();
    let (mut seen, mut before) = (Vec::new(), None);
    loop {
        let page = s.history(m, before.clone(), 1).await.unwrap();
        seen.extend(
            page.rows
                .iter()
                .map(|r| r.as_ref().map(|r| r.revision_id).map_err(|e| e.key.clone())),
        );
        if page.rows.is_empty() {
            break;
        }
        before = page.last_key;
    }
    assert_eq!(
        seen,
        vec![
            Ok(revision_id(0x202)),
            Err(revision_id(0x2FF).to_string()),
            Ok(revision_id(0x201)),
            Ok(revision_id(0x100)),
        ],
        "newest first, the forged row flagged in place"
    );
}

// ---------------------------------------------------------------------------------------
// Auth store (users, events, credentials, passkeys, audit).
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn auth_contract_over_real_corrosion() {
    let bin = CorrosionBinary::locate().unwrap();
    let slot: Arc<tokio::sync::Mutex<Option<CorrosionNode>>> = Arc::default();
    contract::run_auth_all(|| {
        let (bin, slot) = (bin.clone(), slot.clone());
        async move {
            let mut current = slot.lock().await;
            *current = None;
            let node = CorrosionNode::start(&bin, NodeOptions::default())
                .await
                .unwrap();
            let s = store(&node);
            *current = Some(node);
            s
        }
    })
    .await;
}

#[tokio::test]
async fn mesh_registry_contract_over_real_corrosion() {
    let bin = CorrosionBinary::locate().unwrap();
    let slot: Arc<tokio::sync::Mutex<Option<CorrosionNode>>> = Arc::default();
    contract::run_mesh_all(|| {
        let (bin, slot) = (bin.clone(), slot.clone());
        async move {
            let mut current = slot.lock().await;
            *current = None;
            let node = CorrosionNode::start(&bin, NodeOptions::default())
                .await
                .unwrap();
            let s = store(&node);
            *current = Some(node);
            s
        }
    })
    .await;
}

#[tokio::test]
async fn monitoring_state_contract_over_real_corrosion() {
    let bin = CorrosionBinary::locate().unwrap();
    let slot: Arc<tokio::sync::Mutex<Option<CorrosionNode>>> = Arc::default();
    contract::run_monitoring_all(|| {
        let (bin, slot) = (bin.clone(), slot.clone());
        async move {
            let mut current = slot.lock().await;
            *current = None;
            let node = CorrosionNode::start(&bin, NodeOptions::default())
                .await
                .unwrap();
            let s = store(&node);
            *current = Some(node);
            s
        }
    })
    .await;
}

async fn raw_probe_rows(raw: &CorrosionClient, state_id: &str) -> Vec<(String, i64)> {
    let q = Statement::new("SELECT verdict, window_start_ms FROM probe_states WHERE state_id = ?")
        .bind(state_id.to_string());
    raw.query(&q)
        .await
        .unwrap()
        .rows
        .iter()
        .map(|r| (r.get("verdict").unwrap(), r.get("window_start_ms").unwrap()))
        .collect()
}

/// A withdrawn row stays in the table (never delete a key: Corrosion #596) and a later put
/// updates it in place.
#[tokio::test]
async fn withdraw_keeps_the_raw_row_and_a_put_revives_it() {
    use meshuptime_storage::{MonitoringState, MonitoringWrite};
    let node = node().await;
    let s = store(&node);
    let raw = client_for(&node, Duration::from_secs(10));
    let (m, n) = (monitor_id(1), contract::node_id(1));
    let key = format!("{m}:{n}");
    let row = meshuptime_domain::monitor::ProbeState {
        monitor_id: m,
        node_id: n,
        region: "eu".into(),
        revision_id: revision_id(100),
        verdict: meshuptime_domain::monitor::ProbeVerdict::Up,
        observed_at_ms: 1_800_000_000_000,
        consecutive: 1,
        latency_ms: None,
        message: String::new(),
        fingerprint: "0123456789abcdef".into(),
        window_start_ms: 0,
        failures: 0,
        successes: 0,
        errors: 0,
        target: None,
    };
    s.apply_monitoring(&[MonitoringWrite::PutProbeState(row.clone())])
        .await
        .unwrap();
    s.apply_monitoring(&[MonitoringWrite::WithdrawProbeState {
        monitor_id: m,
        node_id: n,
        at_ms: 1_800_000_001_000,
    }])
    .await
    .unwrap();
    assert!(s.probe_states(m).await.unwrap().is_empty());
    assert_eq!(
        raw_probe_rows(&raw, &key).await,
        vec![("withdrawn".to_string(), 0)],
        "the row is still there"
    );
    let mut again = row;
    again.window_start_ms = 1_800_000_060_000;
    again.observed_at_ms = 1_800_000_061_000;
    s.apply_monitoring(&[MonitoringWrite::PutProbeState(again.clone())])
        .await
        .unwrap();
    assert_eq!(s.probe_states(m).await.unwrap(), vec![Ok(again)]);
    assert_eq!(raw_probe_rows(&raw, &key).await.len(), 1);
}

/// A row written before schema 6 (no streak columns) takes the defaults and keeps its verdict.
#[tokio::test]
async fn row_without_streak_columns_loads() {
    use meshuptime_storage::MonitoringState;
    let node = node().await;
    let s = store(&node);
    let (m, n) = (monitor_id(1), contract::node_id(1));
    let raw = client_for(&node, Duration::from_secs(10));
    let stmt = Statement::new(
        "INSERT INTO probe_states (state_id, monitor_id, node_id, region, revision_id, verdict, \
         observed_at_ms, consecutive, message, fingerprint) VALUES (?, ?, ?, 'eu', ?, 'down', \
         1800000000000, 4, '', '0123456789abcdef')",
    )
    .bind(format!("{m}:{n}"))
    .bind(m.to_string())
    .bind(n.to_string())
    .bind(revision_id(100).to_string());
    raw.transaction(&[stmt], Idempotency::Idempotent)
        .await
        .unwrap();
    let rows = s.probe_states(m).await.unwrap();
    let row = rows[0].as_ref().unwrap();
    assert_eq!(row.verdict, meshuptime_domain::monitor::ProbeVerdict::Down);
    assert_eq!(
        (
            row.window_start_ms,
            row.failures,
            row.successes,
            row.errors,
            row.target
        ),
        (0, 0, 0, 0, None)
    );
}

fn auth_principal() -> PrincipalId {
    PrincipalId::new(&"~".repeat(PrincipalId::MAX_LEN)).unwrap()
}

fn max_audit(id: u128, at: i64) -> meshuptime_domain::auth::AuditEvent {
    let mut details = serde_json::Map::new();
    // Fill details to exactly the limit.
    details.insert("k".into(), serde_json::Value::from(""));
    let overhead = serde_json::to_string(&details).unwrap().len();
    details.insert(
        "k".into(),
        serde_json::Value::from(
            "x".repeat(meshuptime_domain::auth::MAX_AUDIT_DETAILS_BYTES - overhead),
        ),
    );
    let mut e = contract::audit_event(id, at)
        .with_details(details)
        .with_request_id(Some("r".repeat(128)));
    e.actor = auth_principal();
    e.target_id = "t".repeat(64);
    assert!(meshuptime_domain::auth::validate_audit(&e).is_ok());
    e
}

#[tokio::test]
async fn largest_auth_batches_fit_one_chunk() {
    use meshuptime_domain::auth::{
        CredentialKind, MAX_CREDENTIAL_ID_B64_CHARS, MAX_PASSKEY_JSON_BYTES, Profile, Role,
        UserChange, UserStatus, Username,
    };
    use meshuptime_storage::{AuthWrite, UserRepository};
    let node = node().await;
    let s = store(&node);
    let raw = client_for(&node, Duration::from_secs(10));

    // User creation: identity, three events, an enrollment credential and two audits.
    let mut ident = contract::user_identity(1, "aaa");
    ident.username = Some(Username::parse(&"u".repeat(64)).unwrap());
    ident.created_by = auth_principal();
    ident.created_op = Some(OperationId::parse(&"c".repeat(64)).unwrap());
    let big_profile = Profile {
        display_name: Some("😀".repeat(128)),
        email: Some(format!("{}@example.com", "e".repeat(242))),
    };
    let mut events = vec![
        contract::user_event(11, 1, 4_102_444_800_000, UserChange::Role(Role::Editor)),
        contract::user_event(
            12,
            1,
            4_102_444_800_000,
            UserChange::Status(UserStatus::Active),
        ),
        contract::user_event(13, 1, 4_102_444_800_000, UserChange::Profile(big_profile)),
    ];
    for e in &mut events {
        e.author.principal = auth_principal();
    }
    // A setup enrollment: it names the bootstrap credential its completion revokes.
    s.apply(
        &[AuthWrite::InsertCredential(contract::bootstrap_credential(
            70,
        ))],
    )
    .await
    .unwrap();
    let mut enrollment =
        contract::credential(20, 1, CredentialKind::Enrollment, Some(4_102_444_900_000));
    enrollment.created_by = auth_principal();
    enrollment.retires = Some(contract::credential_id(70));
    let mut create = vec![AuthWrite::InsertUser(ident)];
    create.extend(events.into_iter().map(AuthWrite::InsertUserEvent));
    create.push(AuthWrite::InsertCredential(enrollment));
    create.push(AuthWrite::InsertAudit(max_audit(30, 4_102_444_800_000)));
    create.push(AuthWrite::InsertAudit(max_audit(31, 4_102_444_800_000)));
    let create_cost =
        cost_of_write(&raw, async { s.apply(&create).await.map(|_| ()).unwrap() }).await;

    // Enrollment finish: the largest passkey, the consumed enrollment, a session, the retired
    // bootstrap credential, two audits.
    let mut pk = contract::passkey(40, 1, &"P".repeat(MAX_CREDENTIAL_ID_B64_CHARS));
    pk.name = "😀".repeat(64);
    pk.passkey_json = format!("{{\"k\":\"{}\"}}", "x".repeat(MAX_PASSKEY_JSON_BYTES - 8));
    assert_eq!(pk.passkey_json.len(), MAX_PASSKEY_JSON_BYTES);
    let mut session = contract::credential(50, 1, CredentialKind::Session, Some(4_102_444_900_000));
    session.created_by = auth_principal();
    let finish = vec![
        AuthWrite::InsertPasskey(pk),
        AuthWrite::DeleteCredential(contract::credential_id(20)),
        AuthWrite::InsertCredential(session),
        AuthWrite::RevokeCredential {
            id: contract::credential_id(70),
            at: TimestampMs(4_102_444_800_001),
        },
        AuthWrite::InsertAudit(max_audit(60, 4_102_444_800_001)),
        AuthWrite::InsertAudit(max_audit(61, 4_102_444_800_001)),
    ];
    let finish_cost =
        cost_of_write(&raw, async { s.apply(&finish).await.map(|_| ()).unwrap() }).await;

    println!(
        "chunk estimate: user create {create_cost} B, enrollment finish {finish_cost} B (limit {CHUNK_BYTES} B)"
    );
    for (what, cost) in [
        ("user create", create_cost),
        ("enrollment finish", finish_cost),
    ] {
        assert!(
            cost + HEADROOM <= CHUNK_BYTES,
            "{what}: {cost} bytes leaves less than {HEADROOM} bytes of headroom"
        );
    }
}

#[tokio::test]
async fn invalid_auth_rows_are_quarantined() {
    use meshuptime_domain::auth::CredentialKind;
    use meshuptime_storage::UserRepository;
    use meshuptime_storage_corrosion::map::credential_params;
    let node = node().await;
    let s = store(&node);
    let good = contract::credential(1, 1, CredentialKind::ApiToken, None);
    let mut params = credential_params(&good);
    params[0] = SqlValue::Text(contract::credential_id(2).to_string());
    params[2] = SqlValue::Text("bogus".into());
    client_for(&node, Duration::from_secs(10))
        .transaction(
            &[statement(sql::INSERT_CREDENTIAL, params)],
            Idempotency::Idempotent,
        )
        .await
        .unwrap();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let loaded = {
        let _local = metrics::set_default_local_recorder(&recorder);
        s.get_credential(contract::credential_id(2)).await.unwrap()
    };
    let bad = loaded
        .expect("row exists")
        .expect_err("bogus kind is invalid");
    assert_eq!(bad.table, "credentials");
    assert_eq!(bad.key, contract::credential_id(2).to_string());
    let counted: u64 = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(k, ..)| {
            k.key().name() == REPLICATED_ROWS_INVALID_TOTAL
                && k.key()
                    .labels()
                    .any(|l| l.key() == "table" && l.value() == "credentials")
        })
        .map(|(.., v)| if let DebugValue::Counter(n) = v { n } else { 0 })
        .sum();
    assert_eq!(counted, 1);
}

#[tokio::test]
async fn alerting_contract_over_real_corrosion() {
    let bin = CorrosionBinary::locate().unwrap();
    let slot: Arc<tokio::sync::Mutex<Option<CorrosionNode>>> = Arc::default();
    contract::run_alerting_all(|| {
        let (bin, slot) = (bin.clone(), slot.clone());
        async move {
            let mut current = slot.lock().await;
            *current = None;
            let node = CorrosionNode::start(&bin, NodeOptions::default())
                .await
                .unwrap();
            let s = store(&node);
            *current = Some(node);
            s
        }
    })
    .await;
}

/// A principal of the longest length validation accepts.
fn wide_principal() -> PrincipalId {
    PrincipalId::new(&"~".repeat(PrincipalId::MAX_LEN)).unwrap()
}

/// The largest incident change its parser accepts: 20 monitors, an impact, and a message of
/// four-byte characters grown until the value reaches the byte budget.
fn largest_incident_change() -> meshuptime_domain::incident::IncidentChange {
    use meshuptime_domain::incident::{
        Impact, IncidentChange, MAX_MESSAGE_CHARS, MAX_VALUE_BYTES, Progress, Update,
    };
    let build = |message: String| {
        IncidentChange::Update(Update {
            status: Progress::Identified,
            message,
            impact: Some(Impact::Critical),
            monitors: Some((0..20).map(monitor_id).collect()),
        })
    };
    let fits = |c: &IncidentChange| IncidentChange::parse(c.kind(), &c.value()).is_ok();
    let mut message = String::new();
    for piece in ["😀", "a"] {
        loop {
            let next = format!("{message}{piece}");
            if next.chars().count() > MAX_MESSAGE_CHARS || !fits(&build(next.clone())) {
                break;
            }
            message = next;
        }
    }
    let change = build(message);
    assert!(fits(&change));
    assert!(change.value().len() <= MAX_VALUE_BYTES);
    assert!(
        change.value().len() >= MAX_VALUE_BYTES - 8,
        "{}",
        change.value().len()
    );
    change
}

fn largest_payload(at: i64) -> meshuptime_domain::notify::Payload {
    use meshuptime_domain::notify::{MAX_PAYLOAD_TEXT_CHARS, NotifyOn, Payload};
    let mut payload = Payload {
        title: "😀".repeat(200),
        text: String::new(),
        status: NotifyOn::Maintenance,
        incident_id: Some(contract::incident_id(1)),
        occurred_at: TimestampMs(at),
    };
    while payload.text.chars().count() < MAX_PAYLOAD_TEXT_CHARS {
        payload.text.push('a');
        if payload.text.chars().count() == 1 {
            continue;
        }
        if payload.canonical_json().is_err() {
            payload.text.pop();
            break;
        }
    }
    payload.canonical_json().unwrap();
    payload
}

/// The largest announcement notification: a title and body of four-byte characters, both
/// ends of the window, and the widest ids. Its payload is as large as a payload gets.
fn largest_announcement_notification(at: i64) -> meshuptime_domain::notify::Notification {
    use meshuptime_domain::notify::{MAX_PAYLOAD_BYTES, render_announcement};
    use meshuptime_domain::status::{
        AnnouncementSpec, MAX_ANNOUNCEMENT_BODY_CHARS, MAX_ANNOUNCEMENT_TITLE_CHARS, PageSelector,
        Severity,
    };
    let mut n = contract::announcement_notification(51, 2, 1, at);
    let spec = AnnouncementSpec {
        title: "😀".repeat(MAX_ANNOUNCEMENT_TITLE_CHARS),
        body: "😀".repeat(MAX_ANNOUNCEMENT_BODY_CHARS),
        severity: Severity::Critical,
        pages: PageSelector::All,
        published: true,
        starts_at_ms: Some(at),
        ends_at_ms: Some(at + 1),
        notify: true,
    };
    n.payload = render_announcement(&spec, TimestampMs(at));
    let len = n.payload.canonical_json().unwrap().len();
    assert!(len > MAX_PAYLOAD_BYTES - 8, "{len}");
    n
}

#[tokio::test]
async fn largest_alerting_writes_fit_one_chunk() {
    use meshuptime_domain::config_doc::{DocChange, DocType, MAX_DOC_BYTES};
    use meshuptime_domain::notify::{Attempt, MAX_DETAIL_CHARS, NodeNotifiers};
    use meshuptime_storage::{AlertingState, AlertingWrite, pack_alerting};
    let node = node().await;
    let s = store(&node);
    let raw = client_for(&node, Duration::from_secs(10));
    let at = 4_102_444_800_000;
    let long_op = OperationId::parse(&"b".repeat(64)).unwrap();

    let mut incident = contract::incident_identity(1, Some(1));
    incident.created_by = wide_principal();
    incident.created_op = Some(long_op.clone());
    incident.opened_at = TimestampMs(at);
    let mut incident_event = contract::incident_event(11, 1, at, largest_incident_change());
    incident_event.author.principal = wide_principal();
    let mut doc = contract::doc_identity(1, DocType::StatusPage);
    doc.created_by = wide_principal();
    doc.created_op = Some(long_op);
    let mut doc_event = contract::doc_event(21, 1, at, DocChange::Set("x".repeat(MAX_DOC_BYTES)));
    doc_event.author.principal = wide_principal();
    let mut outbox = contract::notification(31, 1, at);
    outbox.monitor_ids = (0..20).map(monitor_id).collect();
    outbox.payload = largest_payload(at);
    let announcement = largest_announcement_notification(at);
    let attempt = Attempt {
        detail: "😀".repeat(MAX_DETAIL_CHARS),
        ..contract::attempt(
            41,
            &outbox.notification_id,
            at,
            meshuptime_domain::notify::Outcome::Retry,
        )
    };
    let refs: Vec<String> = (0..64)
        .map(|i| format!("{i:02}{}", "a".repeat(62)))
        .collect();
    let notifiers = NodeNotifiers {
        node_id: contract::node_id(1),
        refs,
        email: true,
        updated_at: TimestampMs(at),
    };

    let singles: Vec<(&str, Vec<AlertingWrite>)> = vec![
        (
            "incident + event",
            vec![
                AlertingWrite::InsertIncident(incident),
                AlertingWrite::InsertIncidentEvent(incident_event),
            ],
        ),
        (
            "doc + event",
            vec![
                AlertingWrite::InsertDoc(doc),
                AlertingWrite::InsertDocEvent(doc_event),
            ],
        ),
        (
            "outbox row",
            vec![AlertingWrite::InsertNotification(outbox)],
        ),
        (
            "announcement outbox row",
            vec![AlertingWrite::InsertNotification(announcement)],
        ),
        ("attempt", vec![AlertingWrite::InsertAttempt(attempt)]),
        (
            "node notifiers",
            vec![AlertingWrite::PutNodeNotifiers(notifiers)],
        ),
    ];
    let mut report = Vec::new();
    for (what, writes) in &singles {
        let estimate: usize = writes.iter().map(AlertingWrite::estimated_bytes).sum();
        let cost = cost_of_write(&raw, async {
            s.apply_alerting(writes).await.map(|_| ()).unwrap()
        })
        .await;
        report.push(format!("{what}: measured {cost} B, estimated {estimate} B"));
        assert!(
            estimate >= cost,
            "{what}: the estimate {estimate} is below the measured {cost}"
        );
        assert!(
            cost + HEADROOM <= CHUNK_BYTES,
            "{what}: {cost} bytes leaves less than {HEADROOM} bytes of headroom"
        );
    }

    // Every largest write again under new ids, packed: each packed batch is one chunk.
    let again: Vec<AlertingWrite> = {
        let mut v = Vec::new();
        for (_, writes) in singles {
            v.extend(writes);
        }
        v
    };
    let renumbered = renumber(again);
    let batches = pack_alerting(renumbered).unwrap();
    assert!(batches.len() > 1);
    for batch in &batches {
        let estimate: usize = batch.iter().map(AlertingWrite::estimated_bytes).sum();
        let cost = cost_of_write(&raw, async {
            s.apply_alerting(batch).await.map(|_| ()).unwrap()
        })
        .await;
        report.push(format!(
            "packed batch of {}: measured {cost} B, estimated {estimate} B",
            batch.len()
        ));
        assert!(
            estimate >= cost,
            "packed estimate {estimate} < measured {cost}"
        );
        assert!(cost + HEADROOM <= CHUNK_BYTES, "packed batch costs {cost}");
    }
    println!(
        "chunk estimate (limit {CHUNK_BYTES} B, budget {} B):\n  {}",
        meshuptime_storage::MAX_ALERTING_BATCH_BYTES,
        report.join("\n  ")
    );
}

/// The same writes with fresh ids, so a second apply creates new rows.
fn renumber(
    writes: Vec<meshuptime_storage::AlertingWrite>,
) -> Vec<meshuptime_storage::AlertingWrite> {
    use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId, IncidentEventId, IncidentId};
    use meshuptime_storage::AlertingWrite::*;
    let new = |n: u128| uuid::Uuid::from_u128(1_000 + n);
    writes
        .into_iter()
        .map(|w| match w {
            InsertIncident(mut i) => {
                i.incident_id = IncidentId::from_uuid(new(1));
                InsertIncident(i)
            }
            InsertIncidentEvent(mut e) => {
                e.incident_id = IncidentId::from_uuid(new(1));
                e.event_id = IncidentEventId::from_uuid(new(2));
                InsertIncidentEvent(e)
            }
            InsertDoc(mut d) => {
                d.doc_id = ConfigDocId::from_uuid(new(3));
                InsertDoc(d)
            }
            InsertDocEvent(mut e) => {
                e.doc_id = ConfigDocId::from_uuid(new(3));
                e.event_id = ConfigDocEventId::from_uuid(new(4));
                InsertDocEvent(e)
            }
            InsertNotification(mut n) => {
                use meshuptime_domain::notify::NotificationSource;
                let source = match n.source {
                    // Still an announcement's: only it may be one.
                    NotificationSource::Announcement { .. } => NotificationSource::Announcement {
                        announcement_id: ConfigDocId::from_uuid(new(8)),
                        event_id: ConfigDocEventId::from_uuid(new(9)),
                    },
                    _ => NotificationSource::Test { request_id: new(5) },
                };
                n.source = source;
                n.channel_id = ConfigDocId::from_uuid(new(6));
                n.notification_id =
                    meshuptime_domain::notify::notification_id(&source, n.channel_id);
                InsertNotification(n)
            }
            InsertAttempt(mut a) => {
                a.attempt_id = meshuptime_domain::ids::AttemptId::from_uuid(new(7));
                InsertAttempt(a)
            }
            PutNodeNotifiers(mut n) => {
                n.node_id = contract::node_id(2);
                PutNodeNotifiers(n)
            }
        })
        .collect()
}

#[tokio::test]
async fn invalid_alerting_rows_are_quarantined() {
    use meshuptime_domain::config_doc::{DocChange, DocType};
    use meshuptime_domain::ids::{IncidentId, NotificationId};
    use meshuptime_domain::notify::Outcome;
    use meshuptime_storage::AlertingState;
    use meshuptime_storage_corrosion::map::{
        attempt_params, config_doc_event_params, config_doc_params, incident_event_params,
        incident_params, node_notifiers_params, notification_params,
    };
    let node = node().await;
    let s = store(&node);
    let raw = client_for(&node, Duration::from_secs(10));
    let put = |sql: &'static str, params: Vec<SqlValue>| {
        let raw = raw.clone();
        async move {
            raw.transaction(&[statement(sql, params)], Idempotency::Idempotent)
                .await
                .unwrap();
        }
    };
    let text = |s: &str| SqlValue::Text(s.to_string());

    let mut p = incident_params(&contract::incident_identity(1, Some(1)));
    p[1] = text("bogus");
    put(sql::INSERT_INCIDENT, p).await;
    let bad = s.incident(contract::incident_id(1)).await.unwrap();
    assert_eq!(bad.unwrap().unwrap_err().table, "incidents");
    let listed = s.incidents(None, 10).await.unwrap();
    assert!(listed.rows[0].is_err());
    assert_eq!(
        listed.last_key.unwrap(),
        contract::incident_id(1).to_string()
    );

    let ev = contract::incident_event(2, 1, 5, contract::opened_change("t"));
    let mut p = incident_event_params(&ev);
    p[4] = text("{\"title\":\"\"}");
    put(sql::INSERT_INCIDENT_EVENT, p).await;
    let rows = s
        .incident_events(&[IncidentId::from_uuid(uuid::Uuid::from_u128(1))])
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].clone().unwrap_err().table, "incident_events");
    let since = s.incident_events_since(None, 10).await.unwrap();
    assert_eq!(since.len(), 1);
    assert!(since[0].is_err());

    put(
        sql::INSERT_CONFIG_DOC,
        config_doc_params(&contract::doc_identity(1, DocType::StatusPage)),
    )
    .await;
    let mut p = config_doc_params(&contract::doc_identity(2, DocType::Channel));
    p[2] = text("not a number");
    put(sql::INSERT_CONFIG_DOC, p).await;
    let docs = s.config_docs(DocType::Channel).await.unwrap();
    assert_eq!(docs.len(), 1, "only rows of the asked type are listed");
    assert_eq!(docs[0].clone().unwrap_err().table, "config_docs");

    let mut p = config_doc_event_params(&contract::doc_event(3, 1, 5, DocChange::Deleted));
    p[4] = text("not-empty-object");
    put(sql::INSERT_CONFIG_DOC_EVENT, p).await;
    let rows = s.config_doc_events(&[contract::doc_id(1)]).await.unwrap();
    assert_eq!(rows[0].clone().unwrap_err().table, "config_doc_events");

    let n = contract::notification(4, 1, 100);
    let mut p = notification_params(&n).unwrap();
    p[10] = text("{\"title\": \"not canonical\"}");
    put(sql::INSERT_NOTIFICATION, p).await;
    let got = s.notification(&n.notification_id).await.unwrap().unwrap();
    assert_eq!(got.unwrap_err().table, "notification_outbox");
    // A row whose id is not the one its source derives is invalid too.
    let n2 = contract::notification(5, 1, 100);
    let mut p = notification_params(&n2).unwrap();
    p[0] = text(&"c".repeat(32));
    put(sql::INSERT_NOTIFICATION, p).await;
    let got = s
        .notification(&NotificationId::parse(&"c".repeat(32)).unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(got.is_err());
    // An announcement's row without the announcement (schema 7), or with an incident's id.
    let a = contract::announcement_notification(41, 3, 1, 100);
    let mut p = notification_params(&a).unwrap();
    assert_eq!(p.len(), 12, "every outbox column is written");
    p[11] = text("");
    put(sql::INSERT_NOTIFICATION, p).await;
    assert!(
        s.notification(&a.notification_id)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    let a2 = contract::announcement_notification(42, 3, 1, 100);
    let mut p = notification_params(&a2).unwrap();
    p[3] = text(&contract::incident_id(1).to_string());
    put(sql::INSERT_NOTIFICATION, p).await;
    assert!(
        s.notification(&a2.notification_id)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(
        s.notifications_since(None, 10)
            .await
            .unwrap()
            .iter()
            .all(Result::is_err)
    );

    let a = contract::attempt(6, &n.notification_id, 5, Outcome::Retry);
    let mut p = attempt_params(&a);
    p[4] = text("lost");
    put(sql::INSERT_NOTIFICATION_ATTEMPT, p).await;
    let rows = s
        .attempts(std::slice::from_ref(&n.notification_id))
        .await
        .unwrap();
    assert_eq!(rows[0].clone().unwrap_err().table, "notification_attempts");

    let mut p = node_notifiers_params(&contract::node_notifiers(1, &["ok"], true, 5));
    p[1] = text("[\"BAD REF\"]");
    put(sql::UPSERT_NODE_NOTIFIERS, p).await;
    let rows = s.node_notifiers().await.unwrap();
    assert_eq!(rows[0].clone().unwrap_err().table, "node_notifiers");
}
