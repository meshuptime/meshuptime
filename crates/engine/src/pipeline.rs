//! From observations to replicated verdicts.
//!
//! Each observation is recorded in local telemetry and fed to its monitor's verdict tracker
//! (a new revision starts a fresh tracker: a verdict about the old spec says nothing about
//! the new one). This node's row for the monitor is published when the verdict or revision
//! changes, and otherwise at most once per refresh period when there is a newer observation:
//! a node that stops observing stops refreshing, so others see its row go stale. Rows of
//! monitors no longer assigned here are withdrawn. Writes go out in small batches and are
//! retried while storage is unavailable.
//!
//! A one-runner monitor's row also carries the window it was observed in and the tracker's
//! streaks (the schema 6 columns). Its run continues the streak of the chain head (the newest
//! fresh row about the same check from an earlier window, whichever node wrote it) and is
//! published on every run: the next window's owner continues from it. A run whose streak has
//! not decided yet publishes a `pending` row, so "down after two failures" can be two failures
//! on two nodes. If the previous run's row has not replicated here yet, the chain continues
//! from the newest row this node can see (best effort); if the rows cannot be read at all, the
//! run is recorded locally but not published (a gap), and counted as
//! `meshuptime_checks_unpublished_total{reason="chain_read"}`. A one-runner monitor that leaves
//! this node keeps its row: it may be the chain head, and it ages out by freshness instead,
//! unless the monitor left because it became multi-runner.
//!
//! A multi-runner monitor's row is written without the schema 6 columns, because nodes still on
//! schema 5 run those monitors and read their rows, and Corrosion leaves a change that touches
//! a column a node lacks unapplied there (upstream #620). For the same reason the two kinds of
//! write never share a batch.

use crate::scheduler::{Assignment, Clock, ObservationEvent};
use crate::verdict::Tracker;
use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
use meshuptime_domain::monitor::{
    MonitorSpec, Observation, PROBE_STATE_REFRESH_SECS, ProbeState, ProbeVerdict, chain_head,
    freshness_ms, probe_fingerprint,
};
use meshuptime_observability::names;
use meshuptime_storage::{MAX_MONITORING_BATCH, MonitoringState, MonitoringWrite, StorageError};
use meshuptime_telemetry::TelemetryStore;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const REFRESH_MS: i64 = PROBE_STATE_REFRESH_SECS as i64 * 1000;

fn one_runner_ids(assignments: &[Assignment]) -> BTreeSet<MonitorId> {
    assignments
        .iter()
        .filter(|a| a.spec.policy.one_runner())
        .map(|a| a.monitor_id)
        .collect()
}

#[derive(Clone, Debug)]
pub struct PipelineConfig {
    pub node_id: NodeId,
    pub region: String,
}

struct Monitored {
    /// What the tracker's verdict is about (see `probe_fingerprint`).
    fingerprint: String,
    revision: RevisionId,
    tracker: Tracker,
    last_published_ms: Option<i64>,
    published_revision: Option<RevisionId>,
}

pub struct Pipeline {
    cfg: PipelineConfig,
    telemetry: Option<TelemetryStore>,
    store: Arc<dyn MonitoringState>,
    now: Clock,
    monitors: HashMap<MonitorId, Monitored>,
    /// The monitors assigned here now: results of others (late checks) are recorded locally
    /// but never published.
    assigned: BTreeSet<MonitorId>,
    /// Those of them under a one-runner policy: leaving this node does not withdraw their rows
    /// (only the startup sweep in `withdraw_stale_rows` can, for monitors no longer assigned),
    /// unless they left by becoming multi-runner.
    one_runner: BTreeSet<MonitorId>,
    dirty: BTreeMap<MonitorId, MonitoringWrite>,
}

impl Pipeline {
    pub fn new(
        cfg: PipelineConfig,
        telemetry: Option<TelemetryStore>,
        store: Arc<dyn MonitoringState>,
        now: Clock,
    ) -> Pipeline {
        Pipeline {
            cfg,
            telemetry,
            store,
            now,
            monitors: HashMap::new(),
            assigned: BTreeSet::new(),
            one_runner: BTreeSet::new(),
            dirty: BTreeMap::new(),
        }
    }

