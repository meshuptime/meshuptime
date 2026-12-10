#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The incident projection: a node's in-memory fold of the replicated incident rows.

use meshuptime_application::{
    Clock, IncidentFilter, IncidentOrder, IncidentProjection, LifecycleFilter,
};
use meshuptime_domain::ids::{IncidentEventId, IncidentId, MonitorId, NodeId, PrincipalId};
use meshuptime_domain::incident::{
    Detected, Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, Lifecycle,
    MaintenancePhase, Opened, Resolution, ResolvedBy, Scheduled,
};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AlertingState, AlertingWrite, StorageError};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

fn inc(n: u128) -> IncidentId {
    IncidentId::from_uuid(Uuid::from_u128(n))
}
fn mon(n: u128) -> MonitorId {
    MonitorId::from_uuid(Uuid::from_u128(n))
}

fn identity(
    n: u128,
    kind: IncidentKind,
    monitor: Option<u128>,
    opened_at: i64,
) -> IncidentIdentity {
    IncidentIdentity {
        incident_id: inc(n),
        kind,
        monitor_id: monitor.map(mon),
        opened_at: TimestampMs(opened_at),
        created_by_node: NodeId::from_uuid(Uuid::from_u128(9)),
        created_by: PrincipalId::system(),
        created_op: None,
    }
}

fn event(
    event_n: u128,
    incident: u128,
    clock: i64,
    created_at: i64,
    change: IncidentChange,
) -> IncidentEvent {
    IncidentEvent {
        event_id: IncidentEventId::from_uuid(Uuid::from_u128(event_n)),
        incident_id: inc(incident),
        clock: RevisionClock(clock),
        change,
        author: Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(9)),
            principal: PrincipalId::system(),
        },
        created_at: TimestampMs(created_at),
    }
}

fn detected() -> IncidentChange {
    IncidentChange::Detected(Detected {
        state: "down".into(),
        reason: "rule_met".into(),
    })
}

fn resolved() -> IncidentChange {
    IncidentChange::Resolved(Resolution {
        by: ResolvedBy::Auto,
        message: None,
    })
}

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<TestClock>,
    projection: IncidentProjection,
}

fn fixture() -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(TestClock(AtomicI64::new(T0)));
    let projection = IncidentProjection::new(store.clone(), clock.clone());
    Fixture {
        store,
        clock,
        projection,
    }
}

async fn write(store: &MemoryStore, writes: Vec<AlertingWrite>) {
    store.apply_alerting(&writes).await.unwrap();
}

fn ev(e: IncidentEvent) -> AlertingWrite {
    AlertingWrite::InsertIncidentEvent(e)
}
fn id(i: IncidentIdentity) -> AlertingWrite {
    AlertingWrite::InsertIncident(i)
}

#[tokio::test]
async fn projection_folds_late_events() {
    let f = fixture();
    let p = &f.projection;
    let mut generations = p.subscribe();
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Auto, Some(1), T0)),
            ev(event(1, 1, T0, T0, detected())),
            ev(event(2, 1, T0 + MIN, T0 + MIN, IncidentChange::Confirmed)),
        ],
    )
    .await;
    p.refresh().await.unwrap();
    assert!(generations.has_changed().unwrap());
    let state = p.get(inc(1)).unwrap().state;
    assert_eq!(state.lifecycle, Lifecycle::Open);
    assert_eq!(p.incidents_of(mon(1)).len(), 1);

    // An event that replicated late: stamped before the newest one already seen, but within
    // the overlap, so the next refresh still reads it.
    generations.borrow_and_update();
    write(
        &f.store,
        vec![ev(event(3, 1, T0 + 2 * MIN, T0 + MIN / 2, resolved()))],
    )
    .await;
    p.refresh().await.unwrap();
    assert_eq!(p.get(inc(1)).unwrap().state.lifecycle, Lifecycle::Resolved);
    assert!(generations.has_changed().unwrap());
    assert_eq!(p.get(inc(1)).unwrap().events.len(), 3);

    // Nothing new: no change signalled, no duplicate events.
    generations.borrow_and_update();
    p.refresh().await.unwrap();
    assert!(!generations.has_changed().unwrap());
    assert_eq!(p.get(inc(1)).unwrap().events.len(), 3);

    // A row older than the overlap is missed by an incremental refresh, and caught by the
    // periodic full reload.
    write(
        &f.store,
        vec![
            id(identity(2, IncidentKind::Auto, Some(2), T0 - 3_600_000)),
            ev(event(4, 2, T0 - 3_600_000, T0 - 3_600_000, detected())),
        ],
    )
    .await;
    p.refresh().await.unwrap();
    assert!(p.get(inc(2)).is_none());
    f.clock.0.store(T0 + 6 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap();
    assert_eq!(
        p.get(inc(2)).unwrap().state.lifecycle,
        Lifecycle::Provisional
    );
}

