//! Three tasks share one state: heartbeat (own registration and heartbeats), membership (peers'
//! heartbeats into the liveness tracker) and probes (local read, schema, replication signals,
//! warm-up). Readiness is computed from that state on demand.

use crate::identity::{ActorChange, NodeIdentity, record_actor};
use crate::readiness::{ReadinessInputs, compute_readiness};
use crate::warmup::{WarmupInput, WarmupMachine, sync_observed};
use meshuptime_application::{Clock, MeshViewProvider};
use meshuptime_domain::ids::{ActorId, BootId, NodeId};
use meshuptime_domain::liveness::{Liveness, LivenessConfig, LivenessTracker};
use meshuptime_domain::mesh::{
    MeshView, PeerView, ReadinessSnapshot, TransportSignals, WarmupState,
};
use meshuptime_domain::node::{NodeHeartbeat, NodeRegistration, NodeRunState};
use meshuptime_observability::names::{HEARTBEAT_WRITES_TOTAL, MESH_NODES, READY};
use meshuptime_storage::{
    MonitorRepository, MonitorRevisionRepository, NodeRepository, StorageHealth, WriteReceipt,
};
use rand::RngExt;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Budget for the final `stopping` heartbeat.
const STOPPING_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long shutdown waits for an in-flight heartbeat write before abandoning it.
const HEARTBEAT_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Storage access the runtime needs.
#[derive(Clone)]
pub struct MeshDeps {
    pub nodes: Arc<dyn NodeRepository>,
    pub health: Arc<dyn StorageHealth>,
    pub monitors: Arc<dyn MonitorRepository>,
    pub revisions: Arc<dyn MonitorRevisionRepository>,
    pub clock: Arc<dyn Clock>,
}

#[derive(Clone, Copy, Debug)]
pub struct ProbeIntervals {
    /// Local read probe; also the warm-up step cadence.
    pub ping: Duration,
    pub replication: Duration,
    pub schema: Duration,
}

impl Default for ProbeIntervals {
    fn default() -> Self {
        ProbeIntervals {
            ping: Duration::from_secs(2),
            replication: Duration::from_secs(15),
            schema: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Debug)]
pub struct MeshSettings {
    pub identity: NodeIdentity,
    pub data_dir: PathBuf,
    /// What this node registers; the runtime fills in `node_id`, the timestamps and the actor.
    pub registration: NodeRegistration,
    /// Peers are expected: a fresh local database waits for the initial sync (ADR-0014).
    pub mesh_mode: bool,
    pub heartbeat_interval: Duration,
    pub suspect_after: u32,
    pub down_after: u32,
    pub registration_refresh_every: u32,
    pub warmup_timeout: Duration,
    pub require_verified_warmup: bool,
    pub probes: ProbeIntervals,
}

impl MeshSettings {
    fn new_tracker(&self) -> LivenessTracker {
        LivenessTracker::new(
            LivenessConfig {
                interval: self.heartbeat_interval,
                suspect_after: self.suspect_after,
                down_after: self.down_after,
            },
            now(),
        )
    }
}

enum Warmup {
    /// Mesh mode, before the first write revealed whether the local database is fresh.
    Undecided,
    Running(WarmupMachine),
    Settled(WarmupState),
}

impl Warmup {
    fn state(&self) -> WarmupState {
        match self {
            Warmup::Undecided => WarmupState::Waiting,
            Warmup::Running(m) => m.state(),
            Warmup::Settled(s) => *s,
        }
    }
}

struct PeerInfo {
    name: String,
    region: String,
    app_version: String,
    schema_version: u32,
}

struct State {
    local_read_ok: bool,
    last_write_ok_at: Option<Instant>,
    schema_ok: bool,
    warmup: Warmup,
    shutting_down: bool,
    tracker: LivenessTracker,
    /// Registered peers (never this node).
    peers: BTreeMap<NodeId, PeerInfo>,
    /// The `ready` flag of each peer's latest heartbeat.
    peer_ready: BTreeMap<NodeId, bool>,
    transport: Option<TransportSignals>,
    actor: Option<ActorId>,
}

impl State {
    /// A peer's heartbeat was seen changing since this node started.
    fn peer_heartbeat_seen(&self, at: Instant) -> bool {
        self.peer_ready
            .keys()
            .any(|id| self.tracker.status(*id, at).since_change.is_some())
    }

