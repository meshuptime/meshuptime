#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Monitor health, local history and heartbeats (the monitoring engine's application layer).

use meshuptime_application::{
    AppError, Clock, IdGenerator, MonitorService, MonitoringService, RequestContext,
};
use meshuptime_domain::ids::{MonitorId, NodeId, PrincipalId, RevisionId};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::monitor::{
    CheckSpec, HealthReason, HealthState, MonitorSpec, MonitorType, MonitoringPolicy, Observation,
    ProbeOutcome, ProbeState, ProbeVerdict, RevisionBody, TargetFailure, TcpCheck, logical_id,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{MonitoringState, MonitoringWrite};
use meshuptime_telemetry::TelemetryStore;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;

struct FixedClock(AtomicI64);
impl Clock for FixedClock {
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

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<FixedClock>,
    monitors: Arc<MonitorService>,
    svc: MonitoringService,
    _dir: tempfile::TempDir,
    telemetry: TelemetryStore,
}

async fn fixture(liveness: BTreeMap<NodeId, Liveness>) -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock(AtomicI64::new(T0)));
    let monitors = Arc::new(MonitorService::new(
        store.clone(),
        store.clone(),
        clock.clone(),
        Arc::new(SeqIds::default()),
    ));
    let dir = tempfile::tempdir().unwrap();
    let telemetry = TelemetryStore::open(&dir.path().join("observations.db"))
        .await
        .unwrap();
    let svc = MonitoringService::new(
        monitors.clone(),
        store.clone(),
        Some(telemetry.clone()),
        Arc::new(move || liveness.clone()),
        meshuptime_application::no_maintenance(),
        clock.clone(),
        node(900),
    );
    Fixture {
        store,
        clock,
        monitors,
        svc,
        _dir: dir,
        telemetry,
    }
}

fn ctx() -> RequestContext {
    RequestContext {
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
        node_id: node(900),
        idempotency_key: None,
        method: "POST",
        route: "/api/v1/monitors",
    }
}

