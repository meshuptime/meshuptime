#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The incident service: manual incidents, maintenance windows and user actions over the
//! in-memory store, with a fixed clock.

use meshuptime_application::{
    AppError, Clock, IncidentFilter, IncidentProjection, IncidentService, LifecycleFilter,
    MonitorService, NewIncident, NewMaintenance, NewUpdate, RequestContext, UuidV7Ids,
};
use meshuptime_domain::ids::{IncidentEventId, IncidentId, MonitorId, PrincipalId};
use meshuptime_domain::incident::{
    Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, Lifecycle,
    MaintenancePhase, Opened, Progress, ResolvedBy, maintenance_phase,
};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::time::RevisionClock;
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::contract::{node_id, spec};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AlertingState, AlertingWrite, StorageError};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;
const DAY: i64 = 24 * 60 * MIN;

struct FixedClock(AtomicI64);
impl FixedClock {
    fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}
impl Clock for FixedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<FixedClock>,
    svc: IncidentService,
    projection: Arc<IncidentProjection>,
    monitors: Vec<MonitorId>,
}

async fn fixture() -> Fixture {
    fixture_at(T0).await
}

/// A node's fixture: its own store and clock. The monitors are created with keys, so every
/// fixture has the same two monitor ids.
async fn fixture_at(now: i64) -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock(AtomicI64::new(now)));
    let ids = Arc::new(UuidV7Ids);
    let monitor_svc = Arc::new(MonitorService::new(
        store.clone(),
        store.clone(),
        clock.clone(),
        ids.clone(),
    ));
    let mut monitors = Vec::new();
    for name in ["api", "db"] {
        let (view, _) = monitor_svc
            .create(ctx("POST", "/api/v1/monitors", Some(name)), spec(name))
            .await
            .unwrap();
        monitors.push(view.identity.monitor_id);
    }
    let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
    let svc = IncidentService::new(
        store.clone(),
        projection.clone(),
        monitor_svc,
        clock.clone(),
        ids,
    );
    Fixture {
        store,
        clock,
        svc,
        projection,
        monitors,
    }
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

fn act(key: Option<&str>) -> RequestContext {
    ctx("POST", "/api/v1/incidents/{id}/action", key)
}

fn open_req(f: &Fixture, title: &str) -> NewIncident {
    NewIncident {
        title: title.into(),
        impact: Impact::Major,
        monitors: vec![f.monitors[0]],
        message: Some("Looking into it".into()),
    }
}

fn window(f: &Fixture, starts: i64, ends: i64) -> NewMaintenance {
    NewMaintenance {
        title: "Database upgrade".into(),
        monitors: vec![f.monitors[1]],
        starts_at_ms: starts,
        ends_at_ms: ends,
        message: None,
    }
}

