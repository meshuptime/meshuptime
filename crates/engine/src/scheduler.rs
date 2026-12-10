//! Local scheduling under bounded concurrency (spec §13).
//!
//! One task keeps every assigned monitor's next window in a `DelayQueue`: no task or thread
//! per monitor. Each window spawns one check, which needs a per-target permit and then a
//! global one; a check that cannot start within a quarter of its interval is recorded as a
//! `capacity` probe error (never as the target being down). A window whose previous check
//! is still running is skipped (an overrun). Checks report through a bounded channel, so a
//! slow consumer slows checking down instead of growing memory.
//!
//! A one-runner monitor (`round_robin`, `single`) has one phase for the whole mesh, so window
//! k is the same slot on every node. Every node in its rank keeps an entry, and at each due
//! time works out the owner of the window the entry was queued for from its latest candidate
//! view; only the owner runs the check. The others skip the window quietly (not an overrun).
//! Until the view has settled no node runs one-runner checks: a starting node that has not
//! classified its peers yet would otherwise see itself as the whole rank.

use futures::StreamExt;
use futures::future::BoxFuture;
use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
use meshuptime_domain::monitor::placement::{CandidateView, owner_of_window, rank};
use meshuptime_domain::monitor::{
    CheckSpec, MAX_PROBE_MESSAGE_CHARS, MonitorSpec, Observation, ProbeFailure, logical_id,
    monitor_phase_ms, next_window, phase_ms, window_index,
};
use meshuptime_observability::names;
use meshuptime_probe::{Failure, ProbeReport};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tokio_util::time::{DelayQueue, delay_queue};

/// Wall-clock milliseconds (injectable for tests).
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// A monitor this node should check, at a revision.
#[derive(Clone, Debug, PartialEq)]
pub struct Assignment {
    pub monitor_id: MonitorId,
    pub revision_id: RevisionId,
    pub spec: Arc<MonitorSpec>,
}

/// One finished check.
#[derive(Clone, Debug)]
pub struct ObservationEvent {
    pub observation: Observation,
    pub assignment: Assignment,
}

/// Runs one check of a spec under its own deadline.
pub trait Checker: Send + Sync {
    fn check<'a>(&'a self, spec: &'a MonitorSpec) -> BoxFuture<'a, ProbeReport>;
}

