#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The event hub: ids `<boot>-<seq>`, a bounded replay ring, bounded per-client queues, and the
//! sources that turn health, incident and mesh changes into events.

use futures::{FutureExt, StreamExt};
use meshuptime_application::{
    Clock, EventHub, HEALTH_RELOAD_ABOVE, HealthSnapshot, IncidentProjection, Item,
    MeshViewProvider, Subscription, Topic, WatchedHealth, health_source, incident_source,
    mesh_source,
};
use meshuptime_domain::ids::{
    BootId, IncidentEventId, IncidentId, MonitorId, NodeId, PrincipalId, RevisionId,
};
use meshuptime_domain::incident::{
    Detected, Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, Opened,
    Progress, Update,
};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::{MeshView, PeerView};
use meshuptime_domain::monitor::{
    Author, HealthReason, HealthState, MonitorHealth, MonitorType, ProbeAssessment, ProbeVerdict,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AlertingState, AlertingWrite};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;

fn boot(n: u128) -> BootId {
    BootId::from_uuid(Uuid::from_u128(n))
}

fn topics(ts: &[Topic]) -> BTreeSet<Topic> {
    ts.iter().copied().collect()
}

fn all() -> BTreeSet<Topic> {
    topics(&[Topic::Health, Topic::Incidents, Topic::Mesh])
}

/// Everything the subscription has ready now, without waiting (and without tokio's per-poll
/// budget cutting a long drain short).
fn ready(sub: &mut Subscription) -> Vec<Item> {
    let mut items = Vec::new();
    while let Some(Some(item)) = tokio::task::unconstrained(sub.next()).now_or_never() {
        items.push(item);
    }
    items
}

/// The sequence numbers of the events among `items` (`0` stands for a resync).
fn seqs(items: &[Item]) -> Vec<u64> {
    items
        .iter()
        .map(|i| match i {
            Item::Event(e) => e.id.seq(),
            Item::Resync => 0,
        })
        .collect()
}

fn ended(sub: &mut Subscription) -> bool {
    matches!(
        tokio::task::unconstrained(sub.next()).now_or_never(),
        Some(None)
    )
}

#[tokio::test(start_paused = true)]
async fn replays_exactly_the_missed_events() {
    let hub = EventHub::new(boot(1), 8, 16);
    let ids: Vec<String> = (1..=5)
        .map(|n| {
            let topic = if n % 2 == 0 {
                Topic::Incidents
            } else {
                Topic::Health
            };
            hub.publish(topic, "test", json!({ "n": n })).to_string()
        })
        .collect();
    assert_eq!(ids[1], format!("{}-2", boot(1)));

    // Reconnecting after event 2: events 3, 4 and 5 once, in order, then live ones.
    let mut sub = hub.subscribe(all(), Some(&ids[1]));
    let replayed = ready(&mut sub);
    assert_eq!(seqs(&replayed), vec![3, 4, 5]);
    let Item::Event(third) = &replayed[0] else {
        unreachable!()
    };
    assert_eq!(third.topic, Topic::Health);
    assert_eq!(third.kind, "test");
    assert_eq!(third.data, json!({ "n": 3 }));
    hub.publish(Topic::Mesh, "test", json!({ "n": 6 }));
    assert_eq!(seqs(&ready(&mut sub)), vec![6]);

    // The newest id: nothing to replay, no resync, just what comes next.
    let mut caught_up = hub.subscribe(all(), Some(&format!("{}-6", boot(1))));
    assert!(ready(&mut caught_up).is_empty());

    // Without an id: live events only.
    let mut fresh = hub.subscribe(all(), None);
    assert!(ready(&mut fresh).is_empty());
    hub.publish(Topic::Health, "test", json!({ "n": 7 }));
    assert_eq!(seqs(&ready(&mut caught_up)), vec![7]);
    assert_eq!(seqs(&ready(&mut fresh)), vec![7]);
}

