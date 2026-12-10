#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The mesh runtime over the in-memory store, on tokio's paused clock.

use counting::CountingNodes;
use meshuptime_application::{Clock, MeshViewProvider};
use meshuptime_domain::ids::{ActorId, BootId, NodeId};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::WarmupState;
use meshuptime_domain::node::{NodeHeartbeat, NodeRunState};
use meshuptime_domain::time::TimestampMs;
use meshuptime_mesh::{
    MeshDeps, MeshHandle, MeshRuntime, MeshSettings, ProbeIntervals, load_or_create_identity,
};
use meshuptime_storage::NodeRepository;
use meshuptime_storage::contract::{node_id, registration};
use meshuptime_storage::memory::MemoryStore;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Wall-clock time that follows tokio's (paused) clock.
struct TokioClock {
    base_ms: i64,
    start: tokio::time::Instant,
}

thread_local! {
    /// One wall-clock origin per test (each test runs on its own thread), so a runtime
    /// restarted within a test sees time continue, as a real restart would.
    static ORIGIN: std::cell::Cell<Option<tokio::time::Instant>> = const { std::cell::Cell::new(None) };
}

impl TokioClock {
    fn new() -> Self {
        let start = ORIGIN.with(|o| *o.get().get_or_insert_with(tokio::time::Instant::now));
        ORIGIN.with(|o| o.set(Some(start)));
        TokioClock {
            base_ms: 1_700_000_000_000,
            start,
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.base_ms + i64::try_from(self.start.elapsed().as_millis()).unwrap())
    }
}

/// Counts registration writes and applied heartbeats; everything else goes straight to the
/// memory store.
mod counting {
    use meshuptime_domain::ids::NodeId;
    use meshuptime_domain::node::{NodeHeartbeat, NodeRegistration};
    use meshuptime_storage::memory::MemoryStore;
    use meshuptime_storage::{Loaded, NodeRepository, StorageError, WriteReceipt};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub struct CountingNodes {
        pub inner: Arc<MemoryStore>,
        pub registrations_written: AtomicUsize,
        pub beats_applied: AtomicUsize,
    }

    #[meshuptime_storage::async_trait]
    impl NodeRepository for CountingNodes {
        async fn upsert_registration(
            &self,
            r: &NodeRegistration,
        ) -> Result<WriteReceipt, StorageError> {
            let receipt = self.inner.upsert_registration(r).await?;
            self.registrations_written.fetch_add(1, Ordering::SeqCst);
            Ok(receipt)
        }
        async fn write_heartbeat(&self, h: &NodeHeartbeat) -> Result<WriteReceipt, StorageError> {
            let receipt = self.inner.write_heartbeat(h).await?;
            if receipt.applied {
                self.beats_applied.fetch_add(1, Ordering::SeqCst);
            }
            Ok(receipt)
        }
        async fn registrations(&self) -> Result<Vec<Loaded<NodeRegistration>>, StorageError> {
            self.inner.registrations().await
        }
        async fn registration(
            &self,
            id: NodeId,
        ) -> Result<Option<Loaded<NodeRegistration>>, StorageError> {
            self.inner.registration(id).await
        }
        async fn heartbeats(&self) -> Result<Vec<Loaded<NodeHeartbeat>>, StorageError> {
            self.inner.heartbeats().await
        }
        async fn count_nodes(&self) -> Result<u64, StorageError> {
            self.inner.count_nodes().await
        }
    }

    impl CountingNodes {
        pub fn writes(&self) -> usize {
            self.registrations_written.load(Ordering::SeqCst)
        }

        pub fn beats(&self) -> usize {
            self.beats_applied.load(Ordering::SeqCst)
        }
    }
}

struct Rig {
    store: Arc<MemoryStore>,
    nodes: Arc<CountingNodes>,
    handle: MeshHandle,
    cancel: CancellationToken,
}

fn start(dir: &Path, store: Arc<MemoryStore>, mesh_mode: bool) -> Rig {
    start_with_warmup(dir, store, mesh_mode, false)
}