    /// Corrosion's sync gaps, when it reports them.
    fn gaps(&self) -> Option<i64> {
        self.transport.as_ref().and_then(|t| t.gaps)
    }
}

struct Shared {
    deps: MeshDeps,
    settings: MeshSettings,
    node_id: NodeId,
    boot_id: BootId,
    last_seq: AtomicU64,
    state: Mutex<State>,
    /// Stops membership and probes; child of the caller's token.
    tasks: CancellationToken,
    /// Stops the heartbeat loop between beats; child of `tasks`.
    heartbeat_stop: CancellationToken,
    heartbeat: Mutex<Option<JoinHandle<()>>>,
}

/// Monotonic time that follows tokio's clock (paused in tests).
fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

fn jittered(d: Duration) -> Duration {
    d.mul_f64(rand::rng().random_range(0.9..=1.1))
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn readiness(&self) -> ReadinessSnapshot {
        let s = self.lock();
        compute_readiness(ReadinessInputs {
            local_read_ok: s.local_read_ok,
            last_write_ok_at: s.last_write_ok_at,
            heartbeat_interval: self.settings.heartbeat_interval,
            schema_ok: s.schema_ok,
            warmup: s.warmup.state(),
            shutting_down: s.shutting_down,
            now: now(),
        })
    }

    fn registration(&self) -> NodeRegistration {
        let mut r = self.settings.registration.clone();
        r.node_id = self.node_id;
        r.registered_at = self.settings.identity.created_at;
        r.updated_at = self.deps.clock.now();
        r.corrosion_actor_id = self.lock().actor.clone();
        r
    }

    /// Write the full registration row (absolute values, so a fresh database catches up).
    async fn register(&self) {
        match self
            .deps
            .nodes
            .upsert_registration(&self.registration())
            .await
        {
            Ok(receipt) => self.check_actor(&receipt).await,
            Err(e) => tracing::warn!(error = %e, "node registration write failed"),
        }
    }

    /// Learn the Corrosion actor from a write receipt; on the first sight or a change, record
    /// it, decide warm-up, and rewrite the registration so it carries the actor id.
    async fn check_actor(&self, receipt: &WriteReceipt) {
        let Some(actor) = receipt.actor_id.clone() else {
            return;
        };
        if self.lock().actor.as_ref() == Some(&actor) {
            return;
        }
        let fresh = match record_actor(&self.settings.data_dir, &actor) {
            Ok(ActorChange::Same) => false,
            Ok(ActorChange::First) => {
                tracing::info!(actor = %actor, "first write with this Corrosion database");
                true
            }
            Ok(ActorChange::Changed { previous }) => {
                tracing::warn!(%previous, current = %actor, "the Corrosion actor changed: the local database was wiped or replaced");
                true
            }
            Err(e) => {
                tracing::error!(error = %e, "could not record the Corrosion actor; treating the database as fresh");
                true
            }
        };
        {
            let mut s = self.lock();
            let strict = self.settings.require_verified_warmup;
            // A write establishes the actor, not that its database synchronized.
            // Only completion writes this receipt; restarting an unverified actor
            // cannot therefore release strict readiness. Missing or partial =>
            // wait. Kept separate from node.json for rollback compatibility.
            let verified =
                strict && crate::identity::verified_sync(&self.settings.data_dir, &actor);
            s.tracker = self.settings.new_tracker();
            s.peers.clear();
            s.peer_ready.clear();
            s.transport = None;
            s.actor = Some(actor);
            if self.settings.mesh_mode
                && (if strict { !verified } else { fresh })
                && !s.shutting_down
            {
                s.warmup = Warmup::Running(WarmupMachine::new(
                    true,
                    if strict {
                        Duration::MAX
                    } else {
                        self.settings.warmup_timeout
                    },
                    now(),
                ));
            } else {
                s.warmup = Warmup::Settled(WarmupState::NotRequired);
            }
        }
        if let Err(e) = self
            .deps
            .nodes
            .upsert_registration(&self.registration())
            .await
        {
            tracing::warn!(error = %e, "node registration write failed");
        }
    }

    /// The next heartbeat `seq`: the wall clock in ms, but always above anything this node
    /// has written or seen stored, so it grows across restarts and database wipes.
    fn next_seq(&self) -> u64 {
        let now_ms = u64::try_from(self.deps.clock.now().0).unwrap_or(0);
        now_ms.max(self.last_seq.load(Ordering::SeqCst).saturating_add(1))
    }

    /// This node's heartbeat `seq` as currently stored.
    async fn stored_seq(&self) -> Option<u64> {
        let heartbeats = self.deps.nodes.heartbeats().await.ok()?;
        heartbeats
            .into_iter()
            .filter_map(Result::ok)
            .find(|h| h.node_id == self.node_id)
            .map(|h| h.seq)
    }

    async fn beat(&self, state: NodeRunState) -> bool {
        let seq = self.next_seq();
        let ready = state == NodeRunState::Running && self.readiness().ready;
        let heartbeat = NodeHeartbeat {
            node_id: self.node_id,
            boot_id: self.boot_id,
            seq,
            sent_at: self.deps.clock.now(),
            state,
            ready,
        };
        match self.deps.nodes.write_heartbeat(&heartbeat).await {
            Ok(receipt) if receipt.applied => {
                self.last_seq.fetch_max(seq, Ordering::SeqCst);
                if state == NodeRunState::Running {
                    self.lock().last_write_ok_at = Some(now());
                    self.check_actor(&receipt).await;
                }
                metrics::counter!(HEARTBEAT_WRITES_TOTAL, "outcome" => "ok").increment(1);
                true
            }
            Ok(receipt) => {
                // The stored heartbeat has a higher seq (this node's clock stepped back, or
                // the row came from a previous actor). Peers would see no change, so this is
                // not a successful heartbeat; continue past the stored seq.
                let stored = self.stored_seq().await;
                if let Some(stored) = stored {
                    self.last_seq.fetch_max(stored, Ordering::SeqCst);
                }
                tracing::warn!(
                    seq,
                    ?stored,
                    "heartbeat not applied: the stored heartbeat is newer; continuing after it"
                );
                metrics::counter!(HEARTBEAT_WRITES_TOTAL, "outcome" => "suppressed").increment(1);
                if state == NodeRunState::Running {
                    self.check_actor(&receipt).await;
                }
                false
            }
            Err(e) => {
                tracing::warn!(error = %e, seq, "heartbeat write failed");
                metrics::counter!(HEARTBEAT_WRITES_TOTAL, "outcome" => "error").increment(1);
                false
            }
        }
    }

    async fn heartbeat_loop(self: Arc<Self>) {
        // Continue above whatever is stored, even if the clock stepped back since.
        if let Some(stored) = self.stored_seq().await {
            self.last_seq.fetch_max(stored, Ordering::SeqCst);
        }
        let refresh = u64::from(self.settings.registration_refresh_every.max(1));
        let mut beats = 0u64;
        loop {
            if beats.is_multiple_of(refresh) {
                self.register().await;
            }
            beats += 1;
            self.beat(NodeRunState::Running).await;
            // Cancellation is only observed between beats: an in-flight write completes.
            tokio::select! {
                () = self.heartbeat_stop.cancelled() => break,
                () = tokio::time::sleep(jittered(self.settings.heartbeat_interval)) => {}
            }
        }
    }

    async fn poll_membership(&self) {
        let at = now();
        let actor = self.lock().actor.clone();
        let wall = self.deps.clock.now();
        let (heartbeats, registrations) = tokio::join!(
            self.deps.nodes.heartbeats(),
            self.deps.nodes.registrations()
        );
        let mut s = self.lock();
        if s.actor != actor {
            return;
        }
        match (heartbeats, registrations) {
            (Ok(heartbeats), Ok(registrations)) => {
                s.tracker.set_local_reads_ok(true, at);
                for hb in heartbeats.into_iter().filter_map(Result::ok) {
                    if hb.node_id != self.node_id {
                        s.tracker.observe(&hb, at, wall);
                        s.peer_ready.insert(hb.node_id, hb.ready);
                    }
                }
                s.peers = registrations
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|r| r.node_id != self.node_id)
                    .map(|r| {
                        let info = PeerInfo {
                            name: r.name,
                            region: r.region,
                            app_version: r.app_version,
                            schema_version: r.schema_version,
                        };
                        (r.node_id, info)
                    })
                    .collect();
            }
            _ => s.tracker.set_local_reads_ok(false, at),
        }
        let mut per_state: BTreeMap<&'static str, f64> = [
            Liveness::Unknown,
            Liveness::Alive,
            Liveness::Suspect,
            Liveness::Down,
            Liveness::Left,
        ]
        .iter()
        .map(|l| (l.as_str(), 0.0))
        .collect();
        for id in s.peers.keys() {
            *per_state
                .entry(s.tracker.status(*id, at).liveness.as_str())
                .or_default() += 1.0;
        }
        drop(s);
        for (liveness, n) in per_state {
            metrics::gauge!(MESH_NODES, "liveness" => liveness).set(n);
        }
    }

    async fn membership_loop(self: Arc<Self>) {
        loop {
            self.poll_membership().await;
            tokio::select! {
                () = self.tasks.cancelled() => break,
                () = tokio::time::sleep(self.settings.heartbeat_interval) => {}
            }
        }
    }

    async fn step_warmup(&self, at: Instant) {
        let actor = {
            let s = self.lock();
            if !matches!(&s.warmup, Warmup::Running(m) if m.state() == WarmupState::Waiting) {
                return;
            }
            s.actor.clone()
        };
        let (monitors, revisions, nodes) = tokio::join!(
            self.deps.monitors.count_monitors(),
            self.deps.revisions.count_revisions(),
            self.deps.nodes.count_nodes()
        );
        let (Ok(monitors), Ok(revisions), Ok(nodes)) = (monitors, revisions, nodes) else {
            return;
        };
        let mut s = self.lock();
        if s.actor != actor {
            return;
        }
        let peer_heartbeat_seen = s.peer_heartbeat_seen(at);
        let gaps = s.gaps();
        if let Warmup::Running(machine) = &mut s.warmup {
            let state = machine.step(WarmupInput {
                peer_heartbeat_seen,
                gaps,
                counts: (monitors, revisions, nodes),
                now: at,
            });
            match state {
                WarmupState::Complete => {
                    drop(s);
                    if let Some(actor) = actor
                        && let Err(e) =
                            crate::identity::record_verified_sync(&self.settings.data_dir, &actor)
                    {
                        tracing::warn!(error = %e, "could not save the verified sync receipt; the next start must verify again");
                    }
                    tracing::info!("warm-up complete: initial sync observed");
                }
                WarmupState::TimedOut => tracing::warn!(
                    "warm-up timed out: serving without having verified the initial sync"
                ),
                _ => {}
            }
        }
    }

    async fn probe_loop(self: Arc<Self>) {
        let probes = self.settings.probes;
        let (mut last_schema, mut last_replication): (Option<Instant>, Option<Instant>) =
            (None, None);
        loop {
            let at = now();
            let read_ok = self.deps.health.ping().await.is_ok();
            {
                let mut s = self.lock();
                s.local_read_ok = read_ok;
                if !read_ok {
                    s.tracker.set_local_reads_ok(false, at);
                }
            }
            if read_ok
                && last_schema.is_none_or(|t| at.saturating_duration_since(t) >= probes.schema)
            {
                match self.deps.health.schema_status().await {
                    Ok(status) => {
                        if !status.compatible {
                            tracing::error!(missing = ?status.missing, "storage schema is missing columns this build needs; not ready");
                        }
                        self.lock().schema_ok = status.compatible;
                        last_schema = Some(at);
                    }
                    Err(e) => tracing::warn!(error = %e, "schema check failed"),
                }
            }
            if read_ok
                && last_replication
                    .is_none_or(|t| at.saturating_duration_since(t) >= probes.replication)
            {
                match self.deps.health.replication().await {
                    Ok(signals) => {
                        let observed_at = self.deps.clock.now();
                        self.lock().transport = signals.map(|r| TransportSignals {
                            gaps: r.gaps,
                            members: r.members,
                            p99_lag_secs: r.p99_lag_secs,
                            queue_size: r.queue_size,
                            observed_at,
                        });
                        last_replication = Some(at);
                    }
                    Err(e) => tracing::debug!(error = %e, "replication signals unavailable"),
                }
            }
            if read_ok {
                self.step_warmup(at).await;
            }
            metrics::gauge!(READY).set(if self.readiness().ready { 1.0 } else { 0.0 });
            tokio::select! {
                () = self.tasks.cancelled() => break,
                () = tokio::time::sleep(probes.ping) => {}
            }
        }
    }
}