#[tokio::test(start_paused = true)]
async fn replay_returns_only_the_subscribed_topics() {
    let hub = EventHub::new(boot(1), 8, 16);
    let first = hub.publish(Topic::Health, "test", json!({}));
    hub.publish(Topic::Incidents, "test", json!({}));
    hub.publish(Topic::Mesh, "test", json!({}));
    hub.publish(Topic::Incidents, "test", json!({}));
    let mut sub = hub.subscribe(
        topics(&[Topic::Incidents, Topic::Mesh]),
        Some(&first.to_string()),
    );
    assert_eq!(seqs(&ready(&mut sub)), vec![2, 3, 4]);
    hub.publish(Topic::Health, "test", json!({}));
    hub.publish(Topic::Mesh, "test", json!({}));
    assert_eq!(seqs(&ready(&mut sub)), vec![6]);
}

#[tokio::test(start_paused = true)]
async fn unknown_old_or_other_boot_ids_start_with_resync() {
    // A ring of 4 after 6 events holds 3..=6.
    let hub = EventHub::new(boot(1), 4, 16);
    for _ in 0..6 {
        hub.publish(Topic::Health, "test", json!({}));
    }
    let b = boot(1);
    let resyncing = [
        "not-an-id".to_string(),
        String::new(),
        format!("{b}"),
        format!("{b}-x"),
        format!("{}-5", boot(2)),
        // Never issued: seqs start at 1, and 7 is still to come.
        format!("{b}-0"),
        format!("{b}-7"),
        // Event 2 is gone from the ring: resuming after 1 would skip it.
        format!("{b}-1"),
    ];
    let mut subs: Vec<Subscription> = resyncing
        .iter()
        .map(|id| hub.subscribe(all(), Some(id)))
        .collect();
    for (id, sub) in resyncing.iter().zip(&mut subs) {
        assert_eq!(seqs(&ready(sub)), vec![0], "{id:?} resyncs first");
    }
    hub.publish(Topic::Health, "test", json!({}));
    for (id, sub) in resyncing.iter().zip(&mut subs) {
        assert_eq!(seqs(&ready(sub)), vec![7], "{id:?} then goes live");
    }

    // The ring now holds 4..=7. Event 3 was evicted, but nothing after it was: resuming after
    // it replays from 4, no resync. Resuming after 2 would skip 3.
    let mut edge = hub.subscribe(all(), Some(&format!("{b}-3")));
    assert_eq!(seqs(&ready(&mut edge)), vec![4, 5, 6, 7]);
    let mut just_evicted = hub.subscribe(all(), Some(&format!("{b}-2")));
    assert_eq!(seqs(&ready(&mut just_evicted)), vec![0]);
}