fn start_with_warmup(
    dir: &Path,
    store: Arc<MemoryStore>,
    mesh_mode: bool,
    require_verified_warmup: bool,
) -> Rig {
    let clock = Arc::new(TokioClock::new());
    let identity = load_or_create_identity(dir, Some(node_id(1)), clock.as_ref()).unwrap();
    let nodes = Arc::new(CountingNodes {
        inner: store.clone(),
        registrations_written: Default::default(),
        beats_applied: Default::default(),
    });
    let deps = MeshDeps {
        nodes: nodes.clone(),
        health: store.clone(),
        monitors: store.clone(),
        revisions: store.clone(),
        clock,
    };
    let settings = MeshSettings {
        identity,
        data_dir: dir.to_path_buf(),
        registration: registration(1, "self"),
        mesh_mode,
        heartbeat_interval: Duration::from_secs(5),
        suspect_after: 3,
        down_after: 6,
        registration_refresh_every: 12,
        warmup_timeout: Duration::from_secs(120),
        require_verified_warmup,
        probes: ProbeIntervals::default(),
    };
    let cancel = CancellationToken::new();
    let handle = MeshRuntime::start(deps, settings, cancel.clone());
    Rig {
        store,
        nodes,
        handle,
        cancel,
    }
}

#[tokio::test(start_paused = true)]
async fn an_unverified_replica_cannot_escape_warmup_by_waiting_or_restarting() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    for _ in 0..2 {
        let rig = start_with_warmup(dir.path(), store.clone(), true, true);
        tokio::time::sleep(Duration::from_secs(150)).await;
        assert_eq!(rig.handle.readiness().warmup, WarmupState::Waiting);
        assert!(!rig.handle.readiness().ready);
        rig.handle.shutdown().await;
    }
    let rig = start_with_warmup(dir.path(), store.clone(), true, true);
    store
        .upsert_registration(&registration(2, "peer"))
        .await
        .unwrap();
    for seq in 1..=8 {
        store
            .write_heartbeat(&peer_beat(seq, NodeRunState::Running))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert_eq!(rig.handle.readiness().warmup, WarmupState::Complete);
    rig.handle.shutdown().await;
    let again = start_with_warmup(dir.path(), store, true, true);
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(again.handle.readiness().warmup, WarmupState::NotRequired);
    assert!(again.handle.readiness().ready);
    again.handle.shutdown().await;
    // The same node files alongside a different database's receipt cannot release readiness.
    std::fs::write(
        dir.path().join("verified-sync.actor"),
        "00000000000000000000000000000002",
    )
    .unwrap();
    let replaced = start_with_warmup(dir.path(), Arc::new(MemoryStore::new()), true, true);
    tokio::time::sleep(Duration::from_secs(150)).await;
    assert_eq!(replaced.handle.readiness().warmup, WarmupState::Waiting);
    assert!(!replaced.handle.readiness().ready);
    replaced.handle.shutdown().await;
}

async fn own_heartbeat(store: &MemoryStore) -> Option<NodeHeartbeat> {
    store
        .heartbeats()
        .await
        .unwrap()
        .into_iter()
        .filter_map(Result::ok)
        .find(|h| h.node_id == node_id(1))
}

async fn seq(store: &MemoryStore) -> u64 {
    own_heartbeat(store).await.map_or(0, |h| h.seq)
}