#[tokio::test]
async fn an_event_waits_for_its_identity() {
    let f = fixture();
    let p = &f.projection;
    write(&f.store, vec![ev(event(1, 1, T0, T0, detected()))]).await;
    p.refresh().await.unwrap();
    assert!(p.get(inc(1)).is_none(), "never folded without its identity");

    write(
        &f.store,
        vec![id(identity(1, IncidentKind::Auto, Some(1), T0))],
    )
    .await;
    p.refresh().await.unwrap();
    let detail = p.get(inc(1)).unwrap();
    assert_eq!(detail.events.len(), 1);
    assert_eq!(detail.state.lifecycle, Lifecycle::Provisional);
}

#[tokio::test]
async fn a_scan_follows_many_events_sharing_one_timestamp() {
    let f = fixture();
    let projection = IncidentProjection::new(f.store.clone(), f.clock.clone()).with_page_size(2);
    let mut writes = vec![id(identity(1, IncidentKind::Manual, None, T0))];
    // Several pages of events stamped alike.
    for n in 0..5u128 {
        writes.push(ev(event(
            n + 1,
            1,
            T0 + i64::try_from(n).unwrap(),
            T0,
            detected(),
        )));
    }
    write(&f.store, writes).await;
    projection.refresh().await.unwrap();
    assert_eq!(projection.get(inc(1)).unwrap().events.len(), 5);
    // The incremental path pages the same way.
    write(&f.store, vec![ev(event(9, 1, T0 + 9, T0, detected()))]).await;
    projection.refresh().await.unwrap();
    assert_eq!(projection.get(inc(1)).unwrap().events.len(), 6);
}

#[tokio::test]
async fn list_filters_and_pages_by_incident_id() {
    let f = fixture();
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Auto, Some(1), T0)),
            ev(event(1, 1, T0, T0, detected())),
            id(identity(2, IncidentKind::Auto, Some(2), T0)),
            ev(event(2, 2, T0, T0, detected())),
            ev(event(3, 2, T0 + 5, T0, resolved())),
            id(identity(3, IncidentKind::Auto, Some(1), T0)),
            ev(event(4, 3, T0, T0, detected())),
            ev(event(
                5,
                3,
                T0 + 1,
                T0,
                IncidentChange::Merged(meshuptime_domain::incident::MergedInto { into: inc(1) }),
            )),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    let p = &f.projection;
    let all = |filter| p.list(filter, None, 10).unwrap().0.len();
    assert_eq!(
        all(IncidentFilter::default()),
        2,
        "merged is hidden by default"
    );
    assert_eq!(
        all(IncidentFilter {
            include_merged: true,
            ..Default::default()
        }),
        3
    );
    let open = IncidentFilter {
        lifecycle: LifecycleFilter::Open,
        ..Default::default()
    };
    assert_eq!(
        p.list(open, None, 10).unwrap().0[0].identity.incident_id,
        inc(1)
    );
    let resolved_only = IncidentFilter {
        lifecycle: LifecycleFilter::Resolved,
        ..Default::default()
    };
    assert_eq!(
        p.list(resolved_only, None, 10).unwrap().0[0]
            .identity
            .incident_id,
        inc(2)
    );
    let (page, next) = p.list(IncidentFilter::default(), None, 1).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(next.map(|n| n.id), Some(inc(1)));
    let (page, next) = p.list(IncidentFilter::default(), next, 1).unwrap();
    assert_eq!(page[0].identity.incident_id, inc(2));
    assert_eq!(next, None);
    let by_monitor = IncidentFilter {
        monitor: Some(mon(2)),
        ..Default::default()
    };
    assert_eq!(p.list(by_monitor, None, 10).unwrap().0.len(), 1);
}