#[tokio::test(start_paused = true)]
async fn a_lagging_client_gets_resync_and_ends_without_affecting_others() {
    let (recorder, metrics) = meshuptime_observability::build_recorder();
    let _local = ::metrics::set_default_local_recorder(&recorder);
    let hub = EventHub::new(boot(1), 64, 2);
    let mut stalled = hub.subscribe(all(), None);
    let mut reading = hub.subscribe(all(), None);
    let mut other_topic = hub.subscribe(topics(&[Topic::Mesh]), None);
    for n in 1..=5u64 {
        // Never blocks, however full the stalled client's queue is.
        hub.publish(Topic::Health, "test", json!({ "n": n }));
        assert_eq!(seqs(&ready(&mut reading)), vec![n]);
    }
    // The stalled client's queue held two events; the third made it lag. It gets a resync
    // (not the stale queue) and its stream ends.
    assert_eq!(seqs(&ready(&mut stalled)), vec![0]);
    assert!(ended(&mut stalled));
    // The others carry on.
    hub.publish(Topic::Mesh, "test", json!({}));
    assert_eq!(seqs(&ready(&mut reading)), vec![6]);
    assert_eq!(seqs(&ready(&mut other_topic)), vec![6]);

    let out = metrics.render();
    assert!(
        out.lines()
            .any(|l| l == "meshuptime_event_clients_lagged_total 1"),
        "{out}"
    );
    assert!(
        out.lines().any(|l| l == "meshuptime_event_streams 2"),
        "the lagging client is dropped from the hub: {out}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_lagging_client_resyncs_even_while_replaying() {
    let hub = EventHub::new(boot(1), 64, 1);
    let first = hub.publish(Topic::Health, "test", json!({}));
    hub.publish(Topic::Health, "test", json!({}));
    let mut sub = hub.subscribe(all(), Some(&first.to_string()));
    // Two live events overflow the queue of one before the replay is read.
    hub.publish(Topic::Health, "test", json!({}));
    hub.publish(Topic::Health, "test", json!({}));
    assert_eq!(seqs(&ready(&mut sub)), vec![0]);
    assert!(ended(&mut sub));

    // One that starts with a resync and lags before reading it: one resync, then the end.
    let mut resyncing = hub.subscribe(all(), Some("unknown"));
    hub.publish(Topic::Health, "test", json!({}));
    hub.publish(Topic::Health, "test", json!({}));
    assert_eq!(seqs(&ready(&mut resyncing)), vec![0]);
    assert!(ended(&mut resyncing));
}

#[test]
fn dropped_subscribers_are_pruned() {
    let (recorder, metrics) = meshuptime_observability::build_recorder();
    let _local = ::metrics::set_default_local_recorder(&recorder);
    let gauge = || {
        metrics.render().lines().find_map(|l| {
            l.strip_prefix("meshuptime_event_streams ")
                .map(str::to_string)
        })
    };
    let hub = EventHub::new(boot(1), 8, 4);
    let a = hub.subscribe(all(), None);
    let b = hub.subscribe(topics(&[Topic::Health]), None);
    assert_eq!(gauge().as_deref(), Some("2"));
    drop(a);
    assert_eq!(gauge().as_deref(), Some("1"));
    drop(b);
    assert_eq!(gauge().as_deref(), Some("0"));
    hub.publish(Topic::Health, "test", json!({}));
    hub.publish(Topic::Health, "test", json!({}));
    hub.publish(Topic::Mesh, "test", json!({}));
    let out = metrics.render();
    assert!(
        out.lines()
            .any(|l| l == "meshuptime_events_published_total{topic=\"health\"} 2"),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|l| l == "meshuptime_events_published_total{topic=\"mesh\"} 1"),
        "{out}"
    );
}

/// Subscriptions taken while another thread publishes: each one resumed from an id gets exactly
/// the later events, once and in order, and each live one a gap-free run up to the last event.
#[test]
fn publish_racing_subscribe_never_loses_or_duplicates() {
    const EVENTS: u64 = 1000;
    const SUBSCRIPTIONS: usize = 200;
    let hub = EventHub::new(boot(1), 2048, 2048);
    let published = AtomicU64::new(0);
    let mut resumed: Vec<(u64, Subscription)> = Vec::new();
    let mut live: Vec<Subscription> = Vec::new();
    std::thread::scope(|s| {
        s.spawn(|| {
            for n in 1..=EVENTS {
                let topic = [Topic::Health, Topic::Incidents, Topic::Mesh][(n % 3) as usize];
                let id = hub.publish(topic, "test", json!({}));
                published.store(id.seq(), Ordering::Release);
                std::thread::yield_now();
            }
        });
        let mut last_seen = 0;
        while resumed.len() < SUBSCRIPTIONS {
            let last = published.load(Ordering::Acquire);
            if last == EVENTS {
                break;
            }
            if last == last_seen {
                std::thread::yield_now();
                continue;
            }
            last_seen = last;
            let id = format!("{}-{last}", boot(1));
            resumed.push((last, hub.subscribe(all(), Some(&id))));
            live.push(hub.subscribe(all(), None));
        }
    });
    assert!(!resumed.is_empty());
    for (last, mut sub) in resumed {
        let got = seqs(&ready(&mut sub));
        let want: Vec<u64> = (last + 1..=EVENTS).collect();
        assert!(
            got == want,
            "resumed after {last}: {} events from {:?}",
            got.len(),
            got.first()
        );
    }
    for mut sub in live {
        let got = seqs(&ready(&mut sub));
        let Some(&first) = got.first() else {
            continue;
        };
        let want: Vec<u64> = (first..=EVENTS).collect();
        assert!(got == want, "live from {first}: {} events", got.len());
    }
}