fn conflict(e: AppError) -> &'static str {
    match e {
        AppError::Conflict { code } => code,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn manual_incident_lifecycle() {
    let f = fixture().await;
    let opened = f
        .svc
        .open_manual(&act(None), open_req(&f, "Checkout slow"))
        .await
        .unwrap();
    assert!(opened.created);
    let id = opened.detail.identity.incident_id;
    assert_eq!(opened.detail.identity.kind, IncidentKind::Manual);
    assert_eq!(opened.detail.state.lifecycle, Lifecycle::Open);
    assert_eq!(opened.detail.state.title, "Checkout slow");

    f.clock.advance(MIN);
    let d = f
        .svc
        .post_update(
            &act(None),
            id,
            NewUpdate {
                status: Progress::Identified,
                message: "Found it".into(),
                impact: Some(Impact::Critical),
                monitors: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(d.state.progress, Some(Progress::Identified));
    assert_eq!(d.state.impact, Some(Impact::Critical));

    f.clock.advance(MIN);
    let d = f.svc.acknowledge(&act(None), id).await.unwrap();
    assert!(d.state.acknowledged.is_some());

    f.clock.advance(MIN);
    let d = f
        .svc
        .resolve(&act(None), id, Some("Fixed".into()))
        .await
        .unwrap();
    assert_eq!(d.state.lifecycle, Lifecycle::Resolved);
    assert_eq!(d.state.resolved_by, Some(ResolvedBy::User));
    // Resolving twice is a conflict, acknowledging a resolved incident too.
    assert_eq!(
        conflict(f.svc.resolve(&act(None), id, None).await.unwrap_err()),
        "incident-not-open"
    );
    assert_eq!(
        conflict(f.svc.acknowledge(&act(None), id).await.unwrap_err()),
        "incident-not-open"
    );

    f.clock.advance(MIN);
    let d = f.svc.reopen(&act(None), id, None).await.unwrap();
    assert_eq!(d.state.lifecycle, Lifecycle::Open);
    assert_eq!(
        conflict(f.svc.reopen(&act(None), id, None).await.unwrap_err()),
        "incident-not-resolved"
    );

    // Clocks strictly increase, every event after the opening.
    let clocks: Vec<i64> = f
        .svc
        .get(id)
        .unwrap()
        .events
        .iter()
        .map(|e| e.clock.0)
        .collect();
    assert!(clocks.windows(2).all(|w| w[0] < w[1]), "{clocks:?}");

    // Listing finds it; an unknown id is not found.
    let (page, next) = f
        .svc
        .list(
            IncidentFilter {
                lifecycle: LifecycleFilter::Open,
                ..Default::default()
            },
            None,
            10,
        )
        .unwrap();
    assert_eq!(page.len(), 1);
    assert!(next.is_none());
    let unknown = IncidentId::from_uuid(uuid::Uuid::from_u128(77));
    assert!(matches!(
        f.svc.resolve(&act(None), unknown, None).await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(f.svc.get(unknown), Err(AppError::NotFound)));
}

#[tokio::test]
async fn maintenance_schedule_reschedule_cancel() {
    let f = fixture().await;
    let created = f
        .svc
        .schedule_maintenance(&act(None), window(&f, T0 + DAY, T0 + DAY + 2 * 60 * MIN))
        .await
        .unwrap();
    let id = created.detail.identity.incident_id;
    assert_eq!(created.detail.identity.kind, IncidentKind::Maintenance);
    let phase =
        |f: &Fixture, now: i64| maintenance_phase(&f.svc.get(id).unwrap().state, TimestampMs(now));
    assert_eq!(phase(&f, T0), Some(MaintenancePhase::Scheduled));

    // Maintenance takes updates but not the open-incident actions.
    f.clock.advance(MIN);
    f.svc
        .post_update(
            &act(None),
            id,
            NewUpdate {
                status: Progress::Monitoring,
                message: "Heads up".into(),
                impact: None,
                monitors: None,
            },
        )
        .await
        .unwrap();
    for e in [
        f.svc.acknowledge(&act(None), id).await.unwrap_err(),
        f.svc.resolve(&act(None), id, None).await.unwrap_err(),
        f.svc.reopen(&act(None), id, None).await.unwrap_err(),
    ] {
        assert_eq!(conflict(e), "not-applicable-to-maintenance");
    }

    f.clock.advance(MIN);
    let moved = window(&f, T0 + 2 * DAY, T0 + 2 * DAY + 60 * MIN);
    let d = f.svc.reschedule(&act(None), id, moved).await.unwrap();
    assert_eq!(d.state.window.unwrap().starts_at, TimestampMs(T0 + 2 * DAY));
    assert_eq!(phase(&f, T0 + DAY + MIN), Some(MaintenancePhase::Scheduled));

    f.clock.advance(MIN);
    let d = f.svc.cancel(&act(None), id).await.unwrap();
    assert!(d.state.cancelled);
    assert_eq!(phase(&f, T0), Some(MaintenancePhase::Cancelled));
    // Nothing more can change a cancelled window.
    assert_eq!(
        conflict(f.svc.cancel(&act(None), id).await.unwrap_err()),
        "maintenance-ended"
    );
    let again = window(&f, T0 + 3 * DAY, T0 + 3 * DAY + MIN);
    assert_eq!(
        conflict(f.svc.reschedule(&act(None), id, again).await.unwrap_err()),
        "maintenance-ended"
    );

    // A completed window cannot be cancelled either; a manual incident is not maintenance.
    let past = f
        .svc
        .schedule_maintenance(&act(None), window(&f, T0, T0 + 30 * MIN))
        .await
        .unwrap();
    f.clock.advance(31 * MIN);
    assert_eq!(
        conflict(
            f.svc
                .cancel(&act(None), past.detail.identity.incident_id)
                .await
                .unwrap_err()
        ),
        "maintenance-ended"
    );
    let manual = f
        .svc
        .open_manual(&act(None), open_req(&f, "x"))
        .await
        .unwrap();
    assert_eq!(
        conflict(
            f.svc
                .cancel(&act(None), manual.detail.identity.incident_id)
                .await
                .unwrap_err()
        ),
        "not-maintenance"
    );
}

#[tokio::test]
async fn windows_are_bounded() {
    let f = fixture().await;
    let invalid = |r: Result<_, AppError>| {
        assert!(matches!(r, Err(AppError::InvalidInput { .. })), "{r:?}");
    };
    // Ends in the past, ends before starts, longer than 30 days, starts beyond a year.
    invalid(
        f.svc
            .schedule_maintenance(&act(None), window(&f, T0 - 2 * MIN, T0 - MIN))
            .await,
    );
    invalid(
        f.svc
            .schedule_maintenance(&act(None), window(&f, T0 + 2 * MIN, T0 + MIN))
            .await,
    );
    invalid(
        f.svc
            .schedule_maintenance(&act(None), window(&f, T0, T0 + 30 * DAY + 1))
            .await,
    );
    invalid(
        f.svc
            .schedule_maintenance(&act(None), window(&f, T0 + 366 * DAY, T0 + 366 * DAY + MIN))
            .await,
    );
    // The limits themselves are fine.
    f.svc
        .schedule_maintenance(&act(None), window(&f, T0, T0 + 30 * DAY))
        .await
        .unwrap();
    f.svc
        .schedule_maintenance(&act(None), window(&f, T0 + 365 * DAY, T0 + 365 * DAY + MIN))
        .await
        .unwrap();

    // Unknown monitors, an oversized title and an oversized payload are validation errors.
    let mut req = open_req(&f, "t");
    req.monitors = vec![MonitorId::from_uuid(uuid::Uuid::from_u128(5))];
    invalid(f.svc.open_manual(&act(None), req).await);
    invalid(
        f.svc
            .open_manual(&act(None), open_req(&f, &"x".repeat(201)))
            .await,
    );
    let mut req = open_req(&f, "t");
    req.message = Some("é".repeat(1500)); // 3000 bytes: over the row's budget
    invalid(f.svc.open_manual(&act(None), req).await);
}

#[tokio::test]
async fn actions_on_merged_incidents_are_conflicts() {
    let f = fixture().await;
    let opened = f
        .svc
        .open_manual(&act(None), open_req(&f, "dup"))
        .await
        .unwrap();
    let identity = opened.detail.identity;
    let id = identity.incident_id;
    let into = IncidentId::from_uuid(uuid::Uuid::from_u128(1));
    let merge = meshuptime_domain::incident::merged_event(&identity, into);
    f.store
        .apply_alerting(&[AlertingWrite::InsertIncidentEvent(merge)])
        .await
        .unwrap();
    f.projection.refresh().await.unwrap();
    assert!(matches!(
        f.svc.get(id).unwrap().state.lifecycle,
        Lifecycle::Merged { .. }
    ));

    let update = NewUpdate {
        status: Progress::Monitoring,
        message: "m".into(),
        impact: None,
        monitors: None,
    };
    assert_eq!(
        conflict(f.svc.post_update(&act(None), id, update).await.unwrap_err()),
        "incident-merged"
    );
    assert_eq!(
        conflict(f.svc.acknowledge(&act(None), id).await.unwrap_err()),
        "incident-merged"
    );
    assert_eq!(
        conflict(f.svc.resolve(&act(None), id, None).await.unwrap_err()),
        "incident-merged"
    );
    assert_eq!(
        conflict(f.svc.reopen(&act(None), id, None).await.unwrap_err()),
        "incident-merged"
    );
}

#[tokio::test]
async fn keyed_create_replays_and_rejects_a_different_body() {
    let f = fixture().await;
    let c = ctx("POST", "/api/v1/incidents", Some("key-1"));
    let first = f.svc.open_manual(&c, open_req(&f, "Same")).await.unwrap();
    assert!(first.created);
    let rows_before = f
        .store
        .incident_events_since(None, 1000)
        .await
        .unwrap()
        .len();
    f.clock.advance(MIN);
    let again = f.svc.open_manual(&c, open_req(&f, "Same")).await.unwrap();
    assert!(!again.created);
    assert_eq!(
        again.detail.identity.incident_id,
        first.detail.identity.incident_id
    );
    assert_eq!(
        f.store
            .incident_events_since(None, 1000)
            .await
            .unwrap()
            .len(),
        rows_before
    );

    let err = f
        .svc
        .open_manual(&c, open_req(&f, "Different"))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::IdempotencyKeyReused), "{err:?}");

    // Maintenance, too.
    let m = ctx("POST", "/api/v1/maintenance", Some("key-2"));
    let w1 = f
        .svc
        .schedule_maintenance(&m, window(&f, T0 + DAY, T0 + DAY + MIN))
        .await
        .unwrap();
    let w2 = f
        .svc
        .schedule_maintenance(&m, window(&f, T0 + DAY, T0 + DAY + MIN))
        .await
        .unwrap();
    assert!(w1.created && !w2.created);
    assert_eq!(
        w1.detail.identity.incident_id,
        w2.detail.identity.incident_id
    );
    let err = f
        .svc
        .schedule_maintenance(&m, window(&f, T0 + DAY, T0 + DAY + 2 * MIN))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::IdempotencyKeyReused), "{err:?}");
}