    /// `assignments` must already hold this node's authoritative assignment when this starts:
    /// rows this node published earlier (before a restart) for other monitors are withdrawn.
    ///
    /// `multi_runner` holds the live monitors under a multi-runner policy, mesh-wide; it must
    /// be updated before `assignments` when both change.
    pub async fn run(
        mut self,
        mut events: mpsc::Receiver<ObservationEvent>,
        mut assignments: watch::Receiver<Vec<Assignment>>,
        multi_runner: watch::Receiver<BTreeSet<MonitorId>>,
        cancel: CancellationToken,
    ) {
        let initial = assignments.borrow_and_update().clone();
        self.assigned = initial.iter().map(|a| a.monitor_id).collect();
        self.one_runner = one_runner_ids(&initial);
        self.withdraw_stale_rows(&initial).await;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                changed = assignments.changed() => {
                    if changed.is_ok() {
                        let wanted = assignments.borrow_and_update().clone();
                        let multi_runner = multi_runner.borrow().clone();
                        self.withdraw(&wanted, &multi_runner);
                    }
                }
                event = events.recv() => match event {
                    Some(event) => self.observe(event).await,
                    None => break,
                },
                _ = tick.tick() => self.flush().await,
            }
        }
        self.flush().await;
    }

    /// Withdraws this node's rows of monitors outside its first assignment (published before a
    /// restart). Only assignments carry a policy, so a one-runner monitor no longer assigned
    /// here is withdrawn like any other; one still assigned keeps its row. The first
    /// assignment usually comes from a view without peers yet, where this node is the whole
    /// rank of every one-runner monitor it can run.
    async fn withdraw_stale_rows(&mut self, wanted: &[Assignment]) {
        let ids: BTreeSet<MonitorId> = wanted.iter().map(|a| a.monitor_id).collect();
        match self.store.all_probe_states().await {
            Ok(rows) => {
                for row in rows.into_iter().filter_map(Result::ok) {
                    if row.node_id == self.cfg.node_id && !ids.contains(&row.monitor_id) {
                        self.dirty.insert(
                            row.monitor_id,
                            MonitoringWrite::WithdrawProbeState {
                                monitor_id: row.monitor_id,
                                node_id: self.cfg.node_id,
                                at_ms: (self.now)(),
                            },
                        );
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "reading probe states to withdraw stale rows"),
        }
    }

    /// `multi_runner`: the live monitors under a multi-runner policy, mesh-wide.
    fn withdraw(&mut self, wanted: &[Assignment], multi_runner: &BTreeSet<MonitorId>) {
        let ids: BTreeSet<MonitorId> = wanted.iter().map(|a| a.monitor_id).collect();
        // Monitors that were never tracked here have no row of this node's to withdraw, but a
        // pending write for one must not outlive its assignment either.
        for gone in self.assigned.difference(&ids) {
            if !self.monitors.contains_key(gone) {
                self.dirty.remove(gone);
            }
        }
        self.assigned = ids.clone();
        let was_one_runner = std::mem::replace(&mut self.one_runner, one_runner_ids(wanted));
        let now = (self.now)();
        let gone: Vec<MonitorId> = self
            .monitors
            .keys()
            .filter(|id| !ids.contains(id))
            .copied()
            .collect();
        for id in gone {
            self.monitors.remove(&id);
            if was_one_runner.contains(&id) && !multi_runner.contains(&id) {
                // Its row may be the chain head the next owner continues from: it stays (a
                // pending write included) and ages out by freshness. A monitor that became
                // multi-runner has no chain: there the row would count as this node's verdict.
                continue;
            }
            self.dirty.insert(
                id,
                MonitoringWrite::WithdrawProbeState {
                    monitor_id: id,
                    node_id: self.cfg.node_id,
                    at_ms: now,
                },
            );
        }
    }

    async fn observe(&mut self, event: ObservationEvent) {
        let obs = event.observation;
        if let Some(telemetry) = &self.telemetry
            && let Err(e) = telemetry.record(obs.clone()).await
        {
            tracing::warn!(error = %e, monitor = %obs.monitor_id, "recording an observation");
        }
        if !self.assigned.contains(&obs.monitor_id) {
            // A check that finished after its monitor left this node: kept locally only.
            return;
        }
        let spec = &event.assignment.spec;
        let health = &spec.health;
        let fingerprint = probe_fingerprint(spec);
        let one_runner = spec.policy.one_runner();
        // A one-runner run continues the chain, whoever ran the previous window. Without the
        // chain head it is not published at all (it stays in local history): a fresh tracker
        // would decide `up` on a first success and, as the new head, undo the chain's streak.
        // The next owner continues from the last good head instead (a gap).
        let chained = if one_runner {
            match self.chained_tracker(&obs, spec, &fingerprint).await {
                Some(tracker) => Some(tracker),
                None => return,
            }
        } else {
            None
        };
        let fresh = || Monitored {
            fingerprint: fingerprint.clone(),
            revision: obs.revision_id,
            tracker: Tracker::new(health.fail_after, health.recover_after),
            last_published_ms: None,
            published_revision: None,
        };
        let entry = self.monitors.entry(obs.monitor_id).or_insert_with(fresh);
        if entry.fingerprint != fingerprint {
            // It checks something else now: the old verdict says nothing about it.
            *entry = fresh();
        } else {
            // Renamed, or a new health policy: same check, same verdict, under the new revision.
            entry.revision = obs.revision_id;
        }
        if let Some(tracker) = chained {
            entry.tracker = tracker;
        }
        let changed = entry.tracker.observe(obs.outcome).is_some();
        let verdict = match entry.tracker.verdict() {
            Some(verdict) => verdict,
            // The next owner continues this undecided streak.
            None if one_runner => ProbeVerdict::Pending,
            None => return,
        };
        let now = (self.now)();
        let refresh_due = entry
            .last_published_ms
            .is_none_or(|at| now - at >= REFRESH_MS);
        let new_revision = entry.published_revision != Some(obs.revision_id);
        if !(one_runner || changed || refresh_due || new_revision) {
            return;
        }
        entry.last_published_ms = Some(now);
        entry.published_revision = Some(obs.revision_id);
        let (target, failures, successes, errors) = entry.tracker.streaks();
        let state = ProbeState {
            monitor_id: obs.monitor_id,
            node_id: self.cfg.node_id,
            region: self.cfg.region.clone(),
            revision_id: obs.revision_id,
            verdict,
            observed_at_ms: obs.started_at_ms,
            consecutive: entry.tracker.consecutive(),
            latency_ms: obs.latency_ms,
            message: obs.message,
            fingerprint: entry.fingerprint.clone(),
            window_start_ms: obs.window_start_ms,
            failures,
            successes,
            errors,
            target,
        };
        let write = if one_runner {
            MonitoringWrite::PutProbeState(state)
        } else {
            // Schema 5 nodes read this row: the streak columns are left alone.
            MonitoringWrite::PutProbeVerdict(state)
        };
        self.dirty.insert(obs.monitor_id, write);
    }

    /// The tracker a one-runner run of `obs` continues: seeded from the chain head before its
    /// window (a `pending` head included), or fresh when there is none. `None` when the rows
    /// cannot be read: then nobody knows the head, not even this node's unflushed row (other
    /// nodes may have run since).
    async fn chained_tracker(
        &self,
        obs: &Observation,
        spec: &MonitorSpec,
        fingerprint: &str,
    ) -> Option<Tracker> {
        let health = &spec.health;
        let mut rows: Vec<ProbeState> = match self.store.probe_states(obs.monitor_id).await {
            Ok(rows) => rows.into_iter().filter_map(Result::ok).collect(),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    monitor = %obs.monitor_id,
                    window = obs.window_start_ms,
                    "reading the chain head failed; this run is kept locally, not published"
                );
                metrics::counter!(names::CHECKS_UNPUBLISHED_TOTAL, "reason" => "chain_read")
                    .increment(1);
                return None;
            }
        };
        // This node's previous run may still be waiting to be flushed.
        if let Some(MonitoringWrite::PutProbeState(own)) = self.dirty.get(&obs.monitor_id) {
            rows.push(own.clone());
        }
        let fresh_after = (self.now)() - freshness_ms(spec);
        Some(
            match chain_head(&rows, fingerprint, obs.window_start_ms, fresh_after) {
                Some(head) => Tracker::seeded(health.fail_after, health.recover_after, head),
                None => Tracker::new(health.fail_after, health.recover_after),
            },
        )
    }

    async fn flush(&mut self) {
        while !self.dirty.is_empty() {
            let batch = take_batch(&mut self.dirty);
            let writes: Vec<MonitoringWrite> = batch.iter().map(|(_, w)| w.clone()).collect();
            match self.store.apply_monitoring(&writes).await {
                Ok(_) => {}
                Err(StorageError::Rejected(why)) => {
                    // Never valid: retrying would not help.
                    tracing::warn!(%why, "a probe state batch was rejected");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "publishing probe states; retrying");
                    for (id, write) in batch {
                        self.dirty.entry(id).or_insert(write);
                    }
                    return;
                }
            }
        }
    }
}