// ---- sources ----------------------------------------------------------------------------

/// Lets every spawned source run until it waits again (time is paused: the sleep only ends
/// once nothing else can run).
async fn settle() {
    tokio::time::sleep(Duration::from_millis(10)).await;
}

/// `(kind, data)` of every event ready now; a resync fails the test.
fn events(sub: &mut Subscription) -> Vec<(&'static str, Value)> {
    ready(sub)
        .into_iter()
        .map(|i| match i {
            Item::Event(e) => (e.kind, e.data.clone()),
            Item::Resync => panic!("unexpected resync"),
        })
        .collect()
}

/// An instant as events carry it: RFC 3339, like the REST API.
fn rfc3339(ms: i64) -> String {
    TimestampMs(ms).to_rfc3339()
}

fn mon(n: u128) -> MonitorId {
    MonitorId::from_uuid(Uuid::from_u128(n))
}

fn node(n: u128) -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(n))
}

fn inc(n: u128) -> IncidentId {
    IncidentId::from_uuid(Uuid::from_u128(n))
}

fn watched(
    state: HealthState,
    reason: Option<HealthReason>,
    counted: u16,
    failing: u16,
) -> WatchedHealth {
    WatchedHealth {
        name: "db".into(),
        monitor_type: MonitorType::Tcp,
        revision_id: RevisionId::from_uuid(Uuid::from_u128(500)),
        health: MonitorHealth {
            state,
            reason,
            counted,
            failing,
            probes: Vec::new(),
            last_run: None,
        },
        operational_since_ms: None,
        down_since_ms: None,
    }
}

/// The same health with per-probe detail and run starts that differ every tick.
fn with_detail(mut w: WatchedHealth, at_ms: i64) -> WatchedHealth {
    w.health.probes = vec![ProbeAssessment {
        node_id: node(1),
        region: "eu".into(),
        verdict: ProbeVerdict::Up,
        observed_at_ms: at_ms,
        latency_ms: Some(u32::try_from(at_ms % 97).unwrap()),
        message: format!("connected at {at_ms}"),
        excluded: None,
    }];
    w.operational_since_ms = Some(at_ms);
    w
}

fn snapshot(at_ms: i64, monitors: Vec<(u128, WatchedHealth)>) -> Arc<HealthSnapshot> {
    Arc::new(HealthSnapshot {
        at_ms,
        monitors: monitors.into_iter().map(|(n, w)| (mon(n), w)).collect(),
    })
}

struct FakeMesh(Mutex<MeshView>);

impl MeshViewProvider for FakeMesh {
    fn mesh_view(&self) -> MeshView {
        self.0.lock().unwrap().clone()
    }
}

fn peer(n: u128, liveness: Liveness, since_change_ms: u64) -> PeerView {
    PeerView {
        node_id: node(n),
        name: format!("node-{n}"),
        region: "eu".into(),
        liveness,
        since_change_ms: Some(since_change_ms),
        skew_estimate_ms: Some(3),
        ready: Some(true),
        app_version: "0.1.0".into(),
        schema_version: 1,
    }
}

fn mesh_view(isolated: bool, peers: Vec<PeerView>) -> MeshView {
    MeshView {
        local_node: node(100),
        local_isolated: isolated,
        peers,
        transport: None,
    }
}

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

fn incidents() -> (Arc<MemoryStore>, Arc<TestClock>, Arc<IncidentProjection>) {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(TestClock(AtomicI64::new(T0)));
    let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
    (store, clock, projection)
}

fn identity(n: u128, kind: IncidentKind, monitor: Option<u128>) -> IncidentIdentity {
    IncidentIdentity {
        incident_id: inc(n),
        kind,
        monitor_id: monitor.map(mon),
        opened_at: TimestampMs(T0),
        created_by_node: node(9),
        created_by: PrincipalId::system(),
        created_op: None,
    }
}