#[tokio::test]
async fn maintenance_covering_follows_the_window() {
    let f = fixture();
    let scheduled = |starts, ends| {
        IncidentChange::Scheduled(Scheduled {
            title: "db upgrade".into(),
            monitors: vec![mon(1), mon(2)],
            starts_at_ms: starts,
            ends_at_ms: ends,
            message: None,
        })
    };
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Maintenance, None, T0)),
            ev(event(1, 1, T0, T0, scheduled(T0 + MIN, T0 + 10 * MIN))),
            id(identity(2, IncidentKind::Maintenance, None, T0)),
            ev(event(2, 2, T0, T0, scheduled(T0 + MIN, T0 + 10 * MIN))),
            ev(event(3, 2, T0 + 1, T0, IncidentChange::Cancelled)),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    let p = &f.projection;
    assert!(p.maintenance_covering(T0).is_empty(), "not started");
    assert_eq!(p.maintenance_covering(T0 + 5 * MIN).len(), 2);
    assert!(p.maintenance_covering(T0 + 10 * MIN).is_empty(), "ended");
}

#[tokio::test]
async fn the_projection_is_loaded_once_a_full_reload_succeeds() {
    let f = fixture();
    let p = &f.projection;
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Auto, Some(1), T0)),
            ev(event(1, 1, T0, T0, detected())),
        ],
    )
    .await;
    assert!(!p.is_loaded(), "nothing read yet");
    // Rows this node wrote itself are not the replicated state.
    p.observe(
        Some(identity(2, IncidentKind::Auto, Some(2), T0)),
        vec![event(2, 2, T0, T0, detected())],
    );
    assert!(!p.is_loaded());
    // A failed first load leaves it unloaded.
    f.store
        .set_failure(Some(StorageError::Unavailable("test".into())));
    assert!(p.refresh().await.is_err());
    assert!(!p.is_loaded());
    f.store.set_failure(None);
    p.refresh().await.unwrap();
    assert!(p.is_loaded());
    assert_eq!(p.incidents_of(mon(1)).len(), 1);
    // And stays loaded through a later failure: what it holds is still the last good read.
    f.clock.0.store(T0 + MIN, Ordering::SeqCst);
    f.store
        .set_failure(Some(StorageError::Unavailable("test".into())));
    assert!(p.refresh().await.is_err());
    assert!(p.is_loaded());
}

#[tokio::test]
async fn a_kept_event_survives_a_full_reload() {
    let f = fixture();
    let p = &f.projection;
    p.refresh().await.unwrap();
    // An event whose identity is missing, stamped long before anything else, next to an
    // incident that moves the watermark on.
    write(
        &f.store,
        vec![
            ev(event(1, 1, T0 - 30 * MIN, T0 - 30 * MIN, detected())),
            id(identity(2, IncidentKind::Auto, Some(2), T0)),
            ev(event(2, 2, T0, T0, detected())),
        ],
    )
    .await;
    p.refresh().await.unwrap();
    assert!(p.get(inc(1)).is_none());
    // A full reload (no identity, so it reads none of that incident's events).
    f.clock.0.store(T0 + 6 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap();
    write(
        &f.store,
        vec![id(identity(1, IncidentKind::Auto, Some(1), T0 - 30 * MIN))],
    )
    .await;
    // Incremental, and the event is far outside its overlap: only the kept copy can fold.
    f.clock.0.store(T0 + 7 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap();
    assert_eq!(p.get(inc(1)).unwrap().events.len(), 1);
}

#[tokio::test]
async fn a_future_stamped_event_does_not_blind_the_incremental_scan() {
    let f = fixture();
    let p = &f.projection;
    p.refresh().await.unwrap();
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Auto, Some(1), T0)),
            ev(event(1, 1, T0, T0 + 60 * MIN, detected())),
        ],
    )
    .await;
    p.refresh().await.unwrap();
    assert!(p.get(inc(1)).is_some());
    f.clock.0.store(T0 + MIN, Ordering::SeqCst);
    write(
        &f.store,
        vec![
            id(identity(2, IncidentKind::Auto, Some(2), T0 + MIN)),
            ev(event(2, 2, T0 + MIN, T0 + MIN, detected())),
        ],
    )
    .await;
    p.refresh().await.unwrap();
    assert!(p.get(inc(2)).is_some(), "seen without a full reload");
}