/// Every incident row of `stores`, copied into each of them (replication catching up).
async fn union(stores: &[&MemoryStore]) {
    let mut writes: Vec<AlertingWrite> = Vec::new();
    for store in stores {
        let page = store.incidents(None, 1000).await.unwrap();
        let identities: Vec<IncidentIdentity> = page.rows.into_iter().map(Result::unwrap).collect();
        let ids: Vec<IncidentId> = identities.iter().map(|i| i.incident_id).collect();
        let events = store.incident_events(&ids).await.unwrap();
        writes.extend(identities.into_iter().map(AlertingWrite::InsertIncident));
        writes.extend(
            events
                .into_iter()
                .map(|e| AlertingWrite::InsertIncidentEvent(e.unwrap())),
        );
    }
    for store in stores {
        for batch in meshuptime_storage::pack_alerting(writes.clone()).unwrap() {
            store.apply_alerting(&batch).await.unwrap();
        }
    }
}

/// A keyed create retried on another node before the first one's rows replicated writes the
/// same first event (same id), so the union holds one: a second `opened` or `scheduled`
/// would undo later changes and notify again.
#[tokio::test]
async fn a_keyed_create_retried_on_another_node_writes_the_same_first_event() {
    let a = fixture_at(T0).await;
    let b = fixture_at(T0 + MIN).await;
    let on = |n: u128, route: &'static str, key: &str| RequestContext {
        node_id: node_id(n),
        ..ctx("POST", route, Some(key))
    };
    let manual = |f: &Fixture| open_req(f, "Checkout slow");
    let opened_a = a
        .svc
        .open_manual(&on(1, "/api/v1/incidents", "k-open"), manual(&a))
        .await
        .unwrap();
    let opened_b = b
        .svc
        .open_manual(&on(2, "/api/v1/incidents", "k-open"), manual(&b))
        .await
        .unwrap();
    let window = |f: &Fixture| window(f, T0 + DAY, T0 + DAY + MIN);
    let maint_a = a
        .svc
        .schedule_maintenance(&on(1, "/api/v1/maintenance", "k-maint"), window(&a))
        .await
        .unwrap();
    let maint_b = b
        .svc
        .schedule_maintenance(&on(2, "/api/v1/maintenance", "k-maint"), window(&b))
        .await
        .unwrap();
    let ids = [
        opened_a.detail.identity.incident_id,
        maint_a.detail.identity.incident_id,
    ];
    assert_eq!(ids[0], opened_b.detail.identity.incident_id);
    assert_eq!(ids[1], maint_b.detail.identity.incident_id);
    assert_eq!(
        opened_a.detail.events[0].event_id,
        opened_b.detail.events[0].event_id
    );

    union(&[&a.store, &b.store]).await;
    for f in [&a, &b] {
        let events = f.store.incident_events(&ids).await.unwrap();
        let firsts: Vec<(IncidentId, &'static str)> = events
            .into_iter()
            .map(|e| {
                let e = e.unwrap();
                (e.incident_id, e.change.kind())
            })
            .collect();
        assert_eq!(firsts.len(), 2, "{firsts:?}");
        assert!(firsts.contains(&(ids[0], "opened")));
        assert!(firsts.contains(&(ids[1], "scheduled")));
    }
}