/// Takes the next batch of pending writes, in monitor order: at most `MAX_MONITORING_BATCH`,
/// and either only writes that touch a schema 6 column or none of them. A node on schema 5
/// cannot apply a transaction that touches one (upstream #620), and would then lose the other
/// rows in it too.
fn take_batch(
    dirty: &mut BTreeMap<MonitorId, MonitoringWrite>,
) -> Vec<(MonitorId, MonitoringWrite)> {
    let Some(full) = dirty.values().next().map(MonitoringWrite::needs_schema_6) else {
        return Vec::new();
    };
    let ids: Vec<MonitorId> = dirty
        .iter()
        .filter(|(_, w)| w.needs_schema_6() == full)
        .map(|(id, _)| *id)
        .take(MAX_MONITORING_BATCH)
        .collect();
    ids.into_iter()
        .filter_map(|id| dirty.remove(&id).map(|w| (id, w)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::{Assignment, ObservationEvent};
    use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
    use meshuptime_domain::monitor::{
        CheckSpec, MonitorSpec, MonitoringPolicy, Observation, ProbeOutcome, ProbeState,
        ProbeVerdict, TargetFailure, TcpCheck, logical_id,
    };
    use meshuptime_storage::MonitoringState;
    use meshuptime_storage::memory::MemoryStore;
    use std::time::Duration;
    use tokio::sync::{mpsc, watch};
    use tokio_util::sync::CancellationToken;
    use uuid::Uuid;

    const BASE: i64 = 1_800_000_000_000;
    fn node() -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(7))
    }
    fn assignment(n: u128, revision: u128) -> Assignment {
        Assignment {
            monitor_id: MonitorId::from_uuid(Uuid::from_u128(n)),
            revision_id: RevisionId::from_uuid(Uuid::from_u128(revision)),
            spec: Arc::new(MonitorSpec {
                name: "m".into(),
                check: CheckSpec::Tcp(TcpCheck {
                    host: "a.example".into(),
                    port: 443,
                }),
                interval_secs: 10,
                timeout_ms: 1_000,
                enabled: true,
                policy: MonitoringPolicy::AllEligible,
                health: Default::default(),
            }),
        }
    }

    struct Harness {
        node: NodeId,
        store: Arc<MemoryStore>,
        events: mpsc::Sender<ObservationEvent>,
        assignments: watch::Sender<Vec<Assignment>>,
        multi_runner: watch::Sender<BTreeSet<MonitorId>>,
        cancel: CancellationToken,
        clock_base: tokio::time::Instant,
        task: tokio::task::JoinHandle<()>,
    }

    impl Harness {
        fn now(&self) -> i64 {
            BASE + i64::try_from(self.clock_base.elapsed().as_millis()).unwrap()
        }

        async fn observe(&self, a: &Assignment, outcome: ProbeOutcome) {
            let at = self.now();
            self.observe_window(a, outcome, at - at.rem_euclid(10_000))
                .await;
        }

        /// An observation of the window starting at `window`, made now.
        async fn observe_window(&self, a: &Assignment, outcome: ProbeOutcome, window: i64) {
            let at = self.now();
            self.events
                .send(ObservationEvent {
                    observation: Observation {
                        id: logical_id(a.monitor_id, a.revision_id, self.node, window),
                        monitor_id: a.monitor_id,
                        revision_id: a.revision_id,
                        window_start_ms: window,
                        started_at_ms: at,
                        outcome,
                        latency_ms: Some(12),
                        status: None,
                        message: match outcome {
                            ProbeOutcome::Up => String::new(),
                            _ => "refused".into(),
                        },
                    },
                    assignment: a.clone(),
                })
                .await
                .unwrap();
        }

        async fn row(&self, a: &Assignment) -> Option<meshuptime_domain::monitor::ProbeState> {
            self.store
                .probe_states(a.monitor_id)
                .await
                .unwrap()
                .into_iter()
                .map(Result::unwrap)
                .find(|s| s.node_id == self.node)
        }
    }

    fn start(initial: Vec<Assignment>) -> Harness {
        start_on(node(), Arc::new(MemoryStore::new()), initial)
    }

    /// A pipeline on node `node` over `store` (shared between harnesses, it stands in for
    /// replication).
    fn start_on(node: NodeId, store: Arc<MemoryStore>, initial: Vec<Assignment>) -> Harness {
        let clock_base = tokio::time::Instant::now();
        let now: crate::scheduler::Clock =
            Arc::new(move || BASE + i64::try_from(clock_base.elapsed().as_millis()).unwrap());
        let (events, rx) = mpsc::channel(64);
        let (assignments, assigned) = watch::channel(initial);
        let (multi_runner, policies) = watch::channel(BTreeSet::new());
        let cancel = CancellationToken::new();
        let pipeline = Pipeline::new(
            PipelineConfig {
                node_id: node,
                region: "eu".into(),
            },
            None,
            store.clone(),
            now,
        );
        let task = tokio::spawn(pipeline.run(rx, assigned, policies, cancel.clone()));
        Harness {
            node,
            store,
            events,
            assignments,
            multi_runner,
            cancel,
            clock_base,
            task,
        }
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(1_500)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn publisher_writes_on_change_and_beats_on_refresh() {
        let a = assignment(1, 100);
        let h = start(vec![a.clone()]);
        h.observe(&a, ProbeOutcome::Up).await;
        settle().await;
        let first = h.row(&a).await.expect("published");
        assert_eq!(
            (first.verdict, first.region.as_str()),
            (ProbeVerdict::Up, "eu")
        );
        // Unchanged within the refresh period: not rewritten.
        tokio::time::sleep(Duration::from_secs(10)).await;
        h.observe(&a, ProbeOutcome::Up).await;
        settle().await;
        assert_eq!(
            h.row(&a).await.unwrap().observed_at_ms,
            first.observed_at_ms
        );
        // After the refresh period, the next observation is published (a freshness beat).
        tokio::time::sleep(Duration::from_secs(60)).await;
        h.observe(&a, ProbeOutcome::Up).await;
        settle().await;
        assert!(h.row(&a).await.unwrap().observed_at_ms > first.observed_at_ms);
        // A verdict change goes out at once (fail_after = 2 by default).
        h.observe(&a, ProbeOutcome::Down(TargetFailure::ConnectionRefused))
            .await;
        h.observe(&a, ProbeOutcome::Down(TargetFailure::ConnectionRefused))
            .await;
        settle().await;
        let down = h.row(&a).await.unwrap();
        assert_eq!(
            (down.verdict, down.consecutive, down.message.as_str()),
            (ProbeVerdict::Down, 2, "refused")
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_observation_does_not_bring_back_a_withdrawn_row() {
        let a = assignment(1, 100);
        let h = start(vec![a.clone()]);
        h.observe(&a, ProbeOutcome::Up).await;
        settle().await;
        assert!(h.row(&a).await.is_some());
        // Unassigned while a check was still running; its result arrives afterwards.
        h.assignments.send(vec![]).unwrap();
        settle().await;
        h.observe(&a, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        h.observe(&a, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        settle().await;
        assert!(h.row(&a).await.is_none(), "a withdrawn row came back");
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_rename_keeps_the_verdict_and_publishes_the_new_revision() {
        let a = assignment(1, 100);
        let h = start(vec![a.clone()]);
        h.observe(&a, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        h.observe(&a, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        settle().await;
        // Renamed (a new revision, the same check): one success does not undo two failures.
        let mut renamed = assignment(1, 101);
        let mut spec = (*renamed.spec).clone();
        spec.name = "renamed".into();
        renamed.spec = Arc::new(spec);
        h.assignments.send(vec![renamed.clone()]).unwrap();
        h.observe(&renamed, ProbeOutcome::Up).await;
        settle().await;
        let row = h.row(&renamed).await.unwrap();
        assert_eq!(
            (row.verdict, row.revision_id),
            (ProbeVerdict::Down, renamed.revision_id)
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_revision_starts_fresh_and_unassigned_monitors_are_withdrawn() {
        let a = assignment(1, 100);
        let h = start(vec![a.clone()]);
        h.observe(&a, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        h.observe(&a, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        settle().await;
        assert_eq!(h.row(&a).await.unwrap().verdict, ProbeVerdict::Down);
        // Edited to check something else: the old verdict says nothing about the new check.
        let mut edited = assignment(1, 101);
        let mut spec = (*edited.spec).clone();
        spec.check = CheckSpec::Tcp(TcpCheck {
            host: "b.example".into(),
            port: 443,
        });
        edited.spec = Arc::new(spec);
        h.assignments.send(vec![edited.clone()]).unwrap();
        h.observe(&edited, ProbeOutcome::Up).await;
        settle().await;
        let row = h.row(&edited).await.unwrap();
        assert_eq!(
            (row.verdict, row.revision_id),
            (ProbeVerdict::Up, edited.revision_id)
        );
        // No longer assigned to this node: its row goes away.
        h.assignments.send(vec![]).unwrap();
        settle().await;
        assert!(h.row(&edited).await.is_none());
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn multi_runner_rows_leave_the_streak_columns_unwritten() {
        // Nodes still on schema 5 run multi-runner monitors and read their rows: a write that
        // touched a schema 6 column would stay unapplied there (upstream #620).
        let a = assignment(1, 100);
        let h = start(vec![a.clone()]);
        h.observe(&a, ProbeOutcome::Up).await;
        settle().await;
        let row = h.row(&a).await.unwrap();
        assert_eq!(
            (
                row.verdict,
                row.window_start_ms,
                row.target,
                row.successes,
                row.failures,
                row.errors
            ),
            (ProbeVerdict::Up, 0, None, 0, 0, 0)
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_switch_to_round_robin_continues_from_multi_runner_rows() {
        // Node A checks the monitor under all_eligible and calls it down; then the monitor
        // becomes round_robin and node B runs the next window. A's row has no streak columns:
        // its verdict and `consecutive` stand in for them, so one success does not recover it.
        let all = assignment(1, 100);
        let store = Arc::new(MemoryStore::new());
        let on_a = start_on(node_a(), store.clone(), vec![all.clone()]);
        on_a.observe(&all, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        on_a.observe(&all, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        settle().await;
        let down = on_a.row(&all).await.unwrap();
        assert_eq!(
            (down.verdict, down.consecutive, down.window_start_ms),
            (ProbeVerdict::Down, 2, 0)
        );
        let rr = one_runner(1, 101);
        let on_b = start_on(node_b(), store.clone(), vec![rr.clone()]);
        tokio::time::sleep(Duration::from_secs(10)).await;
        on_b.observe_window(&rr, ProbeOutcome::Up, window(2)).await;
        settle().await;
        let row = on_b.row(&rr).await.unwrap();
        assert_eq!(
            (row.verdict, row.successes, row.window_start_ms),
            (ProbeVerdict::Down, 1, window(2))
        );
        for h in [on_a, on_b] {
            h.cancel.cancel();
            h.task.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_switch_back_to_round_robin_ignores_the_streak_left_from_before() {
        // A's row keeps the streak of its last round_robin run (up) while the monitor runs
        // multi-runner and goes down there: the newer verdict decides where the chain resumes.
        let rr = one_runner(1, 100);
        let store = Arc::new(MemoryStore::new());
        let on_a = start_on(node_a(), store.clone(), vec![rr.clone()]);
        on_a.observe_window(&rr, ProbeOutcome::Up, window(0)).await;
        settle().await;
        assert_eq!(on_a.row(&rr).await.unwrap().target, Some(ProbeVerdict::Up));
        let all = assignment(1, 101);
        on_a.assignments.send(vec![all.clone()]).unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
        on_a.observe(&all, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        on_a.observe(&all, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        settle().await;
        let multi = on_a.row(&all).await.unwrap();
        assert_eq!(
            (multi.verdict, multi.target, multi.window_start_ms),
            (ProbeVerdict::Down, Some(ProbeVerdict::Up), window(0)),
            "a verdict put leaves the earlier streak columns"
        );
        let rr = one_runner(1, 102);
        let on_b = start_on(node_b(), store.clone(), vec![rr.clone()]);
        tokio::time::sleep(Duration::from_secs(10)).await;
        on_b.observe_window(&rr, ProbeOutcome::Up, window(4)).await;
        settle().await;
        let row = on_b.row(&rr).await.unwrap();
        assert_eq!(
            (row.verdict, row.target, row.successes),
            (ProbeVerdict::Down, Some(ProbeVerdict::Down), 1)
        );
        for h in [on_a, on_b] {
            h.cancel.cancel();
            h.task.await.unwrap();
        }
    }

    #[test]
    fn full_and_verdict_only_writes_never_share_a_batch() {
        // A schema 5 node cannot apply a transaction that touches a schema 6 column, the
        // verdict-only rows in it included (upstream #620).
        let mut dirty = BTreeMap::new();
        for n in 0..40u128 {
            let a = assignment(n, 100);
            let row = other_node_row(&a, 7, 1);
            let write = match n % 3 {
                0 => MonitoringWrite::PutProbeState(row),
                1 => MonitoringWrite::PutProbeVerdict(row),
                _ => MonitoringWrite::WithdrawProbeState {
                    monitor_id: a.monitor_id,
                    node_id: node(),
                    at_ms: BASE,
                },
            };
            dirty.insert(a.monitor_id, write);
        }
        let mut taken = 0;
        while !dirty.is_empty() {
            let batch = take_batch(&mut dirty);
            assert!(!batch.is_empty() && batch.len() <= MAX_MONITORING_BATCH);
            let full = batch[0].1.needs_schema_6();
            assert!(
                batch.iter().all(|(_, w)| w.needs_schema_6() == full),
                "{batch:?}"
            );
            taken += batch.len();
        }
        assert_eq!(taken, 40);
    }

    #[tokio::test(start_paused = true)]
    async fn a_one_runner_row_is_withdrawn_when_its_monitor_leaves_as_multi_runner() {
        // One edit makes the monitor replicated and moves it to other nodes: kept, this row
        // would count as a fresh multi-runner verdict until it went stale.
        let a = one_runner(1, 100);
        let h = start(vec![a.clone()]);
        h.observe_window(&a, ProbeOutcome::Up, window(0)).await;
        settle().await;
        assert!(h.row(&a).await.is_some());
        h.multi_runner.send(BTreeSet::from([a.monitor_id])).unwrap();
        h.assignments.send(vec![]).unwrap();
        settle().await;
        assert!(h.row(&a).await.is_none(), "{:?}", h.row(&a).await);
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    fn one_runner(n: u128, revision: u128) -> Assignment {
        let mut a = assignment(n, revision);
        let mut spec = (*a.spec).clone();
        spec.policy = MonitoringPolicy::RoundRobin;
        a.spec = Arc::new(spec);
        a
    }

    /// Window `k` of the harness's 10 s interval, counted from `BASE`.
    fn window(k: i64) -> i64 {
        BASE + k * 10_000
    }

    /// Node `n`'s row for window `k` of `a`: one failure of a target it still calls up.
    fn other_node_row(a: &Assignment, n: u128, k: i64) -> ProbeState {
        ProbeState {
            monitor_id: a.monitor_id,
            node_id: NodeId::from_uuid(Uuid::from_u128(n)),
            region: "us".into(),
            revision_id: a.revision_id,
            verdict: ProbeVerdict::Up,
            observed_at_ms: window(k) + 100,
            consecutive: 0,
            latency_ms: None,
            message: "refused".into(),
            fingerprint: probe_fingerprint(&a.spec),
            window_start_ms: window(k),
            failures: 1,
            successes: 0,
            errors: 0,
            target: Some(ProbeVerdict::Up),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_runner_publishes_every_run_with_window_and_streaks() {
        let a = one_runner(1, 100);
        let h = start(vec![a.clone()]);
        h.observe_window(&a, ProbeOutcome::Up, window(0)).await;
        settle().await;
        let first = h.row(&a).await.unwrap();
        assert_eq!(
            (first.verdict, first.window_start_ms, first.target),
            (ProbeVerdict::Up, window(0), Some(ProbeVerdict::Up))
        );
        assert_eq!((first.successes, first.failures, first.errors), (1, 0, 0));
        // The verdict is unchanged and the refresh period has not passed, but a one-runner
        // row goes out on every run: the next owner continues from it.
        tokio::time::sleep(Duration::from_secs(10)).await;
        h.observe_window(&a, ProbeOutcome::Down(TargetFailure::Timeout), window(1))
            .await;
        settle().await;
        let second = h.row(&a).await.unwrap();
        assert!(second.observed_at_ms > first.observed_at_ms);
        assert_eq!(
            (second.verdict, second.window_start_ms, second.target),
            (ProbeVerdict::Up, window(1), Some(ProbeVerdict::Up))
        );
        assert_eq!(
            (
                second.successes,
                second.failures,
                second.errors,
                second.consecutive
            ),
            (0, 1, 0, 0)
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn one_runner_seeds_from_chain_head() {
        let a = one_runner(1, 100);
        let h = start(vec![a.clone()]);
        // This node ran window 2 (up); node A ran window 4 and saw the first failure.
        h.observe_window(&a, ProbeOutcome::Up, window(2)).await;
        settle().await;
        h.store
            .apply_monitoring(&[
                MonitoringWrite::PutProbeState(other_node_row(&a, 0xA, 4)),
                // Another fingerprint is about another check: never the head.
                MonitoringWrite::PutProbeState(ProbeState {
                    fingerprint: "0000".into(),
                    window_start_ms: window(4) + 5,
                    failures: 7,
                    ..other_node_row(&a, 0xB, 4)
                }),
            ])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(50)).await;
        // Window 5 fails here too: the second failure in a row, so down.
        h.observe_window(&a, ProbeOutcome::Down(TargetFailure::Timeout), window(5))
            .await;
        settle().await;
        let row = h.row(&a).await.unwrap();
        assert_eq!(
            (
                row.verdict,
                row.window_start_ms,
                row.failures,
                row.consecutive
            ),
            (ProbeVerdict::Down, window(5), 2, 2)
        );
        assert_eq!(row.target, Some(ProbeVerdict::Down));
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn one_runner_ignores_stale_and_later_rows() {
        let a = one_runner(1, 100);
        let h = start(vec![a.clone()]);
        h.store
            .apply_monitoring(&[
                // Long before the freshness window (3 minutes here).
                MonitoringWrite::PutProbeState(other_node_row(&a, 0xA, -30)),
                // A later window than the one observed (a late check): not before it.
                MonitoringWrite::PutProbeState(other_node_row(&a, 0xB, 6)),
            ])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(50)).await;
        // With nothing to continue, a first failure decides nothing: a pending row, its own
        // streak (seeding from either row would have made it the second failure).
        h.observe_window(&a, ProbeOutcome::Down(TargetFailure::Timeout), window(5))
            .await;
        settle().await;
        let row = h.row(&a).await.unwrap();
        assert_eq!(
            (row.verdict, row.target, row.failures, row.window_start_ms),
            (ProbeVerdict::Pending, None, 1, window(5))
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    fn node_a() -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(0xA))
    }

    fn node_b() -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(0xB))
    }

    #[tokio::test(start_paused = true)]
    async fn round_robin_failing_from_creation_goes_down_after_two_nodes() {
        // Rank [A, B]: A runs window 0, B window 1, over one replicated store.
        let a = one_runner(1, 100);
        let store = Arc::new(MemoryStore::new());
        let on_a = start_on(node_a(), store.clone(), vec![a.clone()]);
        let on_b = start_on(node_b(), store.clone(), vec![a.clone()]);
        // A's failure is the first: no verdict yet, but a pending row carries the streak.
        on_a.observe_window(&a, ProbeOutcome::Down(TargetFailure::Timeout), window(0))
            .await;
        settle().await;
        let pending = on_a.row(&a).await.unwrap();
        assert_eq!(
            (
                pending.verdict,
                pending.target,
                pending.failures,
                pending.window_start_ms
            ),
            (ProbeVerdict::Pending, None, 1, window(0))
        );
        // B's failure is the second in a row, seen by another node: down.
        tokio::time::sleep(Duration::from_secs(10)).await;
        on_b.observe_window(&a, ProbeOutcome::Down(TargetFailure::Timeout), window(1))
            .await;
        settle().await;
        let down = on_b.row(&a).await.unwrap();
        assert_eq!(
            (down.verdict, down.target, down.failures, down.consecutive),
            (ProbeVerdict::Down, Some(ProbeVerdict::Down), 2, 2)
        );
        for h in [on_a, on_b] {
            h.cancel.cancel();
            h.task.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn multi_runner_publishes_no_pending_rows() {
        let a = assignment(1, 100);
        let h = start(vec![a.clone()]);
        h.observe(&a, ProbeOutcome::Down(TargetFailure::Timeout))
            .await;
        settle().await;
        assert!(h.row(&a).await.is_none());
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn single_handover_keeps_the_chain() {
        let mut a = one_runner(1, 100);
        let mut spec = (*a.spec).clone();
        spec.policy = MonitoringPolicy::Single;
        a.spec = Arc::new(spec);
        let store = Arc::new(MemoryStore::new());
        let on_a = start_on(node_a(), store.clone(), vec![a.clone()]);
        let on_b = start_on(node_b(), store.clone(), vec![]);
        // A runs the monitor and sees the first failure.
        on_a.observe_window(&a, ProbeOutcome::Up, window(0)).await;
        settle().await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        on_a.observe_window(&a, ProbeOutcome::Down(TargetFailure::Timeout), window(1))
            .await;
        settle().await;
        assert_eq!(on_a.row(&a).await.unwrap().failures, 1);
        // The monitor moves to B (a better-ranked node joined): A keeps its row, the chain
        // head, instead of withdrawing it.
        on_a.assignments.send(vec![]).unwrap();
        on_b.assignments.send(vec![a.clone()]).unwrap();
        settle().await;
        let kept = on_a.row(&a).await.expect("the chain head was withdrawn");
        assert_eq!((kept.verdict, kept.failures), (ProbeVerdict::Up, 1));
        // B's failure is the second in a row: down.
        on_b.observe_window(&a, ProbeOutcome::Down(TargetFailure::Timeout), window(2))
            .await;
        settle().await;
        let down = on_b.row(&a).await.unwrap();
        assert_eq!(
            (down.verdict, down.failures, down.window_start_ms),
            (ProbeVerdict::Down, 2, window(2))
        );
        for h in [on_a, on_b] {
            h.cancel.cancel();
            h.task.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_chain_read_publishes_nothing_for_that_run() {
        let (recorder, metrics) = meshuptime_observability::build_recorder();
        let _local = ::metrics::set_default_local_recorder(&recorder);
        let a = one_runner(1, 100);
        let h = start(vec![a.clone()]);
        // An established chain: node A has called the target down.
        let down = ProbeState {
            verdict: ProbeVerdict::Down,
            target: Some(ProbeVerdict::Down),
            failures: 3,
            consecutive: 3,
            ..other_node_row(&a, 0xA, 4)
        };
        h.store
            .apply_monitoring(&[MonitoringWrite::PutProbeState(down)])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(50)).await;
        // Storage cannot be read while window 5 is observed up: without the head, a fresh
        // tracker would decide up at once and become the head. Nothing is published instead.
        h.store
            .set_failure(Some(StorageError::Unavailable("query timed out".into())));
        h.observe_window(&a, ProbeOutcome::Up, window(5)).await;
        settle().await;
        h.store.set_failure(None);
        settle().await;
        assert!(h.row(&a).await.is_none(), "{:?}", h.row(&a).await);
        let counted = metrics.render();
        assert!(
            counted.contains(r#"meshuptime_checks_unpublished_total{reason="chain_read"} 1"#),
            "{counted}"
        );
        // Storage is back: window 6 continues A's chain (one success does not recover it).
        tokio::time::sleep(Duration::from_secs(10)).await;
        h.observe_window(&a, ProbeOutcome::Up, window(6)).await;
        settle().await;
        let row = h.row(&a).await.unwrap();
        assert_eq!(
            (
                row.verdict,
                row.successes,
                row.failures,
                row.window_start_ms
            ),
            (ProbeVerdict::Down, 1, 0, window(6))
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn one_runner_chains_from_its_own_unflushed_row() {
        // Two runs in a row on this node (`single`, or a mesh of one) before a flush: the
        // second continues from the first, which storage has not seen yet.
        let a = one_runner(1, 100);
        let h = start(vec![a.clone()]);
        h.observe_window(&a, ProbeOutcome::Up, window(0)).await;
        h.observe_window(&a, ProbeOutcome::Up, window(1)).await;
        settle().await;
        let row = h.row(&a).await.unwrap();
        assert_eq!(
            (row.verdict, row.successes, row.window_start_ms),
            (ProbeVerdict::Up, 2, window(1))
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }
}