/// Entry point: `MeshRuntime::start` spawns the tasks and returns the handle.
pub struct MeshRuntime;

impl MeshRuntime {
    /// Spawn the heartbeat, membership and probe tasks. Call `MeshHandle::shutdown` for a
    /// graceful stop; cancelling `cancel` stops the tasks without the `stopping` heartbeat.
    pub fn start(deps: MeshDeps, settings: MeshSettings, cancel: CancellationToken) -> MeshHandle {
        let tasks = cancel.child_token();
        let heartbeat_stop = tasks.child_token();
        let state = State {
            local_read_ok: false,
            last_write_ok_at: None,
            schema_ok: false,
            warmup: if settings.mesh_mode {
                Warmup::Undecided
            } else {
                Warmup::Settled(WarmupState::NotRequired)
            },
            shutting_down: false,
            tracker: settings.new_tracker(),
            peers: BTreeMap::new(),
            peer_ready: BTreeMap::new(),
            transport: None,
            actor: None,
        };
        let shared = Arc::new(Shared {
            node_id: settings.identity.node_id,
            boot_id: BootId::from_uuid(Uuid::now_v7()),
            last_seq: AtomicU64::new(0),
            state: Mutex::new(state),
            tasks,
            heartbeat_stop,
            heartbeat: Mutex::new(None),
            deps,
            settings,
        });
        let heartbeat = tokio::spawn(shared.clone().heartbeat_loop());
        *shared
            .heartbeat
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(heartbeat);
        tokio::spawn(shared.clone().membership_loop());
        tokio::spawn(shared.clone().probe_loop());
        MeshHandle { shared }
    }
}

