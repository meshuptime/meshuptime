#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The health watcher: every tick's health of every monitor, and since when each has been
//! operational or down.

use meshuptime_application::{
    Clock, HealthWatcher, IdGenerator, MaintenanceSource, MonitorService, MonitoringService,
    RequestContext,
};
use meshuptime_domain::ids::{MonitorId, NodeId, PrincipalId, RevisionId};
use meshuptime_domain::monitor::{
    CheckSpec, HealthState, MonitorSpec, MonitoringPolicy, ProbeState, ProbeVerdict, TcpCheck,
    probe_fingerprint,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{MonitoringState, MonitoringWrite, StorageError};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Default)]
struct SeqIds(AtomicU64);
impl IdGenerator for SeqIds {
    fn revision_id(&self) -> RevisionId {
        RevisionId::from_uuid(Uuid::from_u128(
            u128::from(self.0.fetch_add(1, Ordering::SeqCst)) + 0x1000,
        ))
    }
    fn monitor_id(&self) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(
            u128::from(self.0.fetch_add(1, Ordering::SeqCst)) + 0x1000,
        ))
    }
}

fn node(n: u128) -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(n))
}

fn spec() -> MonitorSpec {
    MonitorSpec {
        name: "db".into(),
        check: CheckSpec::Tcp(TcpCheck {
            host: "db.example.com".into(),
            port: 5432,
        }),
        interval_secs: 60,
        timeout_ms: 1000,
        enabled: true,
        policy: MonitoringPolicy::AllEligible,
        health: Default::default(),
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<TestClock>,
    covered: Arc<Mutex<BTreeSet<MonitorId>>>,
    monitor: MonitorId,
    revision: RevisionId,
    watcher: Arc<HealthWatcher>,
}

async fn fixture() -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(TestClock(AtomicI64::new(T0)));
    let monitors = Arc::new(MonitorService::new(
        store.clone(),
        store.clone(),
        clock.clone(),
        Arc::new(SeqIds::default()),
    ));
    let covered: Arc<Mutex<BTreeSet<MonitorId>>> = Arc::default();
    let maintenance: MaintenanceSource = {
        let covered = covered.clone();
        Arc::new(move |_| covered.lock().unwrap().clone())
    };
    let monitoring = Arc::new(MonitoringService::new(
        monitors.clone(),
        store.clone(),
        None,
        Arc::new(Default::default),
        maintenance,
        clock.clone(),
        node(900),
    ));
    let ctx = RequestContext {
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
        node_id: node(900),
        idempotency_key: None,
        method: "POST",
        route: "/api/v1/monitors",
    };
    let (view, _) = monitors.create(ctx, spec()).await.unwrap();
    Fixture {
        store,
        clock,
        covered,
        monitor: view.identity.monitor_id,
        revision: view.head.revision_id,
        watcher: Arc::new(HealthWatcher::new(monitoring, Duration::from_secs(2))),
    }
}

impl Fixture {
    async fn verdicts(&self, v: ProbeVerdict) {
        let at = self.clock.0.load(Ordering::SeqCst);
        let writes: Vec<MonitoringWrite> = (1..=2)
            .map(|n| {
                MonitoringWrite::PutProbeState(ProbeState {
                    monitor_id: self.monitor,
                    node_id: node(n),
                    region: "eu".into(),
                    revision_id: self.revision,
                    verdict: v,
                    observed_at_ms: at,
                    consecutive: 2,
                    latency_ms: Some(10),
                    message: String::new(),
                    fingerprint: probe_fingerprint(&spec()),
                    window_start_ms: 0,
                    failures: 0,
                    successes: 0,
                    errors: 0,
                    target: None,
                })
            })
            .collect();
        self.store.apply_monitoring(&writes).await.unwrap();
    }

    fn set_now(&self, offset_ms: i64) {
        self.clock.0.store(T0 + offset_ms, Ordering::SeqCst);
    }

    async fn watched(&self) -> (HealthState, Option<i64>) {
        self.watcher.tick().await.unwrap();
        let snapshot = self.watcher.subscribe().borrow().clone();
        let w = &snapshot.monitors[&self.monitor];
        assert_eq!(snapshot.at_ms, self.clock.0.load(Ordering::SeqCst));
        (w.health.state, w.operational_since_ms)
    }
}