/// An identity that replicated without its first event: the create writes that event with the
/// keyed id, at a clock after every event already stored.
#[tokio::test]
async fn a_keyed_create_completes_an_identity_without_its_first_event() {
    let a = fixture_at(T0).await;
    let b = fixture_at(T0 + MIN).await;
    let c = ctx("POST", "/api/v1/incidents", Some("k-half"));
    let first = a.svc.open_manual(&c, open_req(&a, "Half")).await.unwrap();
    let id = first.detail.identity.incident_id;
    // Node B has the identity and a later update, but not the opening.
    let later = IncidentEvent {
        event_id: IncidentEventId::from_uuid(uuid::Uuid::from_u128(77)),
        incident_id: id,
        clock: RevisionClock(T0 + 2 * MIN),
        change: IncidentChange::Update(meshuptime_domain::incident::Update {
            status: Progress::Identified,
            message: "found".into(),
            impact: None,
            monitors: None,
        }),
        author: Author {
            node_id: node_id(1),
            principal: PrincipalId::new("bootstrap-admin").unwrap(),
        },
        created_at: TimestampMs(T0 + 2 * MIN),
    };
    b.store
        .apply_alerting(&[
            AlertingWrite::InsertIncident(first.detail.identity.clone()),
            AlertingWrite::InsertIncidentEvent(later.clone()),
        ])
        .await
        .unwrap();
    let done = b.svc.open_manual(&c, open_req(&b, "Half")).await.unwrap();
    let opening = done
        .detail
        .events
        .iter()
        .find(|e| e.change.kind() == "opened")
        .unwrap();
    assert_eq!(opening.event_id, first.detail.events[0].event_id);
    assert!(opening.clock > later.clock, "{:?}", opening.clock);
}

