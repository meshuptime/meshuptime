#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Application services over the in-memory store, with a fixed clock and sequential ids.

use meshuptime_application::{
    AppError, Clock, IdGenerator, MeshViewProvider, MonitorFilter, MonitorService, NodeService,
    RequestContext, keyed_monitor_id, op_id, spawn_compaction,
};
use meshuptime_domain::ids::{MonitorId, NodeId, PrincipalId, RevisionId};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::{MeshView, PeerView};
use meshuptime_domain::monitor::{
    CheckSpec, CompactionPolicy, HttpCheck, HttpMethod, MonitorRevision, MonitorSpec, MonitorType,
    RevisionBody, RevisionKind, spec_hash,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::contract::{node_id, registration, spec};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{MonitorRevisionRepository, NodeRepository, StorageError};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const T0: i64 = 1_700_000_000_000;
const DAY_MS: i64 = 86_400_000;

struct FixedClock(AtomicI64);

impl FixedClock {
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }
    fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Default)]
struct SeqIds(AtomicU64);

impl SeqIds {
    fn next(&self) -> u128 {
        u128::from(self.0.fetch_add(1, Ordering::SeqCst)) + 0x1000
    }
}

impl IdGenerator for SeqIds {
    fn revision_id(&self) -> RevisionId {
        RevisionId::from_uuid(Uuid::from_u128(self.next()))
    }
    fn monitor_id(&self) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(self.next()))
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<FixedClock>,
    svc: Arc<MonitorService>,
}

fn fixture() -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock(AtomicI64::new(T0)));
    let svc = Arc::new(MonitorService::new(
        store.clone(),
        store.clone(),
        clock.clone(),
        Arc::new(SeqIds::default()),
    ));
    Fixture { store, clock, svc }
}

fn ctx(method: &'static str, route: &'static str, key: Option<&str>) -> RequestContext {
    RequestContext {
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
        node_id: node_id(900),
        idempotency_key: key.map(str::to_string),
        method,
        route,
    }
}

fn post(key: Option<&str>) -> RequestContext {
    ctx("POST", "/api/v1/monitors", key)
}

fn put(key: Option<&str>) -> RequestContext {
    ctx("PUT", "/api/v1/monitors/{id}", key)
}

fn del(key: Option<&str>) -> RequestContext {
    ctx("DELETE", "/api/v1/monitors/{id}", key)
}

fn http_spec(name: &str) -> MonitorSpec {
    MonitorSpec {
        check: CheckSpec::Http(HttpCheck {
            url: "https://example.com/health".into(),
            method: HttpMethod::Get,
            expected_status: vec![],
            headers: BTreeMap::new(),
            expect_headers: Default::default(),
            body_contains: None,
            follow_redirects: true,
        }),
        ..spec(name)
    }
}

fn mid(v: &meshuptime_application::MonitorView) -> MonitorId {
    v.identity.monitor_id
}

#[tokio::test]
async fn create_returns_201_semantics_and_head() {
    let f = fixture();
    let (view, created) = f.svc.create(post(None), spec("api")).await.unwrap();
    assert!(created);
    assert_eq!(view.head.monitor_id, mid(&view));
    assert_eq!(
        (view.head.kind, view.head.parent),
        (RevisionKind::Create, None)
    );
    assert_eq!(view.head.spec(), Some(&spec("api")));
    assert_eq!(view.head.clock, RevisionClock(T0));
    assert_eq!(view.head.author.node_id, node_id(900));
    assert_eq!(view.head.op_id, None);
    assert_eq!(view.identity.created_at, TimestampMs(T0));
    assert!(view.conflicts.is_empty() && !view.read_only);
    assert_eq!(f.svc.get(mid(&view)).await.unwrap(), view);
}

#[tokio::test]
async fn invalid_spec_is_a_validation_error() {
    let f = fixture();
    let mut bad = spec("x");
    bad.interval_secs = 1;
    assert!(
        matches!(f.svc.create(post(None), bad).await, Err(AppError::Validation(v)) if v.0.iter().any(|v| v.path == "interval_secs"))
    );
}