/// Sleep (virtual time) in small steps until `n` heartbeats have been applied.
async fn until_beats(nodes: &CountingNodes, n: usize) {
    for _ in 0..10_000 {
        if nodes.beats() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never reached {n} heartbeats");
}

#[tokio::test(start_paused = true)]
async fn heartbeats_written_every_interval_with_jitter_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let rig = start(dir.path(), Arc::new(MemoryStore::new()), false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(rig.nodes.beats(), 1, "the first beat is immediate");
    let first = seq(&rig.store).await;
    assert!(
        first >= 1_700_000_000_000,
        "seq follows the wall clock (ms), so it grows across boots: {first}"
    );
    let mut last = (first, tokio::time::Instant::now());
    let mut gaps = Vec::new();
    while gaps.len() < 20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let s = seq(&rig.store).await;
        if s != last.0 {
            assert!(s > last.0, "seq only grows");
            gaps.push(last.1.elapsed());
            last = (s, tokio::time::Instant::now());
        }
    }
    assert_eq!(rig.nodes.beats(), 21, "one beat at a time");
    for g in &gaps {
        assert!(
            *g >= Duration::from_millis(4_450) && *g <= Duration::from_millis(5_550),
            "gap {g:?} outside 5 s ±10%"
        );
    }
    assert!(
        gaps.iter().any(|g| *g != gaps[0]),
        "jittered, not fixed: {gaps:?}"
    );
    assert!(rig.handle.readiness().ready);
    rig.cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn registration_rewritten_every_12_beats() {
    let dir = tempfile::tempdir().unwrap();
    let rig = start(dir.path(), Arc::new(MemoryStore::new()), false);
    until_beats(&rig.nodes, 1).await;
    // The first write, then again once the Corrosion actor id is known.
    assert_eq!(rig.nodes.writes(), 2);
    let own = rig
        .store
        .registration(node_id(1))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        own.corrosion_actor_id.map(|a| a.as_str().to_string()),
        Some("0".repeat(31) + "1")
    );
    until_beats(&rig.nodes, 12).await;
    assert_eq!(rig.nodes.writes(), 2);
    until_beats(&rig.nodes, 13).await;
    assert_eq!(rig.nodes.writes(), 3);
    until_beats(&rig.nodes, 24).await;
    assert_eq!(rig.nodes.writes(), 3);
    until_beats(&rig.nodes, 25).await;
    assert_eq!(rig.nodes.writes(), 4);
    rig.cancel.cancel();
}

fn own_beat_at(seq: u64) -> NodeHeartbeat {
    NodeHeartbeat {
        node_id: node_id(1),
        boot_id: BootId::from_uuid(Uuid::from_u128(1)),
        seq,
        sent_at: TimestampMs(1_699_000_000_000),
        state: NodeRunState::Running,
        ready: true,
    }
}