#[tokio::test]
async fn keyed_action_replays_without_writing() {
    let f = fixture().await;
    let id = f
        .svc
        .open_manual(&act(None), open_req(&f, "a"))
        .await
        .unwrap()
        .detail
        .identity
        .incident_id;
    let c = ctx("POST", "/api/v1/incidents/{id}/resolve", Some("res-1"));
    f.clock.advance(MIN);
    f.svc.resolve(&c, id, Some("done".into())).await.unwrap();
    let rows = f
        .store
        .incident_events_since(None, 1000)
        .await
        .unwrap()
        .len();
    f.clock.advance(MIN);
    // The replay returns the state as it is, with no new event (and no conflict).
    let d = f.svc.resolve(&c, id, Some("done".into())).await.unwrap();
    assert_eq!(d.state.lifecycle, Lifecycle::Resolved);
    assert_eq!(
        f.store
            .incident_events_since(None, 1000)
            .await
            .unwrap()
            .len(),
        rows
    );
    let err = f
        .svc
        .resolve(&c, id, Some("other".into()))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::IdempotencyKeyReused), "{err:?}");
}

#[tokio::test]
async fn writes_are_visible_without_a_refresh() {
    let f = fixture().await;
    let generations = f.projection.subscribe();
    let opened = f
        .svc
        .open_manual(&act(None), open_req(&f, "now"))
        .await
        .unwrap();
    let id = opened.detail.identity.incident_id;
    assert!(generations.has_changed().unwrap());
    assert!(f.projection.get(id).is_some());
    f.clock.advance(MIN);
    f.svc.resolve(&act(None), id, None).await.unwrap();
    assert_eq!(
        f.projection.get(id).unwrap().state.lifecycle,
        Lifecycle::Resolved
    );
    let events = f.projection.get(id).unwrap().events;
    assert!(matches!(
        events.last().unwrap().change,
        IncidentChange::Resolved(_)
    ));
}