#[tokio::test]
async fn keyed_create_replay_returns_same_monitor_and_revision() {
    let f = fixture();
    let (first, created) = f.svc.create(post(Some("k1")), spec("api")).await.unwrap();
    let (again, created_again) = f.svc.create(post(Some("k1")), spec("api")).await.unwrap();
    assert!(created && !created_again);
    assert_eq!(mid(&first), keyed_monitor_id(&post(Some("k1"))).unwrap());
    assert_eq!(first.head.revision_id, again.head.revision_id);
    assert_eq!(first.head.op_id, op_id(&post(Some("k1"))));
    assert_eq!(f.store.count_revisions().await.unwrap(), 1);
}

#[test]
fn keyed_ids_depend_on_principal_method_route_and_key() {
    let base = post(Some("k"));
    let id = keyed_monitor_id(&base).unwrap();
    assert_eq!(
        keyed_monitor_id(&post(Some("k"))),
        Some(id),
        "deterministic"
    );
    assert_eq!(keyed_monitor_id(&post(None)), None);
    let mut other = post(Some("k"));
    other.principal = PrincipalId::new("someone-else").unwrap();
    assert_ne!(keyed_monitor_id(&other), Some(id));
    assert_ne!(keyed_monitor_id(&post(Some("k2"))), Some(id));
    // Length prefixes keep field boundaries: ("ab","c") and ("a","bc") differ.
    let mut a = post(Some("c"));
    a.principal = PrincipalId::new("ab").unwrap();
    let mut b = post(Some("bc"));
    b.principal = PrincipalId::new("a").unwrap();
    assert_ne!(op_id(&a), op_id(&b));
    assert_eq!(id.as_uuid().get_version_num(), 5);
}

#[tokio::test]
async fn keyed_create_with_different_body_is_key_reused() {
    let f = fixture();
    f.svc.create(post(Some("k1")), spec("api")).await.unwrap();
    let reused = f.svc.create(post(Some("k1")), spec("something else")).await;
    assert!(
        matches!(reused, Err(AppError::IdempotencyKeyReused)),
        "{reused:?}"
    );
}

#[tokio::test]
async fn concurrent_same_key_creates_produce_one_revision() {
    let f = fixture();
    let (a, b) = tokio::join!(
        f.svc.create(post(Some("same")), spec("api")),
        f.svc.create(post(Some("same")), spec("api"))
    );
    let ((va, ca), (vb, cb)) = (a.unwrap(), b.unwrap());
    assert!(ca ^ cb, "exactly one call creates");
    assert_eq!(va.head.revision_id, vb.head.revision_id);
    assert_eq!(f.store.count_revisions().await.unwrap(), 1);
}

#[tokio::test]
async fn update_appends_a_child_revision() {
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("v1")).await.unwrap();
    f.clock.advance(10);
    let v2 = f
        .svc
        .update(put(None), mid(&v1), spec("v2"), Some(v1.head.revision_id))
        .await
        .unwrap();
    assert_eq!(v2.head.parent, Some(v1.head.revision_id));
    assert_eq!(v2.head.kind, RevisionKind::Update);
    assert_eq!(v2.head.spec(), Some(&spec("v2")));
    assert!(v2.head.clock > v1.head.clock);
    // A clock that went backwards still yields a child clock above the parent.
    f.clock.set(T0 - 60_000);
    let v3 = f
        .svc
        .update(put(None), mid(&v1), spec("v3"), None)
        .await
        .unwrap();
    assert_eq!(v3.head.clock, RevisionClock(v2.head.clock.0 + 1));
}

#[tokio::test]
async fn update_noop_same_spec_creates_no_revision() {
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("same")).await.unwrap();
    let v2 = f
        .svc
        .update(put(None), mid(&v1), spec("same"), None)
        .await
        .unwrap();
    assert_eq!(v2.head.revision_id, v1.head.revision_id);
    assert_eq!(f.store.count_revisions().await.unwrap(), 1);
}