#[tokio::test]
async fn watcher_tracks_operational_since_and_maintenance() {
    let f = fixture().await;
    f.verdicts(ProbeVerdict::Up).await;
    assert_eq!(f.watched().await, (HealthState::Operational, Some(T0)));
    // Kept while it stays operational.
    f.set_now(10_000);
    assert_eq!(f.watched().await, (HealthState::Operational, Some(T0)));
    // Cleared by an outage, and the clock restarts when it recovers.
    f.set_now(20_000);
    f.verdicts(ProbeVerdict::Down).await;
    assert_eq!(f.watched().await, (HealthState::Down, None));
    f.set_now(30_000);
    f.verdicts(ProbeVerdict::Up).await;
    assert_eq!(
        f.watched().await,
        (HealthState::Operational, Some(T0 + 30_000))
    );
    // A maintenance window covering the monitor: maintenance, and not operational.
    f.covered.lock().unwrap().insert(f.monitor);
    f.set_now(40_000);
    assert_eq!(f.watched().await, (HealthState::Maintenance, None));
    f.covered.lock().unwrap().clear();
    f.set_now(50_000);
    assert_eq!(
        f.watched().await,
        (HealthState::Operational, Some(T0 + 50_000))
    );
    // Unknown (verdicts gone stale) clears it too.
    f.set_now(10 * 60_000);
    assert_eq!(f.watched().await, (HealthState::Unknown, None));
}

#[tokio::test]
async fn watcher_tracks_down_since_through_failed_ticks() {
    let f = fixture().await;
    // One tick's state, since when it has been down, and since when operational.
    let down_since = || async {
        f.watcher.tick().await.unwrap();
        let snapshot = f.watcher.subscribe().borrow().clone();
        let w = &snapshot.monitors[&f.monitor];
        (w.health.state, w.down_since_ms, w.operational_since_ms)
    };
    f.verdicts(ProbeVerdict::Up).await;
    assert_eq!(
        down_since().await,
        (HealthState::Operational, None, Some(T0))
    );
    // Set when the monitor goes down, and kept while it stays down.
    f.set_now(10_000);
    f.verdicts(ProbeVerdict::Down).await;
    assert_eq!(
        down_since().await,
        (HealthState::Down, Some(T0 + 10_000), None)
    );
    f.set_now(20_000);
    f.verdicts(ProbeVerdict::Down).await;
    assert_eq!(
        down_since().await,
        (HealthState::Down, Some(T0 + 10_000), None)
    );
    // A failed tick publishes nothing and forgets nothing.
    f.set_now(25_000);
    f.store
        .set_failure(Some(StorageError::Unavailable("test".into())));
    assert!(f.watcher.tick().await.is_err());
    f.store.set_failure(None);
    f.set_now(30_000);
    f.verdicts(ProbeVerdict::Down).await;
    assert_eq!(
        down_since().await,
        (HealthState::Down, Some(T0 + 10_000), None)
    );
    // Any other state clears it: missing data does not count as down.
    f.set_now(10 * 60_000);
    assert_eq!(down_since().await, (HealthState::Unknown, None, None));
    f.set_now(10 * 60_000 + 2_000);
    f.verdicts(ProbeVerdict::Down).await;
    assert_eq!(
        down_since().await,
        (HealthState::Down, Some(T0 + 10 * 60_000 + 2_000), None)
    );
    f.verdicts(ProbeVerdict::Up).await;
    assert_eq!(
        down_since().await,
        (
            HealthState::Operational,
            None,
            Some(T0 + 10 * 60_000 + 2_000)
        )
    );
}

#[tokio::test(start_paused = true)]
async fn the_watcher_publishes_every_tick_until_cancelled() {
    let f = fixture().await;
    f.verdicts(ProbeVerdict::Up).await;
    let mut rx = f.watcher.subscribe();
    assert_eq!(
        rx.borrow().at_ms,
        0,
        "nothing published before the first tick"
    );
    let cancel = CancellationToken::new();
    let task = tokio::spawn(f.watcher.clone().run(cancel.clone()));
    rx.changed().await.unwrap();
    assert_eq!(rx.borrow_and_update().monitors.len(), 1);
    f.set_now(2_000);
    tokio::time::advance(Duration::from_secs(2)).await;
    rx.changed().await.unwrap();
    assert_eq!(rx.borrow().at_ms, T0 + 2_000);
    cancel.cancel();
    task.await.unwrap();
}

/// A tick that cannot read health is counted (`meshuptime_alerting_errors_total{task="watcher"}`)
/// and the loop carries on.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn failed_ticks_are_counted_and_the_watcher_carries_on() {
    let (recorder, metrics) = meshuptime_observability::build_recorder();
    let _local = ::metrics::set_default_local_recorder(&recorder);
    let f = fixture().await;
    f.store
        .set_failure(Some(StorageError::Unavailable("test".into())));
    let cancel = CancellationToken::new();
    let task = tokio::spawn(f.watcher.clone().run(cancel.clone()));
    // Ticks at 0 s and 2 s fail.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let failed = metrics
        .render()
        .lines()
        .find(|l| l.starts_with("meshuptime_alerting_errors_total{task=\"watcher\"}"))
        .map(|l| l.rsplit(' ').next().unwrap().to_string());
    assert_eq!(failed.as_deref(), Some("2"), "{}", metrics.render());
    f.store.set_failure(None);
    let rx = f.watcher.subscribe();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(rx.has_changed().unwrap(), "the next tick publishes");
    cancel.cancel();
    task.await.unwrap();
}