#[tokio::test]
async fn execution_failures_never_leak_sql_to_clients() {
    let f = fixture().await;
    f.store.set_write_failure(Some(StorageError::Rejected(
        "rusqlite: SELECT secret FROM incidents WHERE token = 'hunter2'".into(),
    )));
    let e = f
        .svc
        .open_manual(&act(None), open_req(&f, "t"))
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Internal(_)), "{e:?}");
    // An oversized value is still the caller's mistake.
    f.store.set_write_failure(None);
    let mut req = open_req(&f, "t");
    req.message = Some("é".repeat(1500));
    assert!(matches!(
        f.svc.open_manual(&act(None), req).await,
        Err(AppError::InvalidInput { .. })
    ));
}

#[tokio::test]
async fn an_action_on_an_unseen_incident_returns_it() {
    let f = fixture().await;
    // Created elsewhere: in the store, not yet in this node's projection.
    let identity = IncidentIdentity {
        incident_id: IncidentId::from_uuid(uuid::Uuid::from_u128(41)),
        kind: IncidentKind::Manual,
        monitor_id: None,
        opened_at: TimestampMs(T0 - MIN),
        created_by_node: node_id(1),
        created_by: PrincipalId::new("other").unwrap(),
        created_op: None,
    };
    let opened = IncidentEvent {
        event_id: IncidentEventId::from_uuid(uuid::Uuid::from_u128(42)),
        incident_id: identity.incident_id,
        clock: RevisionClock(T0 - MIN + 2),
        change: IncidentChange::Opened(Opened {
            title: "remote".into(),
            impact: Impact::Minor,
            monitors: vec![f.monitors[0]],
            message: None,
        }),
        author: Author {
            node_id: node_id(1),
            principal: PrincipalId::new("other").unwrap(),
        },
        created_at: TimestampMs(T0 - MIN),
    };
    f.store
        .apply_alerting(&[
            AlertingWrite::InsertIncident(identity.clone()),
            AlertingWrite::InsertIncidentEvent(opened),
        ])
        .await
        .unwrap();
    assert!(f.projection.get(identity.incident_id).is_none());
    let d = f
        .svc
        .resolve(&act(None), identity.incident_id, None)
        .await
        .unwrap();
    assert_eq!(d.state.lifecycle, Lifecycle::Resolved);
    assert_eq!(d.state.title, "remote");
    assert_eq!(d.events.len(), 2);
}