/// A cheap, cloneable handle on the running mesh runtime.
#[derive(Clone)]
pub struct MeshHandle {
    shared: Arc<Shared>,
}

impl MeshHandle {
    pub fn node_id(&self) -> NodeId {
        self.shared.node_id
    }

    pub fn boot_id(&self) -> BootId {
        self.shared.boot_id
    }

    pub fn readiness(&self) -> ReadinessSnapshot {
        self.shared.readiness()
    }

    /// Authorize file provisioning on a standalone database, a database previously provisioned
    /// on this node, or a replica for which peer sync was observed. Merely restarting the same
    /// database after an unverified warm-up is not proof of sync.
    pub fn can_provision_bootstrap(&self, previously_provisioned: Option<&ActorId>) -> bool {
        if !self.shared.settings.mesh_mode {
            return true;
        }
        let at = now();
        let s = self.shared.lock();
        let Some(actor) = &s.actor else { return false };
        if previously_provisioned == Some(actor) {
            return true;
        }
        match s.warmup.state() {
            WarmupState::Complete => true,
            WarmupState::NotRequired | WarmupState::TimedOut => {
                sync_observed(s.peer_heartbeat_seen(at), s.gaps())
            }
            WarmupState::Waiting => false,
        }
    }

    /// Warm-up has ended, whichever way: it completed, timed out, or was not needed. False
    /// while it waits, and until the first write tells a fresh database from an existing one.
    /// Readiness waits for the same moment.
    pub fn warmup_ended(&self) -> bool {
        self.shared.lock().warmup.state() != WarmupState::Waiting
    }