#[tokio::test]
async fn changed_since_returns_incidents_with_a_recent_event_in_fold_order() {
    let f = fixture();
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Auto, Some(1), T0)),
            ev(event(1, 1, T0, T0, detected())),
            ev(event(2, 1, T0 + MIN, T0 + MIN, IncidentChange::Confirmed)),
            id(identity(2, IncidentKind::Auto, Some(2), T0 - 10 * MIN)),
            ev(event(3, 2, T0 - 10 * MIN, T0 - 10 * MIN, detected())),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    let recent = f.projection.changed_since(T0);
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].identity.incident_id, inc(1));
    assert_eq!(recent[0].events.len(), 2);
    assert_eq!(f.projection.changed_since(T0 - 20 * MIN).len(), 2);
    assert!(f.projection.changed_since(T0 + 2 * MIN).is_empty());
}

/// A refresh that fails is counted (`meshuptime_alerting_errors_total{task="projection"}` and
/// `refresh_errors`), and the loop carries on until cancelled.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn failed_refreshes_are_counted_and_the_loop_carries_on() {
    use std::time::Duration;
    let (recorder, metrics) = meshuptime_observability::build_recorder();
    let _local = ::metrics::set_default_local_recorder(&recorder);
    let f = fixture();
    f.store
        .set_failure(Some(StorageError::Unavailable("test".into())));
    let projection = Arc::new(f.projection);
    let cancel = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(
        projection
            .clone()
            .run(Duration::from_secs(2), cancel.clone()),
    );
    // Refreshes at 0 s and 2 s fail.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(projection.refresh_errors(), 2);
    let failed = metrics
        .render()
        .lines()
        .find(|l| l.starts_with("meshuptime_alerting_errors_total{task=\"projection\"}"))
        .map(|l| l.rsplit(' ').next().unwrap().to_string());
    assert_eq!(failed.as_deref(), Some("2"), "{}", metrics.render());
    f.store.set_failure(None);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(projection.is_loaded(), "the next refresh succeeds");
    cancel.cancel();
    task.await.unwrap();
}