/// What per-target limits count: the host a check connects to.
pub fn target_key(spec: &MonitorSpec) -> String {
    match &spec.check {
        CheckSpec::Http(h) => url::Url::parse(&h.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_else(|| h.url.clone()),
        CheckSpec::Tcp(t) => t.host.to_ascii_lowercase(),
        CheckSpec::Tls(t) => t.host.to_ascii_lowercase(),
        CheckSpec::Dns(d) => format!("dns:{}", d.name.to_ascii_lowercase()),
        CheckSpec::Heartbeat(_) => String::new(),
    }
}

#[derive(Clone, Debug)]
pub struct SchedulerConfig {
    pub node_id: NodeId,
    pub max_concurrent_checks: usize,
    pub per_target_concurrency: usize,
}

#[derive(Debug, Default)]
pub struct SchedulerStats {
    pub started: AtomicU64,
    pub completed: AtomicU64,
    pub overruns: AtomicU64,
    pub capacity_timeouts: AtomicU64,
    /// One-runner windows this node skipped: another node owns them, or the view is unsettled.
    pub not_owner: AtomicU64,
    pub in_flight: AtomicU64,
}

/// Clears a monitor's running flag however its check ends (a panic included), so one bad
/// check never stops the monitor on this node.
struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct InFlightGuard(Arc<SchedulerStats>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Entry {
    assignment: Assignment,
    phase: i64,
    interval_ms: i64,
    window: i64,
    key: delay_queue::Key,
    running: Arc<AtomicBool>,
}

pub struct Scheduler {
    cfg: SchedulerConfig,
    checker: Arc<dyn Checker>,
    sink: mpsc::Sender<ObservationEvent>,
    now: Clock,
    stats: Arc<SchedulerStats>,
}

impl Scheduler {
    pub fn new(
        cfg: SchedulerConfig,
        checker: Arc<dyn Checker>,
        sink: mpsc::Sender<ObservationEvent>,
        now: Clock,
    ) -> Scheduler {
        Scheduler {
            cfg,
            checker,
            sink,
            now,
            stats: Arc::new(SchedulerStats::default()),
        }
    }

    pub fn stats(&self) -> Arc<SchedulerStats> {
        self.stats.clone()
    }

    /// Runs until `cancel`. `candidates` is read at each one-runner window's due time.
    pub async fn run(
        self,
        mut assignments: watch::Receiver<Vec<Assignment>>,
        candidates: watch::Receiver<CandidateView>,
        cancel: CancellationToken,
    ) {
        let global = Arc::new(Semaphore::new(self.cfg.max_concurrent_checks.max(1)));
        let mut targets: HashMap<String, Arc<Semaphore>> = HashMap::new();
        let mut entries: HashMap<MonitorId, Entry> = HashMap::new();
        let mut queue: DelayQueue<MonitorId> = DelayQueue::new();
        let mut tasks: JoinSet<()> = JoinSet::new();
        let initial = assignments.borrow_and_update().clone();
        self.reconcile(&initial, &mut entries, &mut queue, &mut targets);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                changed = assignments.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let wanted = assignments.borrow_and_update().clone();
                    self.reconcile(&wanted, &mut entries, &mut queue, &mut targets);
                }
                Some(expired) = queue.next(), if !queue.is_empty() => {
                    let id = expired.into_inner();
                    self.due(
                        id,
                        &candidates,
                        &mut entries,
                        &mut queue,
                        &mut targets,
                        &global,
                        &mut tasks,
                    );
                }
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        // In-flight checks get five seconds to finish, then are dropped.
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while tasks.join_next().await.is_some() {}
        })
        .await;
        tasks.abort_all();
    }

    fn at(&self, window_ms: i64) -> tokio::time::Instant {
        let wait = u64::try_from(window_ms - (self.now)()).unwrap_or(0);
        tokio::time::Instant::now() + Duration::from_millis(wait)
    }

    fn reconcile(
        &self,
        wanted: &[Assignment],
        entries: &mut HashMap<MonitorId, Entry>,
        queue: &mut DelayQueue<MonitorId>,
        targets: &mut HashMap<String, Arc<Semaphore>>,
    ) {
        let now = (self.now)();
        let wanted: Vec<&Assignment> = wanted
            .iter()
            .filter(|a| !matches!(a.spec.check, CheckSpec::Heartbeat(_)) && a.spec.enabled)
            .collect();
        let ids: HashSet<MonitorId> = wanted.iter().map(|a| a.monitor_id).collect();
        entries.retain(|id, entry| {
            let keep = ids.contains(id);
            if !keep {
                queue.remove(&entry.key);
            }
            keep
        });
        for a in wanted {
            let interval_ms = i64::from(a.spec.interval_secs.max(1)) * 1000;
            // One-runner windows are shared by the mesh; the others are spread per node.
            let phase = if a.spec.policy.one_runner() {
                monitor_phase_ms(a.monitor_id, interval_ms)
            } else {
                phase_ms(a.monitor_id, self.cfg.node_id, interval_ms)
            };
            match entries.get_mut(&a.monitor_id) {
                Some(entry) if entry.assignment == *a => {}
                Some(entry) => {
                    entry.assignment = a.clone();
                    if entry.interval_ms != interval_ms || entry.phase != phase {
                        entry.interval_ms = interval_ms;
                        entry.phase = phase;
                        entry.window = next_window(phase, interval_ms, now);
                        queue.reset_at(&entry.key, self.at(entry.window));
                    }
                }
                None => {
                    let window = next_window(phase, interval_ms, now);
                    let key = queue.insert_at(a.monitor_id, self.at(window));
                    entries.insert(
                        a.monitor_id,
                        Entry {
                            assignment: a.clone(),
                            phase,
                            interval_ms,
                            window,
                            key,
                            running: Arc::new(AtomicBool::new(false)),
                        },
                    );
                }
            }
        }
        let keys: HashSet<String> = entries
            .values()
            .map(|e| target_key(&e.assignment.spec))
            .collect();
        targets.retain(|k, _| keys.contains(k));
    }

    /// Whether this node runs the one-runner window starting at `window`: it owns the window
    /// in a settled view. Decided by the window the check was queued for, never by the time
    /// it is released, so a late check keeps its window's owner.
    fn owns(
        &self,
        entry: &Entry,
        window: i64,
        candidates: &watch::Receiver<CandidateView>,
    ) -> bool {
        let view = candidates.borrow();
        if !view.settled {
            return false;
        }
        let spec = &entry.assignment.spec;
        let ranked = rank(
            entry.assignment.monitor_id,
            spec.check.monitor_type(),
            &view.nodes,
        );
        let k = window_index(entry.phase, entry.interval_ms, window);
        owner_of_window(&spec.policy, &ranked, k) == Some(self.cfg.node_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn due(
        &self,
        id: MonitorId,
        candidates: &watch::Receiver<CandidateView>,
        entries: &mut HashMap<MonitorId, Entry>,
        queue: &mut DelayQueue<MonitorId>,
        targets: &mut HashMap<String, Arc<Semaphore>>,
        global: &Arc<Semaphore>,
        tasks: &mut JoinSet<()>,
    ) {
        let Some(entry) = entries.get_mut(&id) else {
            return;
        };
        let window = entry.window;
        let now = (self.now)();
        // The next window; after a stall, the next one from now (missed windows are not replayed).
        let mut next = window + entry.interval_ms;
        if next <= now {
            next = next_window(entry.phase, entry.interval_ms, now);
        }
        entry.window = next;
        entry.key = queue.insert_at(id, self.at(next));
        if entry.assignment.spec.policy.one_runner() && !self.owns(entry, window, candidates) {
            self.stats.not_owner.fetch_add(1, Ordering::Relaxed);
            metrics::counter!(names::CHECKS_SKIPPED_TOTAL, "reason" => "not_owner").increment(1);
            return;
        }
        if entry.running.swap(true, Ordering::SeqCst) {
            self.stats.overruns.fetch_add(1, Ordering::Relaxed);
            metrics::counter!(names::CHECKS_SKIPPED_TOTAL, "reason" => "overrun").increment(1);
            return;
        }
        let assignment = entry.assignment.clone();
        let running = entry.running.clone();
        let interval_ms = entry.interval_ms;
        let key = target_key(&assignment.spec);
        let per_target = targets
            .entry(key)
            .or_insert_with(|| Arc::new(Semaphore::new(self.cfg.per_target_concurrency.max(1))))
            .clone();
        let global = global.clone();
        let checker = self.checker.clone();
        let sink = self.sink.clone();
        let now = self.now.clone();
        let stats = self.stats.clone();
        let node = self.cfg.node_id;
        tasks.spawn(async move {
            let _running = RunningGuard(running);
            let budget =
                Duration::from_millis(u64::try_from(interval_ms / 4).unwrap_or(0).max(1_000));
            let waiting = tokio::time::Instant::now();
            let permits = async {
                let target = per_target.acquire_owned().await.ok()?;
                let global = global.acquire_owned().await.ok()?;
                Some((target, global))
            };
            let (report, started_at) = match tokio::time::timeout(budget, permits).await {
                Ok(Some(permits)) => {
                    stats.started.fetch_add(1, Ordering::Relaxed);
                    stats.in_flight.fetch_add(1, Ordering::Relaxed);
                    let in_flight = InFlightGuard(stats.clone());
                    let started_at = now();
                    let timer = tokio::time::Instant::now();
                    let report = checker.check(&assignment.spec).await;
                    metrics::histogram!(
                        names::CHECK_DURATION_SECONDS,
                        "type" => assignment.spec.check.monitor_type().as_str()
                    )
                    .record(timer.elapsed().as_secs_f64());
                    drop(permits);
                    drop(in_flight);
                    (report, started_at)
                }
                _ => {
                    stats.capacity_timeouts.fetch_add(1, Ordering::Relaxed);
                    metrics::counter!(names::CHECKS_SKIPPED_TOTAL, "reason" => "capacity")
                        .increment(1);
                    let report = ProbeReport::failed(
                        Failure::probe(
                            ProbeFailure::Capacity,
                            format!(
                                "no check slot within {} ms (node at capacity)",
                                waiting.elapsed().as_millis()
                            ),
                        ),
                        None,
                        None,
                    );
                    (report, now())
                }
            };
            let mut message = report.message;
            if message.chars().count() > MAX_PROBE_MESSAGE_CHARS {
                message = message.chars().take(MAX_PROBE_MESSAGE_CHARS).collect();
            }
            let observation = Observation {
                id: logical_id(assignment.monitor_id, assignment.revision_id, node, window),
                monitor_id: assignment.monitor_id,
                revision_id: assignment.revision_id,
                window_start_ms: window,
                started_at_ms: started_at,
                outcome: report.outcome,
                latency_ms: report.latency_ms,
                status: report.status,
                message,
            };
            stats.completed.fetch_add(1, Ordering::Relaxed);
            metrics::counter!(
                names::CHECKS_TOTAL,
                "type" => assignment.spec.check.monitor_type().as_str(),
                "outcome" => observation.outcome.kind()
            )
            .increment(1);
            let _ = sink
                .send(ObservationEvent {
                    observation,
                    assignment,
                })
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
    use meshuptime_domain::monitor::placement::{Candidate, rank};
    use meshuptime_domain::monitor::{
        CheckSpec, MonitorSpec, MonitoringPolicy, ProbeFailure, ProbeOutcome, TcpCheck,
    };
    use meshuptime_domain::monitor::{MonitorType, monitor_phase_ms, window_index};
    use meshuptime_probe::ProbeReport;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::{mpsc, watch};
    use tokio_util::sync::CancellationToken;
    use uuid::Uuid;

    const BASE_MS: i64 = 1_800_000_000_000;

    /// Sleeps for the configured time per host, tracking concurrency.
    struct FakeChecker {
        busy_for: BTreeMap<String, Duration>,
        running: AtomicUsize,
        max_running: AtomicUsize,
        per_target: Mutex<BTreeMap<String, (usize, usize)>>,
        calls: AtomicUsize,
    }

    impl FakeChecker {
        fn new(busy_for: &[(&str, u64)]) -> Arc<FakeChecker> {
            Arc::new(FakeChecker {
                busy_for: busy_for
                    .iter()
                    .map(|(h, s)| (h.to_string(), Duration::from_secs(*s)))
                    .collect(),
                running: AtomicUsize::new(0),
                max_running: AtomicUsize::new(0),
                per_target: Mutex::new(BTreeMap::new()),
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl Checker for FakeChecker {
        fn check<'a>(&'a self, spec: &'a MonitorSpec) -> BoxFuture<'a, ProbeReport> {
            Box::pin(async move {
                let key = target_key(spec);
                self.calls.fetch_add(1, Ordering::SeqCst);
                let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_running.fetch_max(now, Ordering::SeqCst);
                {
                    let mut per = self.per_target.lock().unwrap();
                    let entry = per.entry(key.clone()).or_default();
                    entry.0 += 1;
                    entry.1 = entry.1.max(entry.0);
                }
                tokio::time::sleep(self.busy_for.get(&key).copied().unwrap_or_default()).await;
                self.per_target.lock().unwrap().get_mut(&key).unwrap().0 -= 1;
                self.running.fetch_sub(1, Ordering::SeqCst);
                ProbeReport::up(Duration::from_millis(5), None)
            })
        }
    }

    fn assignment(n: u128, host: &str, interval_secs: u32) -> Assignment {
        Assignment {
            monitor_id: MonitorId::from_uuid(Uuid::from_u128(n)),
            revision_id: RevisionId::from_uuid(Uuid::from_u128(1000 + n)),
            spec: Arc::new(MonitorSpec {
                name: format!("m{n}"),
                check: CheckSpec::Tcp(TcpCheck {
                    host: host.into(),
                    port: 443,
                }),
                interval_secs,
                timeout_ms: 5_000,
                enabled: true,
                policy: MonitoringPolicy::AllEligible,
                health: Default::default(),
            }),
        }
    }

    struct Harness {
        events: mpsc::Receiver<ObservationEvent>,
        assignments: watch::Sender<Vec<Assignment>>,
        candidates: watch::Sender<CandidateView>,
        /// Added to the wall clock: moves `now` without moving tokio's timers.
        skew: Arc<AtomicI64>,
        cancel: CancellationToken,
        task: tokio::task::JoinHandle<()>,
        stats: Arc<SchedulerStats>,
    }

    fn me() -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(77))
    }

    fn start(
        checker: Arc<FakeChecker>,
        global: usize,
        per_target: usize,
        initial: Vec<Assignment>,
    ) -> Harness {
        start_at(
            BASE_MS,
            me(),
            CandidateView::default(),
            checker,
            global,
            per_target,
            initial,
        )
    }

    /// A scheduler on node `node` whose wall clock reads `base` when the test starts.
    fn start_at(
        base: i64,
        node: NodeId,
        view: CandidateView,
        checker: Arc<FakeChecker>,
        global: usize,
        per_target: usize,
        initial: Vec<Assignment>,
    ) -> Harness {
        let started = tokio::time::Instant::now();
        let skew = Arc::new(AtomicI64::new(0));
        let now: Clock = {
            let skew = skew.clone();
            Arc::new(move || {
                base + i64::try_from(started.elapsed().as_millis()).unwrap()
                    + skew.load(Ordering::SeqCst)
            })
        };
        let (sink, events) = mpsc::channel(10_000);
        let (assignments, rx) = watch::channel(initial);
        let (candidates, view) = watch::channel(view);
        let cancel = CancellationToken::new();
        let scheduler = Scheduler::new(
            SchedulerConfig {
                node_id: node,
                max_concurrent_checks: global,
                per_target_concurrency: per_target,
            },
            checker,
            sink,
            now,
        );
        let stats = scheduler.stats();
        let task = tokio::spawn(scheduler.run(rx, view, cancel.clone()));
        Harness {
            events,
            assignments,
            candidates,
            skew,
            cancel,
            task,
            stats,
        }
    }

    fn drain(events: &mut mpsc::Receiver<ObservationEvent>) -> Vec<ObservationEvent> {
        let mut out = Vec::new();
        while let Ok(e) = events.try_recv() {
            out.push(e);
        }
        out
    }

    #[tokio::test(start_paused = true)]
    async fn checks_run_once_per_window_with_stable_phase() {
        let mut h = start(
            FakeChecker::new(&[]),
            8,
            2,
            vec![assignment(1, "a.example", 60)],
        );
        tokio::time::sleep(Duration::from_secs(5 * 60 + 1)).await;
        let events = drain(&mut h.events);
        assert!((5..=6).contains(&events.len()), "{}", events.len());
        let windows: Vec<i64> = events
            .iter()
            .map(|e| e.observation.window_start_ms)
            .collect();
        for pair in windows.windows(2) {
            assert_eq!(pair[1] - pair[0], 60_000);
        }
        let phase = windows[0].rem_euclid(60_000);
        let node = NodeId::from_uuid(Uuid::from_u128(77));
        assert_eq!(
            phase,
            meshuptime_domain::monitor::phase_ms(events[0].observation.monitor_id, node, 60_000)
        );
        let ids: std::collections::BTreeSet<_> = events.iter().map(|e| e.observation.id).collect();
        assert_eq!(ids.len(), events.len());
        // Each check starts at its window start.
        for e in &events {
            assert!(e.observation.started_at_ms - e.observation.window_start_ms < 1_000);
        }
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn global_and_per_target_limits_hold() {
        let checker = FakeChecker::new(&[("busy.example", 4), ("other.example", 4)]);
        let mut monitors: Vec<Assignment> =
            (0..8).map(|n| assignment(n, "busy.example", 10)).collect();
        monitors.extend((8..12).map(|n| assignment(n, "other.example", 10)));
        let mut h = start(checker.clone(), 3, 2, monitors);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(checker.max_running.load(Ordering::SeqCst) <= 3);
        assert!(checker.max_running.load(Ordering::SeqCst) >= 2);
        for (_, max) in checker.per_target.lock().unwrap().values() {
            assert!(*max <= 2, "per-target limit exceeded: {max}");
        }
        assert!(!drain(&mut h.events).is_empty());
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_without_capacity_in_time_is_a_probe_error() {
        // One slot, held by a check that outlasts the test once it starts, so the other
        // monitor's later windows cannot start within a quarter of their 60 s interval.
        let checker = FakeChecker::new(&[("slow.example", 600)]);
        let mut h = start(
            checker,
            1,
            1,
            vec![
                assignment(1, "slow.example", 60),
                assignment(2, "fast.example", 60),
            ],
        );
        tokio::time::sleep(Duration::from_secs(130)).await;
        let events = drain(&mut h.events);
        let capacity = events
            .iter()
            .filter(|e| e.observation.outcome == ProbeOutcome::ProbeError(ProbeFailure::Capacity))
            .count();
        assert!(capacity >= 1, "{events:?}");
        assert!(h.stats.capacity_timeouts.load(Ordering::SeqCst) >= 1);
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_overrunning_check_skips_its_next_window() {
        let checker = FakeChecker::new(&[("slow.example", 25)]);
        let mut h = start(
            checker.clone(),
            4,
            2,
            vec![assignment(1, "slow.example", 10)],
        );
        tokio::time::sleep(Duration::from_secs(61)).await;
        let runs = checker.calls.load(Ordering::SeqCst);
        // Without skipping there would be six overlapping checks.
        assert!((2..=3).contains(&runs), "{runs}");
        assert!(h.stats.overruns.load(Ordering::SeqCst) >= 3);
        drain(&mut h.events);
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn revision_change_reschedules_and_removal_stops() {
        let mut h = start(
            FakeChecker::new(&[]),
            4,
            2,
            vec![assignment(1, "a.example", 10)],
        );
        tokio::time::sleep(Duration::from_secs(25)).await;
        drain(&mut h.events);
        let mut edited = assignment(1, "a.example", 10);
        edited.revision_id = RevisionId::from_uuid(Uuid::from_u128(5555));
        h.assignments.send(vec![edited]).unwrap();
        tokio::time::sleep(Duration::from_secs(25)).await;
        let events = drain(&mut h.events);
        assert!(!events.is_empty());
        assert!(
            events
                .iter()
                .all(|e| e.observation.revision_id == RevisionId::from_uuid(Uuid::from_u128(5555)))
        );
        h.assignments.send(vec![]).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        drain(&mut h.events);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(
            drain(&mut h.events).is_empty(),
            "a removed monitor kept running"
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    /// Panics on its first check, then succeeds.
    struct PanicsOnce(AtomicUsize);

    impl Checker for PanicsOnce {
        fn check<'a>(&'a self, _spec: &'a MonitorSpec) -> BoxFuture<'a, ProbeReport> {
            Box::pin(async move {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    panic!("a bug in a probe");
                }
                ProbeReport::up(Duration::from_millis(1), None)
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_check_does_not_stop_its_monitor() {
        let checker = Arc::new(PanicsOnce(AtomicUsize::new(0)));
        let now: Clock = {
            let started = tokio::time::Instant::now();
            Arc::new(move || BASE_MS + i64::try_from(started.elapsed().as_millis()).unwrap())
        };
        let (sink, mut events) = mpsc::channel(100);
        let (_tx, rx) = watch::channel(vec![assignment(1, "a.example", 10)]);
        let cancel = CancellationToken::new();
        let scheduler = Scheduler::new(
            SchedulerConfig {
                node_id: NodeId::from_uuid(Uuid::from_u128(77)),
                max_concurrent_checks: 4,
                per_target_concurrency: 2,
            },
            checker.clone(),
            sink,
            now,
        );
        let (_view_tx, view) = watch::channel(CandidateView::default());
        let task = tokio::spawn(scheduler.run(rx, view, cancel.clone()));
        tokio::time::sleep(Duration::from_secs(61)).await;
        assert!(
            checker.0.load(Ordering::SeqCst) >= 5,
            "the monitor stopped after the panic"
        );
        assert!(!drain(&mut events).is_empty());
        cancel.cancel();
        task.await.unwrap();
    }

    fn one_runner(n: u128, policy: MonitoringPolicy, interval_secs: u32) -> Assignment {
        let mut a = assignment(n, "a.example", interval_secs);
        let mut spec = (*a.spec).clone();
        spec.policy = policy;
        a.spec = Arc::new(spec);
        a
    }

    fn nodes(ids: &[u128]) -> Vec<NodeId> {
        ids.iter()
            .map(|n| NodeId::from_uuid(Uuid::from_u128(*n)))
            .collect()
    }

    fn view(nodes: &[NodeId], settled: bool) -> CandidateView {
        CandidateView {
            nodes: nodes
                .iter()
                .map(|id| Candidate {
                    node_id: *id,
                    region: "eu".into(),
                    weight: 1,
                    types: MonitorType::ALL.into_iter().collect(),
                    rotation: true,
                })
                .collect(),
            settled,
        }
    }

    /// A wall-clock start 1 s before the first window of `a` whose index is a multiple of
    /// `every`, and that window's start: with `every` the size of the rank, the windows from
    /// there belong to rank positions 0, 1, 2, …
    fn before_aligned_window(a: &Assignment, every: i64) -> (i64, i64) {
        let interval = i64::from(a.spec.interval_secs) * 1000;
        let phase = monitor_phase_ms(a.monitor_id, interval);
        let mut k = window_index(phase, interval, BASE_MS) + 1;
        k += (every - k.rem_euclid(every)) % every;
        let first = phase + k * interval;
        (first - 1_000, first)
    }

    fn windows(events: &mut mpsc::Receiver<ObservationEvent>) -> Vec<i64> {
        drain(events)
            .iter()
            .map(|e| e.observation.window_start_ms)
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn round_robin_runs_only_owned_windows() {
        let a = one_runner(1, MonitoringPolicy::RoundRobin, 10);
        let v = view(&nodes(&[1, 2, 3]), true);
        let ranked = rank(a.monitor_id, MonitorType::Tcp, &v.nodes);
        let (base, first) = before_aligned_window(&a, 3);
        // Second in the rank: of the six windows from `first`, this node owns 1 and 4.
        let mut h = start_at(base, ranked[1], v, FakeChecker::new(&[]), 8, 2, vec![a]);
        tokio::time::sleep(Duration::from_millis(1_000 + 5 * 10_000 + 5_000)).await;
        assert_eq!(windows(&mut h.events), vec![first + 10_000, first + 40_000]);
        assert_eq!(h.stats.not_owner.load(Ordering::SeqCst), 4);
        // Windows owned by other nodes are not overruns.
        assert_eq!(h.stats.overruns.load(Ordering::SeqCst), 0);
        assert_eq!(h.stats.started.load(Ordering::SeqCst), 2);
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn owner_is_decided_by_window_not_start_time() {
        let a = one_runner(1, MonitoringPolicy::RoundRobin, 10);
        let v = view(&nodes(&[1, 2, 3]), true);
        let ranked = rank(a.monitor_id, MonitorType::Tcp, &v.nodes);
        let (base, first) = before_aligned_window(&a, 3);
        // Window k (`first`) is rank[0]'s, window k + 1 is rank[1]'s.
        for (me, runs) in [(ranked[0], true), (ranked[1], false)] {
            let mut h = start_at(
                base,
                me,
                v.clone(),
                FakeChecker::new(&[]),
                8,
                2,
                vec![a.clone()],
            );
            // Window k is queued; then the wall clock jumps, so its check is released 4 s
            // into window k + 1.
            tokio::time::sleep(Duration::from_millis(500)).await;
            h.skew.store(14_000, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            let ran = windows(&mut h.events);
            if runs {
                assert_eq!(ran, vec![first], "the owner of window k skipped it");
            } else {
                assert!(ran.is_empty(), "ran window k it does not own: {ran:?}");
                assert_eq!(h.stats.not_owner.load(Ordering::SeqCst), 1);
            }
            h.cancel.cancel();
            h.task.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn single_node_round_robin_runs_every_window() {
        let a = one_runner(1, MonitoringPolicy::RoundRobin, 10);
        let (base, first) = before_aligned_window(&a, 1);
        let mut h = start_at(
            base,
            me(),
            view(&[me()], true),
            FakeChecker::new(&[]),
            8,
            2,
            vec![a],
        );
        tokio::time::sleep(Duration::from_millis(1_000 + 5 * 10_000 + 5_000)).await;
        let expected: Vec<i64> = (0..6).map(|j| first + j * 10_000).collect();
        assert_eq!(windows(&mut h.events), expected);
        assert_eq!(h.stats.not_owner.load(Ordering::SeqCst), 0);
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn single_runs_only_on_the_top_node() {
        let a = one_runner(1, MonitoringPolicy::Single, 10);
        let v = view(&nodes(&[1, 2, 3]), true);
        let ranked = rank(a.monitor_id, MonitorType::Tcp, &v.nodes);
        let (base, first) = before_aligned_window(&a, 1);
        for (me, expected) in [
            (ranked[0], vec![first, first + 10_000, first + 20_000]),
            (ranked[1], vec![]),
        ] {
            let mut h = start_at(
                base,
                me,
                v.clone(),
                FakeChecker::new(&[]),
                8,
                2,
                vec![a.clone()],
            );
            tokio::time::sleep(Duration::from_millis(1_000 + 2 * 10_000 + 5_000)).await;
            assert_eq!(windows(&mut h.events), expected);
            h.cancel.cancel();
            h.task.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_policy_switch_realigns_the_windows() {
        let all = assignment(1, "a.example", 10);
        let rr = one_runner(1, MonitoringPolicy::RoundRobin, 10);
        let per_node = meshuptime_domain::monitor::phase_ms(all.monitor_id, me(), 10_000);
        let shared = monitor_phase_ms(all.monitor_id, 10_000);
        assert_ne!(per_node, shared, "pick a monitor whose phases differ");
        let mut h = start_at(
            BASE_MS,
            me(),
            view(&[me()], true),
            FakeChecker::new(&[]),
            8,
            2,
            vec![all.clone()],
        );
        let phases = |windows: Vec<i64>| -> Vec<i64> {
            windows.iter().map(|w| w.rem_euclid(10_000)).collect()
        };
        for (assignment, phase) in [(all.clone(), per_node), (rr, shared), (all, per_node)] {
            h.assignments.send(vec![assignment]).unwrap();
            tokio::time::sleep(Duration::from_secs(25)).await;
            let ran = phases(windows(&mut h.events));
            assert!(ran.len() >= 2, "{ran:?}");
            assert!(ran.iter().all(|p| *p == phase), "{ran:?} not at {phase}");
        }
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn unsettled_view_defers_one_runner_monitors() {
        let rr = one_runner(1, MonitoringPolicy::RoundRobin, 10);
        let all = assignment(2, "b.example", 10);
        // This node is the whole rank, but liveness has not classified its peers yet.
        let v = view(&[me()], false);
        let mut h = start_at(
            BASE_MS,
            me(),
            v.clone(),
            FakeChecker::new(&[]),
            8,
            2,
            vec![rr.clone(), all.clone()],
        );
        tokio::time::sleep(Duration::from_secs(35)).await;
        let events = drain(&mut h.events);
        assert!(events.len() >= 3, "{}", events.len());
        assert!(
            events
                .iter()
                .all(|e| e.observation.monitor_id == all.monitor_id),
            "a one-runner check started before the view settled"
        );
        assert!(h.stats.not_owner.load(Ordering::SeqCst) >= 3);
        assert_eq!(h.stats.overruns.load(Ordering::SeqCst), 0);
        // Settled: the one-runner monitor runs.
        h.candidates
            .send(CandidateView { settled: true, ..v })
            .unwrap();
        tokio::time::sleep(Duration::from_secs(25)).await;
        let events = drain(&mut h.events);
        assert!(
            events
                .iter()
                .any(|e| e.observation.monitor_id == rr.monitor_id)
        );
        h.cancel.cancel();
        h.task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_stops_promptly() {
        let checker = FakeChecker::new(&[("stuck.example", 3_600)]);
        let h = start(checker, 4, 2, vec![assignment(1, "stuck.example", 10)]);
        tokio::time::sleep(Duration::from_secs(12)).await;
        let cancelled_at = tokio::time::Instant::now();
        h.cancel.cancel();
        h.task.await.unwrap();
        assert!(cancelled_at.elapsed() <= Duration::from_secs(6));
    }
}