    /// Graceful stop (ADR-0014): report not ready, stop the heartbeat loop and wait for its
    /// in-flight write, announce `stopping` (2 s budget), then stop the other tasks.
    /// Calling it again does nothing.
    pub async fn shutdown(&self) {
        {
            let mut s = self.shared.lock();
            if s.shutting_down {
                return;
            }
            s.shutting_down = true;
        }
        metrics::gauge!(READY).set(0.0);
        self.shared.heartbeat_stop.cancel();
        let task = self
            .shared
            .heartbeat
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            let abort = task.abort_handle();
            if tokio::time::timeout(HEARTBEAT_DRAIN_TIMEOUT, task)
                .await
                .is_err()
            {
                tracing::warn!("a heartbeat write was still in flight at shutdown; abandoning it");
                abort.abort();
            }
        }
        match tokio::time::timeout(
            STOPPING_WRITE_TIMEOUT,
            self.shared.beat(NodeRunState::Stopping),
        )
        .await
        {
            Ok(true) => tracing::info!("announced graceful departure to the mesh"),
            Ok(false) => {}
            Err(_) => tracing::warn!("the stopping heartbeat did not complete within 2 s"),
        }
        self.shared.tasks.cancel();
    }
}

impl MeshViewProvider for MeshHandle {
    fn mesh_view(&self) -> MeshView {
        let at = now();
        let s = self.shared.lock();
        let peers = s
            .peers
            .iter()
            .map(|(id, info)| {
                let status = s.tracker.status(*id, at);
                PeerView {
                    node_id: *id,
                    name: info.name.clone(),
                    region: info.region.clone(),
                    liveness: status.liveness,
                    since_change_ms: status
                        .since_change
                        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
                    skew_estimate_ms: status.skew_estimate_ms,
                    ready: s.peer_ready.get(id).copied(),
                    app_version: info.app_version.clone(),
                    schema_version: info.schema_version,
                }
            })
            .collect();
        MeshView {
            local_node: self.shared.node_id,
            local_isolated: s.tracker.local_isolated(),
            peers,
            transport: s.transport.clone(),
        }
    }
}