fn tcp_spec() -> MonitorSpec {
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

fn verdict(
    monitor: MonitorId,
    revision: RevisionId,
    n: u128,
    v: ProbeVerdict,
    at: i64,
) -> MonitoringWrite {
    MonitoringWrite::PutProbeState(ProbeState {
        monitor_id: monitor,
        node_id: node(n),
        region: "eu".into(),
        revision_id: revision,
        verdict: v,
        observed_at_ms: at,
        consecutive: 2,
        latency_ms: Some(10),
        message: String::new(),
        fingerprint: meshuptime_domain::monitor::probe_fingerprint(&tcp_spec()),
        window_start_ms: 0,
        failures: 0,
        successes: 0,
        errors: 0,
        target: None,
    })
}

#[tokio::test]
async fn health_of_a_monitor_reflects_probe_states() {
    let f = fixture(BTreeMap::new()).await;
    let (view, _) = f.monitors.create(ctx(), tcp_spec()).await.unwrap();
    let id = view.identity.monitor_id;
    let rev = view.head.revision_id;
    let h = f.svc.health(id).await.unwrap();
    assert_eq!(
        (h.health.state, h.health.reason),
        (HealthState::Unknown, Some(HealthReason::NoObservations))
    );
    f.store
        .apply_monitoring(&[
            verdict(id, rev, 1, ProbeVerdict::Up, T0),
            verdict(id, rev, 2, ProbeVerdict::Up, T0),
        ])
        .await
        .unwrap();
    assert_eq!(
        f.svc.health(id).await.unwrap().health.state,
        HealthState::Operational
    );
    f.store
        .apply_monitoring(&[
            verdict(id, rev, 1, ProbeVerdict::Down, T0),
            verdict(id, rev, 2, ProbeVerdict::Down, T0),
        ])
        .await
        .unwrap();
    let down = f.svc.health(id).await.unwrap();
    assert_eq!(
        (down.health.state, down.health.failing),
        (HealthState::Down, 2)
    );
    // Time passes without fresh verdicts: unknown (stale), never operational or down.
    f.clock.0.store(T0 + 60 * 60 * 1000, Ordering::SeqCst);
    assert_eq!(
        f.svc.health(id).await.unwrap().health.reason,
        Some(HealthReason::Stale)
    );
    // The listing agrees.
    let (page, _) = f.svc.health_page(None, 10).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].health.reason, Some(HealthReason::Stale));
    assert!(matches!(
        f.svc.health(MonitorId::from_uuid(Uuid::from_u128(1))).await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn a_partitioned_probe_does_not_make_the_monitor_down() {
    let f = fixture([(node(2), Liveness::Down)].into_iter().collect()).await;
    let (view, _) = f.monitors.create(ctx(), tcp_spec()).await.unwrap();
    let (id, rev) = (view.identity.monitor_id, view.head.revision_id);
    f.store
        .apply_monitoring(&[
            verdict(id, rev, 1, ProbeVerdict::Up, T0),
            verdict(id, rev, 2, ProbeVerdict::Down, T0),
        ])
        .await
        .unwrap();
    let h = f.svc.health(id).await.unwrap();
    assert_eq!(
        (h.health.state, h.health.counted),
        (HealthState::Operational, 1)
    );
}

#[tokio::test]
async fn heartbeat_tokens_are_shown_once_and_pings_count() {
    let f = fixture(BTreeMap::new()).await;
    // contract::spec is a heartbeat monitor (interval 60 s, grace 30 s).
    let (view, _) = f
        .monitors
        .create(ctx(), meshuptime_storage::contract::spec("job"))
        .await
        .unwrap();
    let id = view.identity.monitor_id;
    assert_eq!(
        f.svc.health(id).await.unwrap().health.reason,
        Some(HealthReason::AwaitingFirstPing)
    );
    let first = f.svc.issue_heartbeat_token(id).await.unwrap();
    assert!(first.starts_with("muh_"), "{first}");
    f.svc.ping(&first).await.unwrap();
    assert_eq!(
        f.svc.health(id).await.unwrap().health.state,
        HealthState::Operational
    );
    // Missed: interval + grace passed without a ping.
    f.clock.0.store(T0 + 91_000, Ordering::SeqCst);
    assert_eq!(
        f.svc.health(id).await.unwrap().health.state,
        HealthState::Down
    );
    // Rotating invalidates the old token.
    f.clock.0.store(T0 + 100_000, Ordering::SeqCst);
    let second = f.svc.issue_heartbeat_token(id).await.unwrap();
    assert_ne!(first, second);
    assert!(matches!(f.svc.ping(&first).await, Err(AppError::NotFound)));
    f.svc.ping(&second).await.unwrap();
    assert_eq!(
        f.svc.health(id).await.unwrap().health.state,
        HealthState::Operational
    );
    assert!(matches!(
        f.svc.ping("muh_nonsense").await,
        Err(AppError::NotFound)
    ));
    // Only heartbeat monitors take pings.
    let (tcp, _) = f.monitors.create(ctx(), tcp_spec()).await.unwrap();
    assert!(matches!(
        f.svc.issue_heartbeat_token(tcp.identity.monitor_id).await,
        Err(AppError::NotApplicable(_))
    ));
}

#[tokio::test]
async fn frequent_pings_keep_a_tight_heartbeat_up() {
    let f = fixture(BTreeMap::new()).await;
    let mut spec = meshuptime_storage::contract::spec("tight");
    spec.interval_secs = 10;
    spec.check = CheckSpec::Heartbeat(meshuptime_domain::monitor::HeartbeatCheck { grace_secs: 0 });
    let (view, _) = f.monitors.create(ctx(), spec).await.unwrap();
    let id = view.identity.monitor_id;
    let token = f.svc.issue_heartbeat_token(id).await.unwrap();
    f.svc.ping(&token).await.unwrap();
    f.clock.0.store(T0 + 9_500, Ordering::SeqCst);
    f.svc.ping(&token).await.unwrap();
    // Without the second ping counting, the monitor would be down by now.
    f.clock.0.store(T0 + 10_500, Ordering::SeqCst);
    assert_eq!(
        f.svc.health(id).await.unwrap().health.state,
        HealthState::Operational
    );
    // A deleted monitor's token stops working.
    f.monitors.delete(ctx(), id, None).await.unwrap();
    assert!(matches!(f.svc.ping(&token).await, Err(AppError::NotFound)));
}

#[tokio::test]
async fn observations_and_uptime_are_this_nodes() {
    let f = fixture(BTreeMap::new()).await;
    // A node with local history is one that runs checks.
    assert!(f.svc.runs_checks());
    let (view, _) = f.monitors.create(ctx(), tcp_spec()).await.unwrap();
    let (id, rev) = (view.identity.monitor_id, view.head.revision_id);
    let RevisionBody::Spec { .. } = &view.head.body else {
        panic!()
    };
    for (i, outcome) in [
        ProbeOutcome::Up,
        ProbeOutcome::Down(TargetFailure::Timeout),
        ProbeOutcome::Up,
    ]
    .into_iter()
    .enumerate()
    {
        let window = T0 - 3_600_000 + i64::try_from(i).unwrap() * 60_000;
        f.telemetry
            .record(Observation {
                id: logical_id(id, rev, node(900), window),
                monitor_id: id,
                revision_id: rev,
                window_start_ms: window,
                started_at_ms: window,
                outcome,
                latency_ms: Some(5),
                status: None,
                message: String::new(),
            })
            .await
            .unwrap();
    }
    let observations = f.svc.observations(id, None, 10).await.unwrap();
    assert_eq!(observations.len(), 3);
    assert!(observations[0].window_start_ms > observations[2].window_start_ms);
    let uptime = f.svc.uptime(id, T0 - 86_400_000).await.unwrap();
    assert_eq!((uptime.up, uptime.down), (2, 1));
    assert!(matches!(
        f.svc
            .observations(MonitorId::from_uuid(Uuid::from_u128(1)), None, 10)
            .await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn the_summary_counts_live_monitors_by_type_state_health_and_conflict() {
    let f = fixture(BTreeMap::new()).await;
    let named = |name: &str| MonitorSpec {
        name: name.into(),
        ..tcp_spec()
    };
    let (up, _) = f.monitors.create(ctx(), named("up")).await.unwrap();
    let (down, _) = f.monitors.create(ctx(), named("down")).await.unwrap();
    let off = MonitorSpec {
        enabled: false,
        ..named("off")
    };
    f.monitors.create(ctx(), off).await.unwrap();
    let beat = MonitorSpec {
        check: CheckSpec::Heartbeat(meshuptime_domain::monitor::HeartbeatCheck { grace_secs: 60 }),
        ..named("beat")
    };
    f.monitors.create(ctx(), beat).await.unwrap();
    let (gone, _) = f.monitors.create(ctx(), named("gone")).await.unwrap();
    f.monitors
        .delete(ctx(), gone.identity.monitor_id, None)
        .await
        .unwrap();
    // Two concurrent edits of "up": a conflict.
    for (n, name) in [(1u128, "up-a"), (2, "up-b")] {
        use meshuptime_storage::MonitorRevisionRepository as _;
        let rev = meshuptime_storage::contract::revision(
            up.identity.monitor_id,
            RevisionId::from_uuid(Uuid::from_u128(0xC00 + n)),
            Some(up.head.revision_id),
            up.head.clock.0 + 1,
            meshuptime_storage::contract::spec_body(name),
            None,
        );
        f.store.append(&rev).await.unwrap();
    }
    let (id, rev) = (down.identity.monitor_id, down.head.revision_id);
    f.store
        .apply_monitoring(&[
            verdict(id, rev, 1, ProbeVerdict::Down, T0),
            verdict(id, rev, 2, ProbeVerdict::Down, T0),
        ])
        .await
        .unwrap();

    let s = f.svc.summary().await.unwrap();
    assert_eq!((s.total, s.enabled, s.disabled, s.conflicted), (4, 3, 1, 1));
    // The conflicting edits of "up" are heartbeat specs: its head is one of them.
    assert_eq!(s.by_type.get(&MonitorType::Tcp), Some(&2));
    assert_eq!(s.by_type.get(&MonitorType::Heartbeat), Some(&2));
    assert_eq!(s.by_type.get(&MonitorType::Http), None);
    assert_eq!(s.by_type.get(&MonitorType::Dns), None);
    let h = |state| s.by_health.get(&state).copied().unwrap_or(0);
    // The same assessment the health endpoints serve, counted once per monitor.
    let all = f.svc.all_health().await.unwrap();
    assert_eq!(all.len(), 4);
    for state in [
        HealthState::Operational,
        HealthState::Degraded,
        HealthState::Down,
        HealthState::Unknown,
        HealthState::Maintenance,
        HealthState::Paused,
    ] {
        assert_eq!(
            h(state),
            all.iter().filter(|v| v.health.state == state).count() as u32,
            "{state:?}"
        );
    }
    assert_eq!((h(HealthState::Down), h(HealthState::Paused)), (1, 1));
}