/// Delegates to a memory store; the first `incident_events` read waits for a release, so a
/// full reload's snapshot can be held open while a write is observed.
struct GatedStore {
    inner: Arc<MemoryStore>,
    armed: AtomicBool,
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl AlertingState for GatedStore {
    async fn apply_alerting(
        &self,
        w: &[AlertingWrite],
    ) -> Result<meshuptime_storage::WriteReceipt, StorageError> {
        self.inner.apply_alerting(w).await
    }
    async fn incident(
        &self,
        id: IncidentId,
    ) -> Result<Option<meshuptime_storage::Loaded<IncidentIdentity>>, StorageError> {
        self.inner.incident(id).await
    }
    async fn incidents(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<meshuptime_storage::KeysetPage<IncidentIdentity, String>, StorageError> {
        self.inner.incidents(after, limit).await
    }
    async fn incident_events(
        &self,
        ids: &[IncidentId],
    ) -> Result<Vec<meshuptime_storage::Loaded<IncidentEvent>>, StorageError> {
        let rows = self.inner.incident_events(ids).await?;
        if self.armed.swap(false, Ordering::SeqCst) {
            self.reached.notify_one();
            self.release.notified().await;
        }
        Ok(rows)
    }
    async fn incident_events_since(
        &self,
        after: Option<(i64, IncidentEventId)>,
        limit: u32,
    ) -> Result<Vec<meshuptime_storage::Loaded<IncidentEvent>>, StorageError> {
        self.inner.incident_events_since(after, limit).await
    }
    async fn config_docs(
        &self,
        t: meshuptime_domain::config_doc::DocType,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::config_doc::ConfigDocIdentity>>,
        StorageError,
    > {
        self.inner.config_docs(t).await
    }
    async fn config_doc_events(
        &self,
        d: &[meshuptime_domain::ids::ConfigDocId],
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::config_doc::ConfigDocEvent>>,
        StorageError,
    > {
        self.inner.config_doc_events(d).await
    }
    async fn config_doc_heads(
        &self,
        t: meshuptime_domain::config_doc::DocType,
    ) -> Result<Vec<meshuptime_storage::Loaded<meshuptime_storage::DocHead>>, StorageError> {
        self.inner.config_doc_heads(t).await
    }
    async fn config_doc_head(
        &self,
        t: meshuptime_domain::config_doc::DocType,
        id: meshuptime_domain::ids::ConfigDocId,
    ) -> Result<Option<meshuptime_storage::Loaded<meshuptime_storage::DocHead>>, StorageError> {
        self.inner.config_doc_head(t, id).await
    }
    async fn config_doc_counts(
        &self,
        t: meshuptime_domain::config_doc::DocType,
    ) -> Result<meshuptime_storage::DocCounts, StorageError> {
        self.inner.config_doc_counts(t).await
    }
    async fn notifications_since(
        &self,
        a: Option<(i64, meshuptime_domain::ids::NotificationId)>,
        l: u32,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::Notification>>,
        StorageError,
    > {
        self.inner.notifications_since(a, l).await
    }
    async fn notifications_before(
        &self,
        b: Option<(i64, meshuptime_domain::ids::NotificationId)>,
        l: u32,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::Notification>>,
        StorageError,
    > {
        self.inner.notifications_before(b, l).await
    }
    async fn notification(
        &self,
        id: &meshuptime_domain::ids::NotificationId,
    ) -> Result<
        Option<meshuptime_storage::Loaded<meshuptime_domain::notify::Notification>>,
        StorageError,
    > {
        self.inner.notification(id).await
    }
    async fn attempts(
        &self,
        ids: &[meshuptime_domain::ids::NotificationId],
    ) -> Result<Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::Attempt>>, StorageError>
    {
        self.inner.attempts(ids).await
    }
    async fn node_notifiers(
        &self,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::NodeNotifiers>>,
        StorageError,
    > {
        self.inner.node_notifiers().await
    }
}

#[tokio::test]
async fn a_write_observed_during_a_full_reload_survives_it() {
    let f = fixture().await;
    // An incident for the reload to find (so it reads events), resolved by the snapshot.
    let first = f
        .svc
        .open_manual(&act(None), open_req(&f, "one"))
        .await
        .unwrap();
    let first_id = first.detail.identity.incident_id;
    let gated = Arc::new(GatedStore {
        inner: f.store.clone(),
        armed: AtomicBool::new(false),
        reached: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let monitors = Arc::new(MonitorService::new(
        f.store.clone(),
        f.store.clone(),
        f.clock.clone(),
        Arc::new(UuidV7Ids),
    ));
    let projection = Arc::new(IncidentProjection::new(gated.clone(), f.clock.clone()));
    let svc = IncidentService::new(
        gated.clone(),
        projection.clone(),
        monitors,
        f.clock.clone(),
        Arc::new(UuidV7Ids),
    );
    projection.refresh().await.unwrap();
    // A full reload is due again; hold its snapshot open.
    f.clock.advance(6 * MIN);
    gated.armed.store(true, Ordering::SeqCst);
    let reload = tokio::spawn({
        let p = projection.clone();
        async move { p.refresh().await }
    });
    gated.reached.notified().await;
    let new = svc
        .open_manual(&act(None), open_req(&f, "two"))
        .await
        .unwrap();
    let new_id = new.detail.identity.incident_id;
    svc.resolve(&act(None), first_id, None).await.unwrap();
    gated.release.notify_one();
    reload.await.unwrap().unwrap();
    assert!(projection.get(new_id).is_some(), "a new incident vanished");
    assert_eq!(
        projection.get(first_id).unwrap().state.lifecycle,
        Lifecycle::Resolved,
        "an action's event vanished"
    );
}