fn event(event_n: u128, incident: u128, at: i64, change: IncidentChange) -> IncidentEvent {
    IncidentEvent {
        event_id: IncidentEventId::from_uuid(Uuid::from_u128(event_n)),
        incident_id: inc(incident),
        clock: RevisionClock(at),
        change,
        author: Author {
            node_id: node(9),
            principal: PrincipalId::system(),
        },
        created_at: TimestampMs(at),
    }
}

fn detected() -> IncidentChange {
    IncidentChange::Detected(Detected {
        state: "down".into(),
        reason: "rule_met".into(),
    })
}

async fn write(store: &MemoryStore, writes: Vec<AlertingWrite>) {
    store.apply_alerting(&writes).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn sources_emit_only_changes() {
    let hub = Arc::new(EventHub::new(boot(1), 256, 256));
    let mut health_events = hub.subscribe(topics(&[Topic::Health]), None);
    let mut incident_events = hub.subscribe(topics(&[Topic::Incidents]), None);
    let mut mesh_events = hub.subscribe(topics(&[Topic::Mesh]), None);
    let cancel = CancellationToken::new();

    // Health: the watcher's empty start says nothing; then each monitor once, until its
    // state, reason, counted or failing changes, or it goes away.
    let (health, watcher) = watch::channel(Arc::new(HealthSnapshot::default()));
    let health_task = tokio::spawn(health_source(watcher, hub.clone(), cancel.clone()));
    settle().await;
    assert!(events(&mut health_events).is_empty());
    health.send_replace(snapshot(
        T0,
        vec![
            (
                1,
                with_detail(watched(HealthState::Operational, None, 2, 0), T0),
            ),
            (
                2,
                watched(HealthState::Unknown, Some(HealthReason::Stale), 0, 0),
            ),
        ],
    ));
    settle().await;
    assert_eq!(
        events(&mut health_events),
        vec![
            (
                "monitor.health",
                json!({ "monitor_id": mon(1), "name": "db", "state": "operational",
                        "counted": 2, "failing": 0, "at": rfc3339(T0) })
            ),
            (
                "monitor.health",
                json!({ "monitor_id": mon(2), "name": "db", "state": "unknown",
                        "reason": "stale", "counted": 0, "failing": 0, "at": rfc3339(T0) })
            ),
        ]
    );
    // Another tick: new probe detail and timestamps, the same summary.
    health.send_replace(snapshot(
        T0 + 2000,
        vec![
            (
                1,
                with_detail(watched(HealthState::Operational, None, 2, 0), T0 + 2000),
            ),
            (
                2,
                watched(HealthState::Unknown, Some(HealthReason::Stale), 0, 0),
            ),
        ],
    ));
    settle().await;
    assert!(events(&mut health_events).is_empty());
    health.send_replace(snapshot(
        T0 + 4000,
        vec![(1, watched(HealthState::Operational, None, 3, 0))],
    ));
    settle().await;
    assert_eq!(
        events(&mut health_events),
        vec![
            (
                "monitor.health",
                json!({ "monitor_id": mon(1), "name": "db", "state": "operational",
                        "counted": 3, "failing": 0, "at": rfc3339(T0 + 4000) })
            ),
            (
                "monitor.removed",
                json!({ "monitor_id": mon(2), "at": rfc3339(T0 + 4000) })
            ),
        ]
    );

    // Incidents: an event once, however often its row is read again (from the first load on).
    let (store, clock, projection) = incidents();
    let incident_task = tokio::spawn(incident_source(
        projection.clone(),
        hub.clone(),
        cancel.clone(),
    ));
    projection.refresh().await.unwrap();
    let opened = identity(1, IncidentKind::Auto, Some(1));
    let first = event(1, 1, T0, detected());
    write(
        &store,
        vec![
            AlertingWrite::InsertIncident(opened.clone()),
            AlertingWrite::InsertIncidentEvent(first.clone()),
        ],
    )
    .await;
    projection.observe(Some(opened.clone()), vec![first.clone()]);
    settle().await;
    assert_eq!(
        events(&mut incident_events),
        vec![(
            "incident.changed",
            json!({ "incident_id": inc(1), "kind": "auto", "monitor_id": mon(1),
                    "lifecycle": "provisional", "new_event_kinds": ["detected"] })
        )]
    );
    projection.observe(Some(opened), vec![first]);
    clock.0.fetch_add(5 * MIN, Ordering::SeqCst);
    projection.refresh().await.unwrap(); // a full reload: reads both rows again
    clock.0.fetch_add(MIN, Ordering::SeqCst);
    projection.refresh().await.unwrap(); // incremental: the overlap reads the event again
    settle().await;
    assert!(events(&mut incident_events).is_empty());
    write(
        &store,
        vec![AlertingWrite::InsertIncidentEvent(event(
            2,
            1,
            T0 + MIN,
            IncidentChange::Confirmed,
        ))],
    )
    .await;
    projection.refresh().await.unwrap();
    settle().await;
    assert_eq!(
        events(&mut incident_events),
        vec![(
            "incident.changed",
            json!({ "incident_id": inc(1), "kind": "auto", "monitor_id": mon(1),
                    "lifecycle": "open", "new_event_kinds": ["confirmed"] })
        )]
    );

    // Mesh: each peer once, until its liveness changes or it leaves the view; the local node
    // when it becomes isolated.
    let mesh = Arc::new(FakeMesh(Mutex::new(mesh_view(
        false,
        vec![peer(1, Liveness::Alive, 10), peer(2, Liveness::Suspect, 20)],
    ))));
    let mesh_task = tokio::spawn(mesh_source(
        mesh.clone(),
        Duration::from_secs(1),
        hub.clone(),
        cancel.clone(),
    ));
    settle().await;
    assert_eq!(
        events(&mut mesh_events),
        vec![
            (
                "mesh.member",
                json!({ "id": node(1), "name": "node-1", "region": "eu",
                        "liveness": "alive", "previous": null })
            ),
            (
                "mesh.member",
                json!({ "id": node(2), "name": "node-2", "region": "eu",
                        "liveness": "suspect", "previous": null })
            ),
        ]
    );
    *mesh.0.lock().unwrap() = mesh_view(
        false,
        vec![
            peer(1, Liveness::Alive, 1010),
            peer(2, Liveness::Suspect, 1020),
        ],
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(events(&mut mesh_events).is_empty());
    *mesh.0.lock().unwrap() = mesh_view(true, vec![peer(2, Liveness::Down, 0)]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(
        events(&mut mesh_events),
        vec![
            ("mesh.local", json!({ "isolated": true })),
            (
                "mesh.member",
                json!({ "id": node(2), "name": "node-2", "region": "eu",
                        "liveness": "down", "previous": "suspect" })
            ),
            (
                "mesh.member",
                json!({ "id": node(1), "name": "node-1", "region": "eu",
                        "liveness": null, "previous": "alive" })
            ),
        ]
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(events(&mut mesh_events).is_empty());

    // Each source keeps to its topic.
    assert!(events(&mut health_events).is_empty());
    assert!(events(&mut incident_events).is_empty());
    cancel.cancel();
    health_task.await.unwrap();
    incident_task.await.unwrap();
    mesh_task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_renamed_monitor_is_reported_with_its_new_name() {
    let hub = Arc::new(EventHub::new(boot(1), 64, 64));
    let mut sub = hub.subscribe(topics(&[Topic::Health]), None);
    let cancel = CancellationToken::new();
    let (health, watcher) = watch::channel(Arc::new(HealthSnapshot::default()));
    let task = tokio::spawn(health_source(watcher, hub.clone(), cancel.clone()));
    health.send_replace(snapshot(
        T0,
        vec![(1, watched(HealthState::Operational, None, 2, 0))],
    ));
    settle().await;
    assert_eq!(events(&mut sub).len(), 1);
    let mut renamed = watched(HealthState::Operational, None, 2, 0);
    renamed.name = "primary-db".into();
    health.send_replace(snapshot(T0 + 2000, vec![(1, renamed)]));
    settle().await;
    assert_eq!(
        events(&mut sub),
        vec![(
            "monitor.health",
            json!({ "monitor_id": mon(1), "name": "primary-db", "state": "operational",
                    "counted": 2, "failing": 0, "at": rfc3339(T0 + 2000) })
        )]
    );
    cancel.cancel();
    task.await.unwrap();
}

/// `count` monitors, each with `counted` verdicts.
fn many(count: u128, counted: u16) -> Vec<(u128, WatchedHealth)> {
    (1..=count)
        .map(|n| (n, watched(HealthState::Operational, None, counted, 0)))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_snapshot_changing_more_than_128_monitors_is_one_health_reload() {
    assert_eq!(HEALTH_RELOAD_ABOVE, 128, "the documented threshold");
    // Queues as large as the hub's: 128 events fit, a burst for every monitor would not.
    let hub = Arc::new(EventHub::new(boot(1), 1024, 256));
    let mut sub = hub.subscribe(topics(&[Topic::Health]), None);
    let cancel = CancellationToken::new();
    let (health, watcher) = watch::channel(Arc::new(HealthSnapshot::default()));
    let task = tokio::spawn(health_source(watcher, hub.clone(), cancel.clone()));

    // 128 changed monitors: one event each.
    health.send_replace(snapshot(T0, many(128, 2)));
    settle().await;
    let got = events(&mut sub);
    assert_eq!(got.len(), 128);
    assert!(got.iter().all(|(kind, _)| *kind == "monitor.health"));

    // 129 (a node joined: every monitor it probes counts one more verdict): one reload.
    health.send_replace(snapshot(T0 + 2000, many(129, 3)));
    settle().await;
    assert_eq!(events(&mut sub), vec![("health.reload", json!({}))]);
    // What the reload stood for is reported: the same snapshot again says nothing.
    health.send_replace(snapshot(T0 + 4000, many(129, 3)));
    settle().await;
    assert!(events(&mut sub).is_empty());

    // Removals count too: 129 monitors gone is one reload, not 129 `monitor.removed`.
    health.send_replace(snapshot(T0 + 6000, Vec::new()));
    settle().await;
    assert_eq!(events(&mut sub), vec![("health.reload", json!({}))]);
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_incident_source_starts_after_the_first_load() {
    let hub = Arc::new(EventHub::new(boot(1), 64, 64));
    let mut sub = hub.subscribe(topics(&[Topic::Incidents]), None);
    let cancel = CancellationToken::new();
    let (store, _clock, projection) = incidents();
    // History the node finds when it starts.
    write(
        &store,
        vec![
            AlertingWrite::InsertIncident(identity(1, IncidentKind::Auto, Some(1))),
            AlertingWrite::InsertIncidentEvent(event(1, 1, T0, detected())),
        ],
    )
    .await;
    let task = tokio::spawn(incident_source(
        projection.clone(),
        hub.clone(),
        cancel.clone(),
    ));
    settle().await;
    // A change this node makes before the load is held, not announced: it is part of the
    // state every client reads first.
    let opened = IncidentChange::Opened(Opened {
        title: "Database slow".into(),
        impact: Impact::Minor,
        monitors: vec![mon(2)],
        message: None,
    });
    projection.observe(
        Some(identity(2, IncidentKind::Manual, None)),
        vec![event(2, 2, T0, opened)],
    );
    settle().await;
    assert!(events(&mut sub).is_empty(), "nothing before the first load");
    projection.refresh().await.unwrap();
    settle().await;
    assert!(
        events(&mut sub).is_empty(),
        "what the first load reads is not announced"
    );

    // From then on every change is.
    projection.observe(None, vec![event(3, 1, T0 + MIN, IncidentChange::Confirmed)]);
    settle().await;
    let confirmed = (
        "incident.changed",
        json!({ "incident_id": inc(1), "kind": "auto", "monitor_id": mon(1),
                "lifecycle": "open", "new_event_kinds": ["confirmed"] }),
    );
    assert_eq!(events(&mut sub), vec![confirmed.clone()]);

    // A source started once the projection has loaded starts at once.
    let late_hub = Arc::new(EventHub::new(boot(2), 64, 64));
    let mut late = late_hub.subscribe(topics(&[Topic::Incidents]), None);
    let late_task = tokio::spawn(incident_source(
        projection.clone(),
        late_hub.clone(),
        cancel.clone(),
    ));
    settle().await;
    projection.observe(
        None,
        vec![event(4, 2, T0 + MIN, IncidentChange::Acknowledged)],
    );
    settle().await;
    assert_eq!(events(&mut late).len(), 1);
    assert_eq!(events(&mut sub).len(), 1);

    cancel.cancel();
    task.await.unwrap();
    late_task.await.unwrap();

    // A source still waiting for the first load stops when cancelled.
    let (_store, _clock, unloaded) = incidents();
    let stop = CancellationToken::new();
    let waiting = tokio::spawn(incident_source(unloaded, hub.clone(), stop.clone()));
    settle().await;
    stop.cancel();
    waiting.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_incident_note_that_does_not_change_the_fold_is_still_an_event() {
    let hub = Arc::new(EventHub::new(boot(1), 64, 64));
    let mut sub = hub.subscribe(topics(&[Topic::Incidents]), None);
    let cancel = CancellationToken::new();
    let (store, clock, projection) = incidents();
    let task = tokio::spawn(incident_source(
        projection.clone(),
        hub.clone(),
        cancel.clone(),
    ));
    projection.refresh().await.unwrap();
    let opened = IncidentChange::Opened(Opened {
        title: "Database slow".into(),
        impact: Impact::Minor,
        monitors: vec![mon(1)],
        message: None,
    });
    write(
        &store,
        vec![
            AlertingWrite::InsertIncident(identity(1, IncidentKind::Manual, None)),
            AlertingWrite::InsertIncidentEvent(event(1, 1, T0, opened)),
        ],
    )
    .await;
    projection.refresh().await.unwrap();
    settle().await;
    assert_eq!(
        events(&mut sub),
        vec![(
            "incident.changed",
            json!({ "incident_id": inc(1), "kind": "manual", "lifecycle": "open",
                    "new_event_kinds": ["opened"] })
        )]
    );

    // Another node posts a note that keeps the status: the fold stays the same.
    let mut generations = projection.subscribe();
    generations.borrow_and_update();
    let note = IncidentChange::Update(Update {
        status: Progress::Investigating,
        message: "Still looking into it".into(),
        impact: None,
        monitors: None,
    });
    write(
        &store,
        vec![AlertingWrite::InsertIncidentEvent(event(
            2,
            1,
            T0 + MIN,
            note,
        ))],
    )
    .await;
    clock.0.fetch_add(MIN, Ordering::SeqCst);
    projection.refresh().await.unwrap();
    settle().await;
    assert!(
        !generations.has_changed().unwrap(),
        "the note does not change the fold"
    );
    assert_eq!(
        events(&mut sub),
        vec![(
            "incident.changed",
            json!({ "incident_id": inc(1), "kind": "manual", "lifecycle": "open",
                    "new_event_kinds": ["update"] })
        )]
    );
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_lagging_incident_feed_asks_clients_to_reload() {
    let hub = Arc::new(EventHub::new(boot(1), 2048, 2048));
    let mut sub = hub.subscribe(topics(&[Topic::Incidents]), None);
    let cancel = CancellationToken::new();
    let (_store, _clock, projection) = incidents();
    let task = tokio::spawn(incident_source(
        projection.clone(),
        hub.clone(),
        cancel.clone(),
    ));
    projection.refresh().await.unwrap();
    settle().await;
    // More incidents in one go than the feed holds (1024) before the source gets to run.
    for n in 1..=1100u128 {
        projection.observe(
            Some(identity(n, IncidentKind::Auto, Some(n))),
            vec![event(n, n, T0, detected())],
        );
    }
    // The source reads a budget's worth of announcements per turn: let it take several.
    let mut got = Vec::new();
    for _ in 0..50 {
        settle().await;
        got.extend(events(&mut sub));
    }
    assert_eq!(got[0], ("incidents.reload", json!({})));
    assert_eq!(got.len(), 1 + 1024);
    assert!(got[1..].iter().all(|(kind, _)| *kind == "incident.changed"));
    assert_eq!(got.last().unwrap().1["incident_id"], json!(inc(1100)));
    cancel.cancel();
    task.await.unwrap();
}