/// `incidents_of` answers from an index by monitor: whatever way an incident arrived (a full
/// reload, an incremental read, a write this node observed), it returns exactly the automatic
/// incidents whose identity names the monitor, every lifecycle, in incident id order.
#[tokio::test]
async fn incidents_of_returns_a_monitors_automatic_incidents_however_they_arrived() {
    let f = fixture();
    let all_auto = |f: &Fixture, m: MonitorId| {
        let (every, _) = f
            .projection
            .list(
                IncidentFilter {
                    lifecycle: LifecycleFilter::All,
                    include_merged: true,
                    ..Default::default()
                },
                None,
                usize::MAX,
            )
            .unwrap();
        every
            .into_iter()
            .map(|i| (i.identity, i.state))
            .filter(|(i, _)| i.kind == IncidentKind::Auto && i.monitor_id == Some(m))
            .collect::<Vec<_>>()
    };
    let check = |f: &Fixture, step: &str| {
        for m in 1..=4 {
            let of = f.projection.incidents_of(mon(m));
            assert_eq!(of, all_auto(f, mon(m)), "{step}: monitor {m}");
            assert!(
                of.windows(2)
                    .all(|w| w[0].0.incident_id < w[1].0.incident_id)
            );
        }
    };
    // Monitors 1 and 2 have automatic incidents (one resolved); incident 3 is manual and
    // names monitor 1 in its events, which does not make it monitor 1's.
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Auto, Some(1), T0)),
            ev(event(11, 1, T0, T0, detected())),
            id(identity(2, IncidentKind::Auto, Some(2), T0)),
            ev(event(21, 2, T0, T0, detected())),
            ev(event(22, 2, T0 + 5, T0 + 5, resolved())),
            id(identity(3, IncidentKind::Manual, None, T0)),
            ev(event(
                31,
                3,
                T0,
                T0,
                IncidentChange::Opened(meshuptime_domain::incident::Opened {
                    title: "x".into(),
                    impact: meshuptime_domain::incident::Impact::Minor,
                    monitors: vec![mon(1)],
                    message: None,
                }),
            )),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    check(&f, "full reload");
    assert_eq!(f.projection.incidents_of(mon(1)).len(), 1);

    // An incremental read brings a second incident of monitor 1 and one of monitor 3.
    f.clock.0.fetch_add(MIN, Ordering::SeqCst);
    write(
        &f.store,
        vec![
            id(identity(4, IncidentKind::Auto, Some(1), T0 + MIN)),
            ev(event(41, 4, T0 + MIN, T0 + MIN, detected())),
            id(identity(5, IncidentKind::Auto, Some(3), T0 + MIN)),
            ev(event(51, 5, T0 + MIN, T0 + MIN, detected())),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    check(&f, "incremental");
    assert_eq!(f.projection.incidents_of(mon(1)).len(), 2);

    // A write this node observed, not yet read back.
    let observed = identity(6, IncidentKind::Auto, Some(4), T0 + MIN);
    f.projection.observe(
        Some(observed.clone()),
        vec![event(61, 6, T0 + MIN, T0 + MIN, detected())],
    );
    check(&f, "observed");
    assert_eq!(f.projection.incidents_of(mon(4)).len(), 1);

    // A full reload keeps everything, the observed write included.
    write(
        &f.store,
        vec![
            id(observed),
            ev(event(61, 6, T0 + MIN, T0 + MIN, detected())),
        ],
    )
    .await;
    f.clock.0.fetch_add(10 * MIN, Ordering::SeqCst);
    f.projection.refresh().await.unwrap();
    check(&f, "second full reload");
    assert!(f.projection.incidents_of(mon(9)).is_empty());
}

/// The change feed names every incident that gained events (or its identity) once it can be
/// read, with the distinct kinds of what it gained — all of its events when that batch is what
/// made it readable — whichever path brought the rows, and never for a row read again.
#[tokio::test]
async fn the_change_feed_announces_each_event_once_it_can_be_read() {
    use meshuptime_application::IncidentTouched;
    use tokio::sync::broadcast::error::TryRecvError;
    let f = fixture();
    let p = &f.projection;
    let mut feed = p.changes();
    let mut next = || match feed.try_recv() {
        Ok(t) => Some(t),
        Err(TryRecvError::Empty) => None,
        Err(e) => panic!("{e}"),
    };
    p.refresh().await.unwrap();
    assert_eq!(next(), None, "nothing to read");

    // Events before their identity: nothing to announce until the identity arrives.
    let first = event(1, 1, T0, T0, detected());
    let second = event(2, 1, T0 + 1, T0 + 1, detected());
    p.observe(None, vec![first.clone(), second.clone()]);
    assert_eq!(next(), None);
    let identity_1 = identity(1, IncidentKind::Auto, Some(1), T0);
    p.observe(Some(identity_1.clone()), Vec::new());
    assert_eq!(
        next(),
        Some(IncidentTouched {
            incident_id: inc(1),
            kind: IncidentKind::Auto,
            monitor_id: Some(mon(1)),
            lifecycle: Lifecycle::Provisional,
            new_event_kinds: vec!["detected"],
        })
    );
    assert_eq!(next(), None);

    // The same rows again, observed or read: nothing.
    p.observe(Some(identity_1.clone()), vec![first.clone()]);
    write(&f.store, vec![id(identity_1), ev(first), ev(second)]).await;
    f.clock.0.store(T0 + 6 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap(); // full reload
    f.clock.0.store(T0 + 7 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap(); // incremental
    assert_eq!(next(), None);

    // New events by an incremental read: their kinds, in fold order.
    write(
        &f.store,
        vec![
            ev(event(4, 1, T0 + 7 * MIN + 2, T0 + 7 * MIN, resolved())),
            ev(event(
                3,
                1,
                T0 + 7 * MIN + 1,
                T0 + 7 * MIN,
                IncidentChange::Confirmed,
            )),
        ],
    )
    .await;
    p.refresh().await.unwrap();
    assert_eq!(
        next().map(|t| (t.lifecycle, t.new_event_kinds)),
        Some((Lifecycle::Resolved, vec!["confirmed", "resolved"]))
    );
    assert_eq!(next(), None);

    // A late row only the full reload reads: announced then, once.
    write(
        &f.store,
        vec![ev(event(
            5,
            1,
            T0 + 2,
            T0 - 60 * MIN,
            IncidentChange::Acknowledged,
        ))],
    )
    .await;
    f.clock.0.store(T0 + 8 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap();
    assert_eq!(next(), None, "outside the incremental overlap");
    f.clock.0.store(T0 + 13 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap();
    assert_eq!(
        next().map(|t| t.new_event_kinds),
        Some(vec!["acknowledged"])
    );
    f.clock.0.store(T0 + 19 * MIN, Ordering::SeqCst);
    p.refresh().await.unwrap();
    assert_eq!(next(), None);
}

fn scheduled(starts: i64, ends: i64, monitors: Vec<MonitorId>) -> IncidentChange {
    IncidentChange::Scheduled(Scheduled {
        title: "window".into(),
        monitors,
        starts_at_ms: starts,
        ends_at_ms: ends,
        message: None,
    })
}

fn opened(impact: Impact, monitors: Vec<MonitorId>) -> IncidentChange {
    IncidentChange::Opened(Opened {
        title: "manual".into(),
        impact,
        monitors,
        message: None,
    })
}

fn listed(p: &IncidentProjection, filter: IncidentFilter) -> Vec<IncidentId> {
    p.list(filter, None, 100)
        .unwrap()
        .0
        .iter()
        .map(|i| i.identity.incident_id)
        .collect()
}

#[tokio::test]
async fn listing_orders_by_opened_at_either_way_and_pages_in_that_order() {
    let f = fixture();
    // Ids run against the opening times, so the orders differ from id order.
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Manual, None, T0 + 30)),
            ev(event(
                1,
                1,
                T0 + 30,
                T0,
                opened(Impact::Minor, vec![mon(1)]),
            )),
            id(identity(2, IncidentKind::Manual, None, T0 + 20)),
            ev(event(
                2,
                2,
                T0 + 20,
                T0,
                opened(Impact::Minor, vec![mon(1)]),
            )),
            id(identity(3, IncidentKind::Manual, None, T0 + 10)),
            ev(event(
                3,
                3,
                T0 + 10,
                T0,
                opened(Impact::Minor, vec![mon(1)]),
            )),
            // Same opening time as 3: the id breaks the tie in the chosen direction.
            id(identity(4, IncidentKind::Manual, None, T0 + 10)),
            ev(event(
                4,
                4,
                T0 + 10,
                T0,
                opened(Impact::Minor, vec![mon(1)]),
            )),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    let p = &f.projection;
    let by = |order| IncidentFilter {
        order,
        ..Default::default()
    };
    assert_eq!(
        listed(p, by(IncidentOrder::Oldest)),
        vec![inc(3), inc(4), inc(2), inc(1)]
    );
    assert_eq!(
        listed(p, by(IncidentOrder::Newest)),
        vec![inc(1), inc(2), inc(4), inc(3)]
    );
    // Paging newest first walks the same sequence with no repeat or gap.
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let (page, next) = p.list(by(IncidentOrder::Newest), after, 3).unwrap();
        seen.extend(page.iter().map(|i| i.identity.incident_id));
        match next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    assert_eq!(seen, vec![inc(1), inc(2), inc(4), inc(3)]);
}

#[tokio::test]
async fn maintenance_ends_in_listings_and_the_summary_by_the_clock() {
    let f = fixture();
    let (soon, later) = (T0 + 10 * MIN, T0 + 20 * MIN);
    write(
        &f.store,
        vec![
            // 1: ends in the future; 2: scheduled for later; 3: cancelled; 4: already over.
            id(identity(1, IncidentKind::Maintenance, None, T0)),
            ev(event(1, 1, T0, T0, scheduled(T0 - MIN, soon, vec![mon(1)]))),
            id(identity(2, IncidentKind::Maintenance, None, T0 + 1)),
            ev(event(
                2,
                2,
                T0,
                T0,
                scheduled(soon, later, vec![mon(1), mon(2)]),
            )),
            id(identity(3, IncidentKind::Maintenance, None, T0 + 2)),
            ev(event(3, 3, T0, T0, scheduled(soon, later, vec![mon(2)]))),
            ev(event(4, 3, T0 + 1, T0, IncidentChange::Cancelled)),
            id(identity(4, IncidentKind::Maintenance, None, T0 + 3)),
            ev(event(
                5,
                4,
                T0,
                T0,
                scheduled(T0 - 2 * MIN, T0 - MIN, vec![mon(1)]),
            )),
        ],
    )
    .await;
    write(
        &f.store,
        vec![
            // A manual critical incident, and an automatic one with and without an impact set.
            id(identity(5, IncidentKind::Manual, None, T0 + 4)),
            ev(event(6, 5, T0, T0, opened(Impact::Critical, vec![mon(2)]))),
            id(identity(6, IncidentKind::Auto, Some(2), T0 + 5)),
            ev(event(7, 6, T0, T0, detected())),
            id(identity(7, IncidentKind::Auto, Some(1), T0 + 6)),
            ev(event(8, 7, T0, T0, detected())),
            ev(event(
                9,
                7,
                T0 + 1,
                T0,
                IncidentChange::Update(meshuptime_domain::incident::Update {
                    status: meshuptime_domain::incident::Progress::Identified,
                    message: "x".into(),
                    impact: Some(Impact::Major),
                    monitors: None,
                }),
            )),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    let p = &f.projection;
    let state = |lifecycle| IncidentFilter {
        lifecycle,
        kind: Some(IncidentKind::Maintenance),
        ..Default::default()
    };
    // Now: 1 in progress, 2 scheduled, 3 cancelled and 4 completed (both resolved).
    assert_eq!(
        listed(p, state(LifecycleFilter::Open)),
        vec![inc(1), inc(2)]
    );
    assert_eq!(
        listed(p, state(LifecycleFilter::Resolved)),
        vec![inc(3), inc(4)]
    );
    let phase = |phases: Vec<MaintenancePhase>| IncidentFilter {
        phases,
        lifecycle: LifecycleFilter::All,
        ..Default::default()
    };
    assert_eq!(
        listed(p, phase(vec![MaintenancePhase::Scheduled])),
        vec![inc(2)]
    );
    assert_eq!(
        listed(
            p,
            phase(vec![
                MaintenancePhase::InProgress,
                MaintenancePhase::Cancelled
            ])
        ),
        vec![inc(1), inc(3)]
    );
    // A phase filter never matches incidents that are not maintenance windows.
    assert_eq!(
        listed(p, phase(vec![MaintenancePhase::Completed])),
        vec![inc(4)]
    );

    let s = p.summary(None);
    assert_eq!(
        (s.open, s.critical, s.major, s.minor, s.none),
        (5, 1, 1, 0, 3)
    );
    assert_eq!((s.auto, s.manual, s.maintenance), (2, 1, 2), "open by kind");
    assert_eq!((s.scheduled, s.in_progress), (1, 1));
    // Monitor 2: window 2, manual 5 and automatic 6 (window 3 is cancelled).
    let s = p.summary(Some(mon(2)));
    assert_eq!(
        (s.open, s.critical, s.major, s.minor, s.none),
        (3, 1, 0, 0, 2)
    );
    assert_eq!((s.auto, s.manual, s.maintenance), (1, 1, 1));
    assert_eq!((s.scheduled, s.in_progress), (1, 0));
    // The summary agrees with the open listing for the same monitor.
    assert_eq!(
        listed(
            p,
            IncidentFilter {
                lifecycle: LifecycleFilter::Open,
                monitor: Some(mon(2)),
                ..Default::default()
            }
        )
        .len(),
        3
    );

    // Time moves: window 1 ends, window 2 starts.
    f.clock.0.store(soon + MIN, Ordering::SeqCst);
    assert_eq!(listed(p, state(LifecycleFilter::Open)), vec![inc(2)]);
    let s = p.summary(None);
    assert_eq!((s.scheduled, s.in_progress, s.open), (0, 1, 4));
    assert_eq!((s.auto, s.manual, s.maintenance), (2, 1, 1));
}

#[tokio::test]
async fn the_change_feed_announces_a_cancelled_window_as_resolved() {
    let f = fixture();
    let p = &f.projection;
    let mut feed = p.changes();
    let window = identity(1, IncidentKind::Maintenance, None, T0);
    p.observe(
        Some(window),
        vec![event(
            1,
            1,
            T0,
            T0,
            scheduled(T0 + MIN, T0 + 2 * MIN, vec![mon(1)]),
        )],
    );
    let t = feed.try_recv().unwrap();
    assert_eq!(t.lifecycle, Lifecycle::Open, "scheduled windows are open");
    p.observe(
        None,
        vec![event(2, 1, T0 + 1, T0 + 1, IncidentChange::Cancelled)],
    );
    let t = feed.try_recv().unwrap();
    assert_eq!(t.new_event_kinds, vec!["cancelled"]);
    assert_eq!(t.lifecycle, Lifecycle::Resolved);
}

#[tokio::test]
async fn a_position_is_the_opening_time_and_id_and_an_unknown_one_without_a_time_is_refused() {
    use meshuptime_application::IncidentPosition;
    let f = fixture();
    write(
        &f.store,
        vec![
            id(identity(1, IncidentKind::Manual, None, T0 + 10)),
            ev(event(1, 1, T0, T0, opened(Impact::Minor, vec![mon(1)]))),
            id(identity(2, IncidentKind::Manual, None, T0 + 20)),
            ev(event(2, 2, T0, T0, opened(Impact::Minor, vec![mon(1)]))),
        ],
    )
    .await;
    f.projection.refresh().await.unwrap();
    let p = &f.projection;
    let after = |opened_at| IncidentPosition {
        id: inc(99),
        opened_at,
    };
    // A position that carries its time needs no lookup: it pages from there even though the
    // incident is not known on this node (yet).
    let (page, _) = p
        .list(
            IncidentFilter::default(),
            Some(after(Some(TimestampMs(T0 + 15)))),
            10,
        )
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].identity.incident_id, inc(2));
    // Without one, an unknown incident cannot be placed: never an empty last page.
    assert!(
        p.list(IncidentFilter::default(), Some(after(None)), 10)
            .is_none()
    );
    // A known incident without a time is looked up (cursors from before the time was carried).
    let legacy = IncidentPosition {
        id: inc(1),
        opened_at: None,
    };
    assert_eq!(
        p.list(IncidentFilter::default(), Some(legacy), 10)
            .unwrap()
            .0
            .len(),
        1
    );
    // The next position carries the opening time.
    let (_, next) = p.list(IncidentFilter::default(), None, 1).unwrap();
    assert_eq!(
        next,
        Some(IncidentPosition {
            id: inc(1),
            opened_at: Some(TimestampMs(T0 + 10))
        })
    );
}