#[tokio::test]
async fn if_match_mismatch_is_precondition_failed() {
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("v1")).await.unwrap();
    let stale = RevisionId::from_uuid(Uuid::from_u128(1));
    let result = f
        .svc
        .update(put(None), mid(&v1), spec("v2"), Some(stale))
        .await;
    assert!(
        matches!(result, Err(AppError::PreconditionFailed { current }) if current == v1.head.revision_id),
        "{result:?}"
    );
    let result = f.svc.delete(del(None), mid(&v1), Some(stale)).await;
    assert!(
        matches!(result, Err(AppError::PreconditionFailed { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn concurrent_updates_same_node_serialize_if_match() {
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("v1")).await.unwrap();
    let h = Some(v1.head.revision_id);
    let (a, b) = tokio::join!(
        f.svc.update(put(None), mid(&v1), spec("from a"), h),
        f.svc.update(put(None), mid(&v1), spec("from b"), h)
    );
    let outcomes = [a.is_ok(), b.is_ok()];
    assert_eq!(
        outcomes.iter().filter(|ok| **ok).count(),
        1,
        "{a:?} / {b:?}"
    );
    let failed = if a.is_err() { a } else { b };
    assert!(matches!(failed, Err(AppError::PreconditionFailed { .. })));
    assert_eq!(f.store.count_revisions().await.unwrap(), 2);
}

#[tokio::test]
async fn keyed_update_replay_is_detected() {
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("v1")).await.unwrap();
    let h = Some(v1.head.revision_id);
    let first = f
        .svc
        .update(put(Some("u1")), mid(&v1), spec("v2"), h)
        .await
        .unwrap();
    // The retry carries the now-stale If-Match; the key identifies it as a replay.
    let replay = f
        .svc
        .update(put(Some("u1")), mid(&v1), spec("v2"), h)
        .await
        .unwrap();
    assert_eq!(replay.head.revision_id, first.head.revision_id);
    assert_eq!(f.store.count_revisions().await.unwrap(), 2);
    let (other, _) = f.svc.create(post(None), spec("other")).await.unwrap();
    let reused = f
        .svc
        .update(put(Some("u1")), mid(&other), spec("v2"), None)
        .await;
    assert!(
        matches!(reused, Err(AppError::IdempotencyKeyReused)),
        "same key, another monitor: {reused:?}"
    );
}

#[tokio::test]
async fn delete_then_get_is_deleted() {
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("v1")).await.unwrap();
    f.svc
        .delete(del(None), mid(&v1), Some(v1.head.revision_id))
        .await
        .unwrap();
    let got = f.svc.get(mid(&v1)).await;
    let Err(AppError::Deleted { revision }) = got else {
        panic!("{got:?}")
    };
    let tomb = f.store.get(revision).await.unwrap().unwrap().unwrap();
    assert_eq!(
        (tomb.kind, tomb.parent),
        (RevisionKind::Delete, Some(v1.head.revision_id))
    );
    // Deleting again is idempotent; updating a deleted monitor is refused.
    f.svc.delete(del(None), mid(&v1), None).await.unwrap();
    assert_eq!(f.store.count_revisions().await.unwrap(), 2);
    assert!(matches!(
        f.svc.update(put(None), mid(&v1), spec("x"), None).await,
        Err(AppError::Deleted { .. })
    ));
    assert!(matches!(
        f.svc.get(MonitorId::from_uuid(Uuid::from_u128(7))).await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn unsupported_head_is_read_only_and_update_is_unsupported() {
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("v1")).await.unwrap();
    let future = MonitorRevision {
        revision_id: RevisionId::from_uuid(Uuid::from_u128(0xF00)),
        parent: Some(v1.head.revision_id),
        clock: RevisionClock(v1.head.clock.0 + 1),
        kind: RevisionKind::Update,
        body: RevisionBody::Unsupported {
            spec_version: 9,
            spec_hash: spec_hash("{\"v\":9}"),
        },
        ..v1.head.clone()
    };
    f.store.append(&future).await.unwrap();
    let view = f.svc.get(mid(&v1)).await.unwrap();
    assert!(view.read_only);
    assert_eq!(view.head.revision_id, future.revision_id);
    let update = f.svc.update(put(None), mid(&v1), spec("v2"), None).await;
    assert!(
        matches!(update, Err(AppError::Unsupported { spec_version: 9 })),
        "{update:?}"
    );
    assert!(matches!(
        f.svc.delete(del(None), mid(&v1), None).await,
        Err(AppError::Unsupported { .. })
    ));
}

#[tokio::test]
async fn list_pages_and_filters() {
    let f = fixture();
    let mut enabled_ids = BTreeSet::new();
    for i in 0..120 {
        let mut s = if i % 3 == 0 {
            http_spec(&format!("m{i}"))
        } else {
            spec(&format!("m{i}"))
        };
        s.enabled = i % 2 == 0;
        let (v, _) = f.svc.create(post(None), s).await.unwrap();
        if i % 2 == 0 {
            enabled_ids.insert(mid(&v));
        }
    }
    let (deleted, _) = f.svc.create(post(None), spec("deleted")).await.unwrap();
    f.svc.delete(del(None), mid(&deleted), None).await.unwrap();

    let only_enabled = MonitorFilter {
        monitor_type: None,
        enabled: Some(true),
    };
    let (mut seen, mut after, mut pages) = (Vec::new(), None, 0);
    loop {
        let (page, next) = f.svc.list(after, 25, only_enabled).await.unwrap();
        assert!(page.len() <= 25);
        assert!(
            page.iter()
                .all(|v| v.head.spec().is_some_and(|s| s.enabled))
        );
        seen.extend(page.iter().map(mid));
        pages += 1;
        match next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    assert_eq!(seen.len(), 60, "no gaps, no duplicates");
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "ascending");
    assert_eq!(seen.into_iter().collect::<BTreeSet<_>>(), enabled_ids);
    assert!(pages >= 3);

    let (all, next) = f
        .svc
        .list(None, 200, MonitorFilter::default())
        .await
        .unwrap();
    assert_eq!(
        (all.len(), next),
        (120, None),
        "deleted monitors are not listed"
    );
    let (exact, next) = f
        .svc
        .list(None, 120, MonitorFilter::default())
        .await
        .unwrap();
    assert_eq!(
        (exact.len(), next),
        (120, None),
        "an exactly full last page has no cursor"
    );
    let (first, next) = f
        .svc
        .list(None, 119, MonitorFilter::default())
        .await
        .unwrap();
    let (rest, end) = f
        .svc
        .list(next, 119, MonitorFilter::default())
        .await
        .unwrap();
    assert_eq!((first.len(), rest.len(), end), (119, 1, None));
    let http_only = MonitorFilter {
        monitor_type: Some(MonitorType::Http),
        enabled: None,
    };
    let (http, _) = f.svc.list(None, 200, http_only).await.unwrap();
    assert_eq!(http.len(), 40);
}

#[tokio::test]
async fn history_pages_newest_first() {
    let f = fixture();
    let (v, _) = f.svc.create(post(None), spec("v0")).await.unwrap();
    for i in 1..5 {
        f.clock.advance(1);
        f.svc
            .update(put(None), mid(&v), spec(&format!("v{i}")), None)
            .await
            .unwrap();
    }
    let (p1, next) = f.svc.history(mid(&v), None, 3).await.unwrap();
    assert_eq!(p1.len(), 3);
    assert!(p1.windows(2).all(|w| w[0].clock > w[1].clock));
    let (p2, end) = f.svc.history(mid(&v), next, 3).await.unwrap();
    assert_eq!((p2.len(), end), (2, None));
    assert_eq!(p2.last().unwrap().kind, RevisionKind::Create);
    assert!(matches!(
        f.svc
            .history(MonitorId::from_uuid(Uuid::from_u128(5)), None, 3)
            .await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn storage_unavailable_propagates() {
    let f = fixture();
    let (v, _) = f.svc.create(post(None), spec("v")).await.unwrap();
    f.store
        .set_failure(Some(StorageError::Unavailable("injected".into())));
    assert!(matches!(
        f.svc.get(mid(&v)).await,
        Err(AppError::StorageUnavailable)
    ));
    assert!(matches!(
        f.svc.create(post(Some("k")), spec("w")).await,
        Err(AppError::StorageUnavailable)
    ));
    assert!(matches!(
        f.svc.list(None, 10, MonitorFilter::default()).await,
        Err(AppError::StorageUnavailable)
    ));
}

#[tokio::test]
async fn ambiguous_write_reports_resource_id() {
    let f = fixture();
    let (v, _) = f.svc.create(post(None), spec("v")).await.unwrap();
    f.store
        .set_write_failure(Some(StorageError::AmbiguousWrite("timed out".into())));
    let keyed = f.svc.create(post(Some("k")), spec("w")).await;
    let expected = keyed_monitor_id(&post(Some("k"))).unwrap();
    assert!(
        matches!(&keyed, Err(AppError::WriteOutcomeUnknown { resource_id }) if *resource_id == expected.to_string()),
        "{keyed:?}"
    );
    let update = f.svc.update(put(None), mid(&v), spec("v2"), None).await;
    assert!(
        matches!(&update, Err(AppError::WriteOutcomeUnknown { resource_id }) if *resource_id == mid(&v).to_string()),
        "{update:?}"
    );
    f.store
        .set_write_failure(Some(StorageError::Unavailable("refused".into())));
    assert!(matches!(
        f.svc.update(put(None), mid(&v), spec("v2"), None).await,
        Err(AppError::StorageUnavailable)
    ));
}

/// A monitor with `n` revisions created `age_days` before `now`.
async fn chain(f: &Fixture, name: &str, n: usize, created: i64) -> MonitorId {
    f.clock.set(created);
    let (v, _) = f
        .svc
        .create(post(None), spec(&format!("{name}-0")))
        .await
        .unwrap();
    for i in 1..n {
        f.clock.advance(1_000);
        f.svc
            .update(put(None), mid(&v), spec(&format!("{name}-{i}")), None)
            .await
            .unwrap();
    }
    mid(&v)
}

async fn revisions_of(f: &Fixture, m: MonitorId) -> usize {
    f.store.revisions_for(&[m]).await.unwrap().len()
}

#[tokio::test]
async fn compact_once_deletes_old_chain_only() {
    let f = fixture();
    let old = chain(&f, "old", 30, T0).await;
    let now = T0 + 40 * DAY_MS;
    let recent = chain(&f, "recent", 30, now - DAY_MS).await;
    f.clock.set(now);
    let heads = (
        f.svc.get(old).await.unwrap().head,
        f.svc.get(recent).await.unwrap().head,
    );
    let policy = CompactionPolicy::default();
    assert_eq!(
        f.svc.compact_once(&policy, 2).await.unwrap(),
        2,
        "budget respected"
    );
    assert_eq!(revisions_of(&f, old).await, 28);
    assert_eq!(f.svc.compact_once(&policy, 1000).await.unwrap(), 3);
    assert_eq!(f.svc.compact_once(&policy, 1000).await.unwrap(), 0);
    assert_eq!(
        (revisions_of(&f, old).await, revisions_of(&f, recent).await),
        (25, 30)
    );
    assert_eq!(
        (
            f.svc.get(old).await.unwrap().head,
            f.svc.get(recent).await.unwrap().head
        ),
        heads
    );
}

#[tokio::test(start_paused = true)]
async fn compaction_task_runs_and_stops_on_cancel() {
    let f = fixture();
    let m = chain(&f, "old", 30, T0).await;
    f.clock.set(T0 + 40 * DAY_MS);
    let cancel = CancellationToken::new();
    let task = spawn_compaction(
        f.svc.clone(),
        CompactionPolicy::default(),
        Duration::from_secs(60),
        cancel.clone(),
    );
    tokio::time::sleep(Duration::from_secs(70)).await;
    assert_eq!(revisions_of(&f, m).await, 25, "first run");
    // Three more old revisions; the next run trims them again.
    f.clock.set(T0 + 100_000);
    for i in 0..3 {
        f.svc
            .update(put(None), m, spec(&format!("more-{i}")), None)
            .await
            .unwrap();
    }
    f.clock.set(T0 + 40 * DAY_MS);
    assert_eq!(revisions_of(&f, m).await, 28);
    tokio::time::sleep(Duration::from_secs(65)).await;
    assert_eq!(revisions_of(&f, m).await, 25, "second run");
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("stops promptly")
        .unwrap();
}

struct FakeMesh(MeshView);

impl MeshViewProvider for FakeMesh {
    fn mesh_view(&self) -> MeshView {
        self.0.clone()
    }
}

#[tokio::test]
async fn node_service_joins_registration_with_peer_view() {
    let store = Arc::new(MemoryStore::new());
    store
        .upsert_registration(&registration(1, "node-a"))
        .await
        .unwrap();
    store
        .upsert_registration(&registration(2, "node-b"))
        .await
        .unwrap();
    let peer = PeerView {
        node_id: node_id(1),
        name: "node-a".into(),
        region: "eu-west".into(),
        liveness: Liveness::Alive,
        since_change_ms: Some(1_200),
        skew_estimate_ms: Some(-3),
        ready: Some(true),
        app_version: "0.1.0".into(),
        schema_version: 1,
    };
    let mesh = MeshView {
        local_node: node_id(1),
        local_isolated: false,
        peers: vec![peer.clone()],
        transport: None,
    };
    let svc = NodeService::new(store.clone(), Arc::new(FakeMesh(mesh)));
    let nodes = svc.list().await.unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].registration, registration(1, "node-a"));
    assert_eq!(nodes[0].peer, Some(peer));
    assert_eq!(nodes[1].peer, None);
    assert_eq!(
        svc.get(node_id(2)).await.unwrap().registration.name,
        "node-b"
    );
    assert!(matches!(
        svc.get(NodeId::from_uuid(Uuid::from_u128(77))).await,
        Err(AppError::NotFound)
    ));
    store.set_failure(Some(StorageError::Unavailable("x".into())));
    assert!(matches!(
        svc.list().await,
        Err(AppError::StorageUnavailable)
    ));
}

#[tokio::test]
async fn unreadable_head_is_served_and_replaceable() {
    // A revision this build's rules reject still wins head selection (so every build agrees);
    // the monitor is shown as unusable here, and a client can replace it.
    let f = fixture();
    let (v1, _) = f.svc.create(post(None), spec("v1")).await.unwrap();
    let broken = MonitorRevision {
        revision_id: RevisionId::from_uuid(Uuid::from_u128(0xBAD)),
        parent: Some(v1.head.revision_id),
        clock: RevisionClock(v1.head.clock.0 + 1),
        kind: RevisionKind::Update,
        body: RevisionBody::Unreadable {
            spec_version: 1,
            spec_hash: spec_hash("{\"x\":1}"),
            reason: "interval_secs: too small".into(),
        },
        ..v1.head.clone()
    };
    f.store.append(&broken).await.unwrap();
    let view = f.svc.get(mid(&v1)).await.unwrap();
    assert_eq!(view.head.revision_id, broken.revision_id);
    assert!(!view.read_only);
    let enabled_only = MonitorFilter {
        monitor_type: None,
        enabled: Some(true),
    };
    assert!(
        f.svc
            .list(None, 10, enabled_only)
            .await
            .unwrap()
            .0
            .is_empty()
    );
    assert_eq!(
        f.svc
            .list(None, 10, MonitorFilter::default())
            .await
            .unwrap()
            .0
            .len(),
        1
    );
    let fixed = f
        .svc
        .update(put(None), mid(&v1), spec("fixed"), Some(broken.revision_id))
        .await
        .unwrap();
    assert_eq!(fixed.head.parent, Some(broken.revision_id));
    assert_eq!(fixed.head.spec(), Some(&spec("fixed")));
}

#[tokio::test]
async fn invalid_rows_do_not_end_listings_or_history() {
    // Rows that fail validation (forged, corrupt, or from a build with another format) are
    // skipped, but paging continues past them instead of treating a short page as the end.
    let f = fixture();
    let mut ids = Vec::new();
    for i in 0..5 {
        ids.push(mid(&f
            .svc
            .create(post(None), spec(&format!("m{i}")))
            .await
            .unwrap()
            .0));
    }
    ids.sort();
    for k in [0, 1, 2] {
        f.store.inject_invalid_identity(&format!("{}~", ids[k]));
    }
    let (mut seen, mut after) = (Vec::new(), None);
    loop {
        let (page, next) = f
            .svc
            .list(after, 2, MonitorFilter::default())
            .await
            .unwrap();
        seen.extend(page.iter().map(mid));
        match next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    assert_eq!(seen, ids, "every valid monitor is listed, in order");

    let m = ids[0];
    for i in 1..4 {
        f.clock.advance(10);
        f.svc
            .update(put(None), m, spec(&format!("v{i}")), None)
            .await
            .unwrap();
    }
    let newest = f.svc.get(m).await.unwrap().head.clock.0;
    // A run of invalid revisions in the middle of the history, more than a page long.
    for (n, clock) in [(1, newest - 5), (2, newest - 6), (3, newest - 7)] {
        f.store
            .inject_invalid_revision(m, clock, &format!("forged-{n}"));
    }
    let (mut history, mut before) = (Vec::new(), None);
    loop {
        let (page, next) = f.svc.history(m, before, 2).await.unwrap();
        history.extend(page);
        match next {
            Some(n) => before = Some(n),
            None => break,
        }
    }
    assert_eq!(history.len(), 4, "every valid revision is reached");
    assert!(history.windows(2).all(|w| w[0].clock > w[1].clock));
}