#[tokio::test(start_paused = true)]
async fn startup_continues_past_the_stored_seq() {
    // The stored row is ahead of this node's clock (written before the clock stepped back):
    // the first beat of the new boot must still land.
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    let ahead = 1_800_000_000_000;
    store.write_heartbeat(&own_beat_at(ahead)).await.unwrap();
    let rig = start(dir.path(), store, false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(rig.nodes.beats(), 1);
    assert!(seq(&rig.store).await > ahead);
    rig.cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn suppressed_heartbeat_is_not_counted_and_recovers() {
    // While something keeps storing a newer heartbeat for this node id (an old row arriving
    // from a previous actor, or a clone), this node's beats are not applied: they must not
    // count as successful writes, and the node must continue past the stored seq afterwards.
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    let rig = start(dir.path(), store.clone(), false);
    until_beats(&rig.nodes, 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(rig.handle.readiness().ready);
    let mut ahead = 1_800_000_000_000;
    for _ in 0..20 {
        ahead += 10_000;
        store.write_heartbeat(&own_beat_at(ahead)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(
        rig.nodes.beats(),
        1,
        "no beat landed while a newer row kept appearing"
    );
    let r = rig.handle.readiness();
    assert!(
        !r.local_write_ok && !r.ready,
        "suppressed heartbeats are not successful writes"
    );
    until_beats(&rig.nodes, 2).await;
    assert!(
        seq(&rig.store).await > ahead,
        "continued past the stored seq"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(rig.handle.readiness().ready);
    rig.cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn stopping_heartbeat_written_on_shutdown_before_return() {
    let dir = tempfile::tempdir().unwrap();
    let rig = start(dir.path(), Arc::new(MemoryStore::new()), false);
    until_beats(&rig.nodes, 3).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(rig.handle.readiness().ready);
    let before = seq(&rig.store).await;
    rig.handle.shutdown().await;
    let hb = own_heartbeat(&rig.store).await.unwrap();
    assert_eq!((hb.state, hb.ready), (NodeRunState::Stopping, false));
    assert!(
        hb.seq > before,
        "the stopping beat is newer than the last running one"
    );
    let readiness = rig.handle.readiness();
    assert!(readiness.shutting_down && !readiness.ready);
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(
        own_heartbeat(&rig.store).await.unwrap(),
        hb,
        "no heartbeats after shutdown"
    );
    rig.handle.shutdown().await; // idempotent
}

fn peer_beat(seq: u64, state: NodeRunState) -> NodeHeartbeat {
    NodeHeartbeat {
        node_id: node_id(2),
        boot_id: BootId::from_uuid(Uuid::from_u128(22)),
        seq,
        sent_at: TimestampMs(1_700_000_000_000),
        state,
        ready: true,
    }
}

#[tokio::test(start_paused = true)]
async fn fresh_actor_triggers_warmup() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    let rig = start(dir.path(), store.clone(), true);
    tokio::time::sleep(Duration::from_secs(10)).await;
    let r = rig.handle.readiness();
    assert!(r.local_read_ok && r.local_write_ok && r.schema_ok);
    assert_eq!(
        (r.warmup, r.ready),
        (WarmupState::Waiting, false),
        "fresh database in mesh mode waits for sync"
    );

    // A peer appears and keeps beating; counts are stable.
    store
        .upsert_registration(&registration(2, "peer"))
        .await
        .unwrap();
    for s in 1..=6 {
        store
            .write_heartbeat(&peer_beat(s, NodeRunState::Running))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let r = rig.handle.readiness();
    assert_eq!((r.warmup, r.ready), (WarmupState::Complete, true));
    assert!(rig.handle.can_provision_bootstrap(None));
    assert!(rig.handle.warmup_ended());
    rig.handle.shutdown().await;

    // The same data directory and database: the actor is unchanged, so no warm-up.
    let again = start(dir.path(), store, true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let r = again.handle.readiness();
    assert_eq!((r.warmup, r.ready), (WarmupState::NotRequired, true));
    again.cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn warmup_times_out_without_peers() {
    let dir = tempfile::tempdir().unwrap();
    let rig = start(dir.path(), Arc::new(MemoryStore::new()), true);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(!rig.handle.readiness().ready);
    tokio::time::sleep(Duration::from_secs(65)).await;
    let r = rig.handle.readiness();
    assert_eq!(
        (r.warmup, r.ready),
        (WarmupState::TimedOut, true),
        "serves, flagged unverified"
    );
    rig.cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn synced_with_peer_after_warmup_or_a_later_sync() {
    // Standalone: no sync to wait for.
    let dir = tempfile::tempdir().unwrap();
    let alone = start(dir.path(), Arc::new(MemoryStore::new()), false);
    assert!(alone.handle.can_provision_bootstrap(None));
    assert!(alone.handle.warmup_ended());
    alone.cancel.cancel();

    // Mesh mode, fresh database: not before the first write, nor while waiting, nor after
    // timing out with no peer. Warm-up itself has ended once it timed out.
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    let rig = start(dir.path(), store.clone(), true);
    assert!(!rig.handle.can_provision_bootstrap(None), "undecided");
    assert!(!rig.handle.warmup_ended(), "undecided");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(rig.handle.readiness().warmup, WarmupState::Waiting);
    assert!(!rig.handle.can_provision_bootstrap(None), "waiting");
    assert!(!rig.handle.warmup_ended(), "waiting");
    assert!(!rig.handle.readiness().ready);
    tokio::time::sleep(Duration::from_secs(115)).await;
    assert_eq!(rig.handle.readiness().warmup, WarmupState::TimedOut);
    assert!(
        !rig.handle.can_provision_bootstrap(None),
        "timed out, no peer seen"
    );
    assert!(rig.handle.warmup_ended(), "timed out");
    assert!(rig.handle.readiness().ready, "ready as warm-up ends");
    // A peer shows up later and beats: the warm-up stays timed out, but the sync it waited
    // for is now observed.
    store
        .upsert_registration(&registration(2, "peer"))
        .await
        .unwrap();
    for s in 1..=3 {
        store
            .write_heartbeat(&peer_beat(s, NodeRunState::Running))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert_eq!(rig.handle.readiness().warmup, WarmupState::TimedOut);
    assert!(
        rig.handle.can_provision_bootstrap(None),
        "synced after the timeout"
    );
    rig.handle.shutdown().await;

    // The same database again: nothing to wait for.
    let again = start(dir.path(), store, true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(again.handle.readiness().warmup, WarmupState::NotRequired);
    let original = ActorId::parse(&format!("{:032x}", 1)).unwrap();
    assert!(again.handle.can_provision_bootstrap(Some(&original)));
    let replaced = ActorId::parse(&format!("{:032x}", 9)).unwrap();
    assert!(!again.handle.can_provision_bootstrap(Some(&replaced)));
    assert!(again.handle.warmup_ended());
    again.cancel.cancel();
}

fn peer_liveness(handle: &MeshHandle, id: NodeId) -> Option<Liveness> {
    handle
        .mesh_view()
        .peers
        .iter()
        .find(|p| p.node_id == id)
        .map(|p| p.liveness)
}

#[tokio::test(start_paused = true)]
async fn membership_view_reflects_liveness() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    let rig = start(dir.path(), store.clone(), false);
    store
        .upsert_registration(&registration(2, "peer"))
        .await
        .unwrap();
    for s in 1..=4 {
        store
            .write_heartbeat(&peer_beat(s, NodeRunState::Running))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    assert_eq!(
        peer_liveness(&rig.handle, node_id(2)),
        Some(Liveness::Alive)
    );
    let view = rig.handle.mesh_view();
    assert_eq!(view.local_node, node_id(1));
    assert!(
        view.peers.iter().all(|p| p.node_id != node_id(1)),
        "the local node is not its own peer"
    );
    let peer = view.peers.iter().find(|p| p.node_id == node_id(2)).unwrap();
    assert_eq!((peer.name.as_str(), peer.ready), ("peer", Some(true)));

    // The peer goes silent: suspect after 3 intervals, down after 6; this node stays ready.
    tokio::time::sleep(Duration::from_secs(16)).await;
    assert_eq!(
        peer_liveness(&rig.handle, node_id(2)),
        Some(Liveness::Suspect)
    );
    tokio::time::sleep(Duration::from_secs(16)).await;
    assert_eq!(peer_liveness(&rig.handle, node_id(2)), Some(Liveness::Down));
    assert!(
        rig.handle.readiness().ready,
        "peers being down does not make this node unready"
    );

    // It comes back, then leaves gracefully.
    store
        .write_heartbeat(&peer_beat(5, NodeRunState::Running))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(
        peer_liveness(&rig.handle, node_id(2)),
        Some(Liveness::Alive)
    );
    store
        .write_heartbeat(&peer_beat(6, NodeRunState::Stopping))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(peer_liveness(&rig.handle, node_id(2)), Some(Liveness::Left));
    rig.cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn storage_outage_unreadies_and_isolates_then_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    let rig = start(dir.path(), store.clone(), false);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(rig.handle.readiness().ready);
    store.set_failure(Some(meshuptime_storage::StorageError::Unavailable(
        "down".into(),
    )));
    tokio::time::sleep(Duration::from_secs(6)).await;
    let r = rig.handle.readiness();
    assert!(!r.ready && !r.local_read_ok);
    assert!(rig.handle.mesh_view().local_isolated);
    store.set_failure(None);
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(rig.handle.readiness().ready);
    assert!(!rig.handle.mesh_view().local_isolated);
    rig.cancel.cancel();
}
