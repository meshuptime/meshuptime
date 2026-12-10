//! The incident reconciler (design Part A §A2–A3): turns each owned monitor's health into
//! automatic incidents.
//!
//! Every node runs one. On each health snapshot it takes the monitors whose rendezvous owner,
//! among the nodes it sees as candidates plus itself, is this node; for each it [`decide`]s
//! from the snapshot and the incident projection, and writes the result as incident rows.
//! Everything a decision reads is replicated (the fold, the events' clocks) except how long the
//! monitor has been operational or down, which every node's watcher tracks itself, so a change
//! of owner needs no hand-over.
//!
//! Nothing is decided until the projection has completed one full load: before that, an
//! incident not read yet would look absent.
//!
//! A failed write is logged and counted, and nothing is retried here: the next snapshot
//! decides again from what the projection holds. An `Open` whose outcome is unknown may have
//! been written; if so, the next decision (before the projection sees the row) opens a second
//! incident. A projection that lags the rows (a new owner that has not read them yet) can do
//! the same. Once both incidents are visible the merge rule folds the later one into the
//! earlier, as for duplicates opened on two sides of a partition.

use async_trait::async_trait;
use meshuptime_application::{
    Clock, HealthSnapshot, IdGenerator, IncidentProjection, WatchedHealth,
};
use meshuptime_domain::ids::{IncidentId, MonitorId, NodeId, PrincipalId};
use meshuptime_domain::incident::{
    Detected, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, IncidentState,
    Lifecycle, Resolution, ResolvedBy, canonical, merged_event, next_incident_clock,
};
use meshuptime_domain::monitor::{Author, HealthState};
use meshuptime_domain::rendezvous::owner;
use meshuptime_domain::time::{TimestampMs, next_clock};
use meshuptime_observability::names;
use meshuptime_storage::{AlertingState, AlertingWrite, pack_alerting, validate_alerting_batch};
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The most monitors one snapshot writes for; the rest wait for the next snapshot.
pub const MAX_MONITORS_PER_PASS: usize = 100;

/// How long health must hold before the owner acts (the `[incidents]` settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IncidentConfig {
    /// A provisional incident still down this long after its episode began is confirmed.
    pub confirm_secs: u32,
    /// Operational this long resolves the unresolved incident.
    pub resolve_secs: u32,
    /// An outage within this long of an automatic resolve reopens that incident.
    pub reopen_secs: u32,
}

impl Default for IncidentConfig {
    fn default() -> IncidentConfig {
        IncidentConfig {
            confirm_secs: 60,
            resolve_secs: 120,
            reopen_secs: 600,
        }
    }
}

/// One change the owner writes for a monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// A new provisional incident (`detected`).
    Open,
    Reopen(IncidentId),
    Confirm(IncidentId),
    Resolve(IncidentId),
    /// `dup` is a duplicate of the canonical `into`.
    Merge {
        dup: IncidentId,
        into: IncidentId,
    },
}

fn ms(secs: u32) -> i64 {
    i64::from(secs) * 1000
}

/// What the owner of a monitor writes, given its health and the monitor's automatic incidents
/// (`IncidentProjection::incidents_of`). Pure: every owner that sees the same rows decides the
/// same.
///
/// 1. More than one unresolved (provisional or open) automatic incident: every one but the
///    [`canonical`] one is merged into it, whatever the health. The canonical one is "the
///    unresolved incident" below.
/// 2. `down`: with no unresolved incident, reopen the one most recently resolved
///    automatically within `reopen_secs` once the monitor has been down for `confirm_secs`
///    (until then nothing is written), and open one at once when there is none to reopen; a
///    provisional incident is confirmed once both its episode began and the monitor went down
///    (in its current run of down ticks) `confirm_secs` ago, so a flapping monitor or a gap of
///    missing data never confirms.
/// 3. `operational` since `resolve_secs` ago, and for `resolve_secs` since the incident's
///    episode began (its detection or latest reopen): the unresolved incident is resolved. A
///    person's reopen on a healthy monitor so holds for `resolve_secs` instead of being undone
///    by the next snapshot.
/// 4. `unknown`, `paused`, `maintenance`, `degraded`: nothing else.
pub fn decide(
    watched: &WatchedHealth,
    incidents: &[(IncidentIdentity, IncidentState)],
    now_ms: i64,
    cfg: &IncidentConfig,
) -> Vec<Decision> {
    let automatic = incidents
        .iter()
        .filter(|(identity, _)| identity.kind == IncidentKind::Auto);
    let unresolved: Vec<&(IncidentIdentity, IncidentState)> = automatic
        .clone()
        .filter(|(_, state)| matches!(state.lifecycle, Lifecycle::Provisional | Lifecycle::Open))
        .collect();
    let current = canonical(incidents).and_then(|id| {
        unresolved
            .iter()
            .find(|(i, _)| i.incident_id == id)
            .copied()
    });

    let mut decisions: Vec<Decision> = Vec::new();
    if let Some((into, _)) = current {
        decisions.extend(
            unresolved
                .iter()
                .filter(|(dup, _)| dup.incident_id != into.incident_id)
                .map(|(dup, _)| Decision::Merge {
                    dup: dup.incident_id,
                    into: into.incident_id,
                }),
        );
    }

    // At least confirm_secs have passed since `from`.
    let lasted = |from: i64| now_ms.saturating_sub(from) >= ms(cfg.confirm_secs);
    let down_since = watched.down_since_ms;
    match (watched.health.state, current) {
        (HealthState::Down, None) => {
            let window_start = now_ms.saturating_sub(ms(cfg.reopen_secs));
            let reopen = automatic
                .filter(|(_, s)| {
                    s.lifecycle == Lifecycle::Resolved && s.resolved_by == Some(ResolvedBy::Auto)
                })
                .filter_map(|(i, s)| Some((s.resolved_at?, i.opened_at, i.incident_id)))
                .filter(|(resolved_at, _, _)| resolved_at.0 >= window_start)
                .max()
                .map(|(_, _, id)| id);
            match reopen {
                None => decisions.push(Decision::Open),
                Some(id) if down_since.is_some_and(lasted) => {
                    decisions.push(Decision::Reopen(id));
                }
                Some(_) => {}
            }
        }
        (HealthState::Down, Some((identity, state))) => {
            let due = match (state.episode_started_at, down_since) {
                (Some(episode), Some(down)) => lasted(episode.0.max(down)),
                _ => false,
            };
            if state.lifecycle == Lifecycle::Provisional && due {
                decisions.push(Decision::Confirm(identity.incident_id));
            }
        }
        (HealthState::Operational, Some((identity, state))) => {
            // Operational counts from the current episode at the earliest, so a person's
            // reopen of an incident whose monitor is healthy holds for resolve_secs.
            let held = watched.operational_since_ms.is_some_and(|since| {
                let from = state.episode_started_at.map_or(since, |e| since.max(e.0));
                from <= now_ms.saturating_sub(ms(cfg.resolve_secs))
            });
            if held {
                decisions.push(Decision::Resolve(identity.incident_id));
            }
        }
        (
            HealthState::Operational
            | HealthState::Unknown
            | HealthState::Paused
            | HealthState::Maintenance
            | HealthState::Degraded,
            _,
        ) => {}
    }
    decisions
}

/// The nodes that may own a monitor's incidents, as this node sees them.
#[async_trait]
pub trait OwnerSource: Send + Sync {
    /// Nodes seen alive or suspect that run schema 5 or later. The reconciler adds itself.
    async fn candidates(&self) -> Vec<NodeId>;
}

pub struct Reconciler {
    store: Arc<dyn AlertingState>,
    projection: Arc<IncidentProjection>,
    owners: Arc<dyn OwnerSource>,
    me: NodeId,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    cfg: IncidentConfig,
}

impl Reconciler {
    pub fn new(
        store: Arc<dyn AlertingState>,
        projection: Arc<IncidentProjection>,
        owners: Arc<dyn OwnerSource>,
        me: NodeId,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
        cfg: IncidentConfig,
    ) -> Reconciler {
        Reconciler {
            store,
            projection,
            owners,
            me,
            clock,
            ids,
            cfg,
        }
    }

    /// Reconciles the current snapshot and then every new one, until `cancel` fires or the
    /// watcher is gone.
    pub async fn run(
        self: Arc<Self>,
        mut snapshots: watch::Receiver<Arc<HealthSnapshot>>,
        cancel: CancellationToken,
    ) {
        loop {
            let snapshot = snapshots.borrow_and_update().clone();
            self.reconcile(&snapshot).await;
            tokio::select! {
                () = cancel.cancelled() => break,
                changed = snapshots.changed() => if changed.is_err() { break },
            }
        }
    }

    /// One pass: decides and writes for the monitors of `snapshot` this node owns, at most
    /// [`MAX_MONITORS_PER_PASS`] of them with something to write. Skipped until the
    /// projection has loaded: an incident it has not read yet would look absent, and a new
    /// one would be opened where the old one should reopen.
    pub async fn reconcile(&self, snapshot: &HealthSnapshot) {
        if !self.projection.is_loaded() {
            metrics::counter!(names::RECONCILE_SKIPPED_TOTAL).increment(1);
            tracing::debug!("incident projection not loaded yet; skipping a health snapshot");
            return;
        }
        let mut candidates = self.owners.candidates().await;
        candidates.push(self.me);
        let now = self.clock.now();
        let mut acted = 0;
        for (monitor, watched) in &snapshot.monitors {
            if acted == MAX_MONITORS_PER_PASS {
                break;
            }
            let key = monitor.as_uuid();
            if owner(key.as_bytes(), &candidates) != Some(self.me) {
                continue;
            }
            let incidents = self.projection.incidents_of(*monitor);
            let decisions = decide(watched, &incidents, now.0, &self.cfg);
            if decisions.is_empty() {
                continue;
            }
            acted += 1;
            if let Err(error) = self
                .write(*monitor, watched, &incidents, &decisions, now)
                .await
            {
                metrics::counter!(names::RECONCILE_ERRORS_TOTAL).increment(1);
                tracing::warn!(
                    monitor = %monitor,
                    %error,
                    "writing automatic incident changes failed; the next snapshot decides again"
                );
            }
        }
    }

    fn author(&self) -> Author {
        Author {
            node_id: self.me,
            principal: PrincipalId::system(),
        }
    }

    /// The row a decision writes.
    fn plan(
        &self,
        monitor: MonitorId,
        watched: &WatchedHealth,
        incidents: &[(IncidentIdentity, IncidentState)],
        decision: Decision,
        now: TimestampMs,
    ) -> Result<Planned, String> {
        let (id, change, transition) = match decision {
            Decision::Open => return self.open(monitor, watched, now),
            Decision::Merge { dup, into } => {
                let (identity, _) = incidents
                    .iter()
                    .find(|(i, _)| i.incident_id == dup)
                    .ok_or_else(|| format!("incident {dup} to merge is not among the monitor's"))?;
                return Ok(Planned {
                    identity: identity.clone(),
                    new: false,
                    event: merged_event(identity, into),
                    transition: "merged",
                });
            }
            Decision::Reopen(id) => (id, IncidentChange::Reopened(automatically()), "reopened"),
            Decision::Confirm(id) => (id, IncidentChange::Confirmed, "confirmed"),
            Decision::Resolve(id) => (id, IncidentChange::Resolved(automatically()), "resolved"),
        };
        let detail = self
            .projection
            .get(id)
            .ok_or_else(|| format!("incident {id} is not in the projection"))?;
        let clock = next_incident_clock(&detail.identity, &detail.events, now)
            .map_err(|e| format!("incident clock: {e}"))?;
        Ok(Planned {
            event: IncidentEvent {
                event_id: self.ids.incident_event_id(),
                incident_id: id,
                clock,
                change,
                author: self.author(),
                created_at: now,
            },
            identity: detail.identity,
            new: false,
            transition,
        })
    }

    /// A new provisional incident. Its `detected` row is the creator's initial row and takes
    /// the identity's own time (so `detected_at` is `opened_at`), before the slot a merge
    /// event of the incident takes (`opened_at + 1`).
    fn open(
        &self,
        monitor: MonitorId,
        watched: &WatchedHealth,
        now: TimestampMs,
    ) -> Result<Planned, String> {
        let identity = IncidentIdentity {
            incident_id: self.ids.incident_id(),
            kind: IncidentKind::Auto,
            monitor_id: Some(monitor),
            opened_at: now,
            created_by_node: self.me,
            created_by: PrincipalId::system(),
            created_op: None,
        };
        let clock = next_clock(None, now).map_err(|e| format!("incident clock: {e}"))?;
        let event = IncidentEvent {
            event_id: self.ids.incident_event_id(),
            incident_id: identity.incident_id,
            clock,
            change: IncidentChange::Detected(Detected {
                state: watched.health.state.as_str().to_string(),
                reason: DETECTED_REASON.to_string(),
            }),
            author: self.author(),
            created_at: now,
        };
        Ok(Planned {
            identity,
            new: true,
            event,
            transition: "opened",
        })
    }

    /// Plans every decision, then writes the rows in validated batches (nothing is written
    /// when any row would be rejected) and hands each written batch to the projection, so the
    /// next snapshot sees it.
    async fn write(
        &self,
        monitor: MonitorId,
        watched: &WatchedHealth,
        incidents: &[(IncidentIdentity, IncidentState)],
        decisions: &[Decision],
        now: TimestampMs,
    ) -> Result<(), String> {
        let planned = decisions
            .iter()
            .map(|d| self.plan(monitor, watched, incidents, *d, now))
            .collect::<Result<Vec<Planned>, String>>()?;
        let mut writes: Vec<AlertingWrite> = Vec::new();
        for p in &planned {
            if p.new {
                writes.push(AlertingWrite::InsertIncident(p.identity.clone()));
            }
            writes.push(AlertingWrite::InsertIncidentEvent(p.event.clone()));
        }
        let batches = pack_alerting(writes).map_err(|e| e.to_string())?;
        for batch in &batches {
            validate_alerting_batch(batch).map_err(|e| e.to_string())?;
        }
        for batch in batches {
            self.store
                .apply_alerting(&batch)
                .await
                .map_err(|e| e.to_string())?;
            for p in &planned {
                let written = batch.iter().any(|w| {
                    matches!(w, AlertingWrite::InsertIncidentEvent(e) if e.event_id == p.event.event_id)
                });
                if written {
                    self.projection
                        .observe(Some(p.identity.clone()), vec![p.event.clone()]);
                    metrics::counter!(names::INCIDENTS_TOTAL, "transition" => p.transition)
                        .increment(1);
                }
            }
        }
        Ok(())
    }
}

/// The `detected` reason: the monitor's health rule (or heartbeat window) found it down.
const DETECTED_REASON: &str = "rule_met";

fn automatically() -> Resolution {
    Resolution {
        by: ResolvedBy::Auto,
        message: None,
    }
}

/// One event to write, with its incident's identity (written too when `new`).
struct Planned {
    identity: IncidentIdentity,
    new: bool,
    event: IncidentEvent,
    /// The `transition` label it counts under.
    transition: &'static str,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use meshuptime_domain::ids::{IncidentEventId, RevisionId};
    use meshuptime_domain::incident::fold;
    use meshuptime_domain::monitor::{MonitorHealth, MonitorType};
    use meshuptime_domain::time::RevisionClock;
    use meshuptime_observability::{Metrics, build_recorder};
    use meshuptime_storage::memory::MemoryStore;
    use meshuptime_storage::{MAX_ALERTING_ROWS, StorageError};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    use uuid::Uuid;

    const T0: i64 = 1_800_000_000_000;
    const SEC: i64 = 1000;

    fn inc(n: u128) -> IncidentId {
        IncidentId::from_uuid(Uuid::from_u128(n))
    }

    fn mon(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn watched(state: HealthState) -> WatchedHealth {
        WatchedHealth {
            name: "db".into(),
            monitor_type: MonitorType::Tcp,
            revision_id: RevisionId::from_uuid(Uuid::from_u128(1)),
            health: MonitorHealth {
                state,
                reason: None,
                counted: 0,
                failing: 0,
                probes: Vec::new(),
                last_run: None,
            },
            operational_since_ms: None,
            down_since_ms: None,
        }
    }

    fn down_since(at: i64) -> WatchedHealth {
        WatchedHealth {
            down_since_ms: Some(at),
            ..watched(HealthState::Down)
        }
    }

    /// Down since T0 (in the decision table, where T0 is now: it has just gone down).
    fn down() -> WatchedHealth {
        down_since(T0)
    }

    fn operational_since(at: i64) -> WatchedHealth {
        WatchedHealth {
            operational_since_ms: Some(at),
            ..watched(HealthState::Operational)
        }
    }

    fn identity(n: u128, kind: IncidentKind, opened_at: i64) -> IncidentIdentity {
        IncidentIdentity {
            incident_id: inc(n),
            kind,
            monitor_id: (kind == IncidentKind::Auto).then(|| mon(1)),
            opened_at: TimestampMs(opened_at),
            created_by_node: node(7),
            created_by: PrincipalId::system(),
            created_op: None,
        }
    }

    /// Incident `n`'s events: `changes`, each at its clock.
    fn events(n: u128, changes: &[(i64, IncidentChange)]) -> Vec<IncidentEvent> {
        changes
            .iter()
            .enumerate()
            .map(|(i, (clock, change))| IncidentEvent {
                event_id: IncidentEventId::from_uuid(Uuid::from_u128((n << 16) + i as u128)),
                incident_id: inc(n),
                clock: RevisionClock(*clock),
                change: change.clone(),
                author: Author {
                    node_id: node(7),
                    principal: PrincipalId::system(),
                },
                created_at: TimestampMs(*clock),
            })
            .collect()
    }

    /// An incident folded from `changes` (each at its clock), as the projection would hold it.
    fn incident(
        n: u128,
        kind: IncidentKind,
        opened_at: i64,
        changes: &[(i64, IncidentChange)],
    ) -> (IncidentIdentity, IncidentState) {
        let id = identity(n, kind, opened_at);
        let state = fold(&id, &events(n, changes));
        (id, state)
    }

    /// Runs `decide` once a second over a health timeline of `(state, seconds)` from T0,
    /// keeping the operational and down runs the way the watcher does, and applying every
    /// decision to the monitor's incidents (an incident opened at second `t` is `inc(100 + t)`).
    /// Returns each decision with its second.
    fn simulate(
        mut incidents: Vec<(IncidentIdentity, Vec<IncidentEvent>)>,
        timeline: &[(HealthState, i64)],
    ) -> Vec<(i64, Decision)> {
        let cfg = IncidentConfig::default();
        let mut decided = Vec::new();
        let (mut operational_since, mut down_since) = (None, None);
        let mut t = 0;
        for &(state, secs) in timeline {
            for _ in 0..secs {
                let now = T0 + t * SEC;
                operational_since = match state {
                    HealthState::Operational => operational_since.or(Some(now)),
                    _ => None,
                };
                down_since = match state {
                    HealthState::Down => down_since.or(Some(now)),
                    _ => None,
                };
                let w = WatchedHealth {
                    operational_since_ms: operational_since,
                    down_since_ms: down_since,
                    ..watched(state)
                };
                let folded: Vec<(IncidentIdentity, IncidentState)> = incidents
                    .iter()
                    .map(|(i, e)| (i.clone(), fold(i, e)))
                    .collect();
                for decision in decide(&w, &folded, now, &cfg) {
                    decided.push((t, decision));
                    let (id, change) = match decision {
                        Decision::Open => {
                            let n = 100 + t as u128;
                            incidents.push((identity(n, IncidentKind::Auto, now), Vec::new()));
                            (inc(n), detected())
                        }
                        Decision::Confirm(id) => (id, IncidentChange::Confirmed),
                        Decision::Resolve(id) => (id, resolved(ResolvedBy::Auto)),
                        Decision::Reopen(id) => (id, reopened()),
                        Decision::Merge { .. } => panic!("no duplicates in a simulation"),
                    };
                    let (_, events) = incidents
                        .iter_mut()
                        .find(|(i, _)| i.incident_id == id)
                        .unwrap();
                    let n = events.len() as u128;
                    events.push(IncidentEvent {
                        event_id: IncidentEventId::from_uuid(Uuid::from_u128(
                            (id.as_uuid().as_u128() << 32) + n,
                        )),
                        incident_id: id,
                        clock: RevisionClock(now),
                        change,
                        author: Author {
                            node_id: node(7),
                            principal: PrincipalId::system(),
                        },
                        created_at: TimestampMs(now),
                    });
                }
                t += 1;
            }
        }
        decided
    }

    fn detected() -> IncidentChange {
        IncidentChange::Detected(Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        })
    }

    fn resolved(by: ResolvedBy) -> IncidentChange {
        IncidentChange::Resolved(Resolution { by, message: None })
    }

    fn reopened() -> IncidentChange {
        IncidentChange::Reopened(Resolution {
            by: ResolvedBy::Auto,
            message: None,
        })
    }

    /// Provisional, detected at `at`.
    fn provisional(n: u128, at: i64) -> (IncidentIdentity, IncidentState) {
        incident(n, IncidentKind::Auto, at, &[(at, detected())])
    }

    /// Confirmed (open), detected at `at`.
    fn open(n: u128, at: i64) -> (IncidentIdentity, IncidentState) {
        incident(
            n,
            IncidentKind::Auto,
            at,
            &[(at, detected()), (at + 60 * SEC, IncidentChange::Confirmed)],
        )
    }

    /// Detected at `at`, then resolved at `resolved_at` by `by`.
    fn resolved_at(
        n: u128,
        at: i64,
        resolved_at: i64,
        by: ResolvedBy,
    ) -> (IncidentIdentity, IncidentState) {
        incident(
            n,
            IncidentKind::Auto,
            at,
            &[(at, detected()), (resolved_at, resolved(by))],
        )
    }

    #[test]
    fn decision_table() {
        use Decision::*;
        let cfg = IncidentConfig::default();
        let now = T0;
        let d = |w: &WatchedHealth, incidents: &[(IncidentIdentity, IncidentState)]| {
            decide(w, incidents, now, &cfg)
        };

        // Down for confirm_secs, and for longer.
        let held = down_since(now - 60 * SEC);
        let long = down_since(now - 3_600 * SEC);

        // Down with nothing unresolved: open at once (provisional, so silent until confirmed).
        assert_eq!(d(&down(), &[]), vec![Open]);
        // ...unless an incident was resolved automatically within reopen_secs (inclusive): it
        // reopens once the monitor has been down for confirm_secs, and until then nothing at
        // all is written (no new incident either).
        let recent = resolved_at(1, now - 3_600 * SEC, now - 600 * SEC, ResolvedBy::Auto);
        assert_eq!(
            d(&held, std::slice::from_ref(&recent)),
            vec![Reopen(inc(1))]
        );
        assert_eq!(d(&down(), std::slice::from_ref(&recent)), vec![]);
        let not_yet = down_since(now - 60 * SEC + 1);
        assert_eq!(d(&not_yet, std::slice::from_ref(&recent)), vec![]);
        assert_eq!(d(&watched(HealthState::Down), &[recent]), vec![]);
        let old = resolved_at(1, now - 3_600 * SEC, now - 600 * SEC - 1, ResolvedBy::Auto);
        assert_eq!(d(&down(), &[old]), vec![Open]);
        // A person's resolve is final for the automation.
        let by_user = resolved_at(1, now - 3_600 * SEC, now - 10 * SEC, ResolvedBy::User);
        assert_eq!(d(&down(), &[by_user]), vec![Open]);
        // The most recently resolved one is reopened.
        let earlier = resolved_at(2, now - 900 * SEC, now - 300 * SEC, ResolvedBy::Auto);
        let later = resolved_at(3, now - 1_200 * SEC, now - 100 * SEC, ResolvedBy::Auto);
        assert_eq!(d(&held, &[earlier, later]), vec![Reopen(inc(3))]);
        // Merged duplicates and other kinds are not unresolved automatic incidents.
        let merged = {
            let id = identity(4, IncidentKind::Auto, now - 100 * SEC);
            let state = fold(&id, &[merged_event(&id, inc(9))]);
            (id, state)
        };
        assert!(matches!(merged.1.lifecycle, Lifecycle::Merged { .. }));
        let manual = incident(5, IncidentKind::Manual, now - 100 * SEC, &[]);
        assert_eq!(d(&down(), &[merged, manual]), vec![Open]);

        // Provisional and down: confirm once confirm_secs have passed both since detection and
        // since the monitor last went down.
        assert_eq!(d(&long, &[provisional(1, now - 60 * SEC + 1)]), vec![]);
        let old_enough = provisional(1, now - 60 * SEC);
        assert_eq!(
            d(&long, std::slice::from_ref(&old_enough)),
            vec![Confirm(inc(1))]
        );
        assert_eq!(
            d(&held, std::slice::from_ref(&old_enough)),
            vec![Confirm(inc(1))]
        );
        assert_eq!(d(&not_yet, std::slice::from_ref(&old_enough)), vec![]);
        assert_eq!(d(&watched(HealthState::Down), &[old_enough]), vec![]);
        // Already open: nothing more while it stays down.
        assert_eq!(d(&long, &[open(1, now - 3_600 * SEC)]), vec![]);

        // Operational for resolve_secs (inclusive) resolves the unresolved incident.
        for unresolved in [provisional(1, now - 130 * SEC), open(1, now - 3_600 * SEC)] {
            let unresolved = std::slice::from_ref(&unresolved);
            assert_eq!(
                d(&operational_since(now - 120 * SEC), unresolved),
                vec![Resolve(inc(1))]
            );
            assert_eq!(
                d(&operational_since(now - 120 * SEC + 1), unresolved),
                vec![]
            );
        }
        // Nothing unresolved: nothing to resolve.
        let done = resolved_at(1, now - 900 * SEC, now - 600 * SEC, ResolvedBy::Auto);
        assert_eq!(d(&operational_since(now - 3_600 * SEC), &[done]), vec![]);
        // A person's reopen on a healthy monitor sticks: operational counts from the reopen,
        // so the automation resolves it only resolve_secs after it.
        let reopened_by_user = |at: i64| {
            incident(
                1,
                IncidentKind::Auto,
                now - 3_600 * SEC,
                &[
                    (now - 3_600 * SEC, detected()),
                    (now - 3_540 * SEC, IncidentChange::Confirmed),
                    (now - 3_000 * SEC, resolved(ResolvedBy::Auto)),
                    (
                        at,
                        IncidentChange::Reopened(Resolution {
                            by: ResolvedBy::User,
                            message: None,
                        }),
                    ),
                ],
            )
        };
        let healthy = operational_since(now - 2_900 * SEC);
        assert_eq!(d(&healthy, &[reopened_by_user(now - 10 * SEC)]), vec![]);
        assert_eq!(
            d(&healthy, &[reopened_by_user(now - 120 * SEC + 1)]),
            vec![]
        );
        assert_eq!(
            d(&healthy, &[reopened_by_user(now - 120 * SEC)]),
            vec![Resolve(inc(1))]
        );

        // Missing data, a pause, maintenance and degraded neither open, confirm nor resolve.
        for state in [
            HealthState::Unknown,
            HealthState::Paused,
            HealthState::Maintenance,
            HealthState::Degraded,
        ] {
            let w = watched(state);
            assert_eq!(d(&w, &[]), vec![], "{state:?}");
            let recent = resolved_at(1, now - 900 * SEC, now - 10 * SEC, ResolvedBy::Auto);
            assert_eq!(d(&w, &[recent]), vec![], "{state:?}");
            assert_eq!(
                d(&w, &[provisional(1, now - 3_600 * SEC)]),
                vec![],
                "{state:?}"
            );
            assert_eq!(d(&w, &[open(1, now - 3_600 * SEC)]), vec![], "{state:?}");
        }

        // Duplicates merge into the earliest (opened_at, incident_id) whatever the health,
        // unknown included; the canonical one is then the unresolved incident.
        let first = provisional(6, now - 3_600 * SEC);
        let tie = provisional(5, now - 3_600 * SEC);
        let dup = open(4, now - 60 * SEC);
        let all = [dup, tie, first];
        let merges = vec![
            Merge {
                dup: inc(4),
                into: inc(5),
            },
            Merge {
                dup: inc(6),
                into: inc(5),
            },
        ];
        for state in [
            HealthState::Unknown,
            HealthState::Paused,
            HealthState::Maintenance,
            HealthState::Degraded,
        ] {
            assert_eq!(d(&watched(state), &all), merges, "{state:?}");
        }
        let mut then = merges.clone();
        then.push(Confirm(inc(5)));
        assert_eq!(d(&long, &all), then);
        let mut then = merges.clone();
        then.push(Resolve(inc(5)));
        assert_eq!(d(&operational_since(now - 3_600 * SEC), &all), then);

        // A reopened provisional incident waits a whole confirm_secs from its reopen, not from
        // its first detection.
        let reopened_at = |at: i64| {
            incident(
                1,
                IncidentKind::Auto,
                now - 3_600 * SEC,
                &[
                    (now - 3_600 * SEC, detected()),
                    (now - 3_000 * SEC, resolved(ResolvedBy::Auto)),
                    (at, reopened()),
                ],
            )
        };
        let fresh = reopened_at(now - 10 * SEC);
        assert_eq!(fresh.1.lifecycle, Lifecycle::Provisional);
        assert_eq!(d(&long, &[fresh]), vec![]);
        assert_eq!(
            d(&long, &[reopened_at(now - 60 * SEC)]),
            vec![Confirm(inc(1))]
        );

        // Over time. A flapping monitor (down 30 s, up 30 s, ...) opens a provisional incident
        // that is neither confirmed (no down run lasts confirm_secs) nor resolved (no up run
        // lasts resolve_secs).
        let flapping = [
            (HealthState::Down, 30),
            (HealthState::Operational, 30),
            (HealthState::Down, 30),
            (HealthState::Operational, 30),
            (HealthState::Down, 30),
        ];
        assert_eq!(simulate(vec![], &flapping), vec![(0, Open)]);
        // Missing data between two down runs does not count toward confirmation: it takes
        // confirm_secs of continuous down after the gap.
        let gap = [
            (HealthState::Down, 10),
            (HealthState::Unknown, 59),
            (HealthState::Down, 70),
        ];
        assert_eq!(
            simulate(vec![], &gap),
            vec![(0, Open), (129, Confirm(inc(100)))]
        );
        // After an automatic resolve, a short blip writes nothing; a sustained outage reopens
        // the incident once it has lasted confirm_secs.
        let auto_resolved = || {
            let id = identity(1, IncidentKind::Auto, now - 3_600 * SEC);
            let history = events(
                1,
                &[
                    (now - 3_600 * SEC, detected()),
                    (now - 3_540 * SEC, IncidentChange::Confirmed),
                    (now - 100 * SEC, resolved(ResolvedBy::Auto)),
                ],
            );
            vec![(id, history)]
        };
        let blip = [(HealthState::Down, 30), (HealthState::Operational, 60)];
        assert_eq!(simulate(auto_resolved(), &blip), vec![]);
        let sustained = [(HealthState::Down, 90)];
        assert_eq!(
            simulate(auto_resolved(), &sustained),
            vec![(60, Reopen(inc(1)))]
        );
    }

    // ---- The reconciler, over in-memory stores.

    struct TestClock(AtomicI64);

    impl TestClock {
        fn set(&self, ms: i64) {
            self.0.store(ms, Ordering::SeqCst);
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> TimestampMs {
            TimestampMs(self.0.load(Ordering::SeqCst))
        }
    }

    /// Ids in a range of their own per node, so two nodes never collide.
    struct SeqIds {
        base: u128,
        next: AtomicU64,
    }

    impl SeqIds {
        fn next(&self) -> Uuid {
            Uuid::from_u128(self.base + u128::from(self.next.fetch_add(1, Ordering::SeqCst)))
        }
    }

    impl IdGenerator for SeqIds {
        fn revision_id(&self) -> RevisionId {
            RevisionId::from_uuid(self.next())
        }
        fn monitor_id(&self) -> MonitorId {
            MonitorId::from_uuid(self.next())
        }
        fn incident_id(&self) -> IncidentId {
            IncidentId::from_uuid(self.next())
        }
        fn incident_event_id(&self) -> IncidentEventId {
            IncidentEventId::from_uuid(self.next())
        }
    }

    /// The candidates a node sees; a test moves them.
    struct Owners(Mutex<Vec<NodeId>>);

    impl Owners {
        fn set(&self, nodes: &[NodeId]) {
            *self.0.lock().unwrap() = nodes.to_vec();
        }
    }

    #[async_trait]
    impl OwnerSource for Owners {
        async fn candidates(&self) -> Vec<NodeId> {
            self.0.lock().unwrap().clone()
        }
    }

    /// One node: its store (its side of a partition, or a shared one), projection and
    /// reconciler.
    struct Peer {
        id: NodeId,
        store: Arc<MemoryStore>,
        projection: Arc<IncidentProjection>,
        owners: Arc<Owners>,
        reconciler: Arc<Reconciler>,
    }

    impl Peer {
        fn new(n: u128, store: Arc<MemoryStore>, clock: Arc<TestClock>, sees: &[NodeId]) -> Peer {
            let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
            let owners = Arc::new(Owners(Mutex::new(sees.to_vec())));
            let ids = Arc::new(SeqIds {
                base: n << 64,
                next: AtomicU64::new(1),
            });
            let reconciler = Arc::new(Reconciler::new(
                store.clone(),
                projection.clone(),
                owners.clone(),
                node(n),
                clock,
                ids,
                IncidentConfig::default(),
            ));
            Peer {
                id: node(n),
                store,
                projection,
                owners,
                reconciler,
            }
        }

        /// Reads what replicated, then reconciles one snapshot.
        async fn tick(&self, snapshot: &HealthSnapshot) {
            self.projection.refresh().await.unwrap();
            self.reconciler.reconcile(snapshot).await;
        }

        /// The monitor's automatic incidents that are not merged, as this node folds them.
        fn live(&self, m: MonitorId) -> Vec<(IncidentIdentity, IncidentState)> {
            self.projection
                .incidents_of(m)
                .into_iter()
                .filter(|(_, s)| !matches!(s.lifecycle, Lifecycle::Merged { .. }))
                .collect()
        }
    }

    fn snapshot(monitors: &[(MonitorId, WatchedHealth)]) -> HealthSnapshot {
        HealthSnapshot {
            at_ms: T0,
            monitors: monitors.iter().cloned().collect(),
        }
    }

    /// Every incident row of a store.
    async fn rows(store: &MemoryStore) -> (Vec<IncidentIdentity>, Vec<IncidentEvent>) {
        let page = store.incidents(None, MAX_ALERTING_ROWS).await.unwrap();
        let identities: Vec<IncidentIdentity> = page.rows.into_iter().map(Result::unwrap).collect();
        let ids: Vec<IncidentId> = identities.iter().map(|i| i.incident_id).collect();
        let events = store.incident_events(&ids).await.unwrap();
        (identities, events.into_iter().map(Result::unwrap).collect())
    }

    fn merges(events: &[IncidentEvent]) -> Vec<IncidentEvent> {
        events
            .iter()
            .filter(|e| matches!(e.change, IncidentChange::Merged(_)))
            .cloned()
            .collect()
    }

    /// Replicates every incident row between the stores (a partition healing).
    async fn union(stores: &[&MemoryStore]) {
        for from in stores {
            let (identities, events) = rows(from).await;
            let writes: Vec<AlertingWrite> = identities
                .into_iter()
                .map(AlertingWrite::InsertIncident)
                .chain(events.into_iter().map(AlertingWrite::InsertIncidentEvent))
                .collect();
            for to in stores {
                for batch in pack_alerting(writes.clone()).unwrap() {
                    to.apply_alerting(&batch).await.unwrap();
                }
            }
        }
    }

    fn clock() -> Arc<TestClock> {
        Arc::new(TestClock(AtomicI64::new(T0)))
    }

    /// A counter's value in the rendered metrics (`name` with its labels, if any).
    fn counter(metrics: &Metrics, name: &str) -> u64 {
        metrics
            .render()
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.parse().ok())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn a_partition_produces_one_incident_after_heal() {
        let clock = clock();
        let m = mon(1);
        let side = |n| Peer::new(n, Arc::new(MemoryStore::new()), clock.clone(), &[]);
        let (a, b) = (side(1), side(2));
        let outage = snapshot(&[(m, down())]);

        // Each side is its own only candidate, and both see the outage.
        a.tick(&outage).await;
        clock.set(T0 + SEC);
        b.tick(&outage).await;
        let (first, second) = (a.live(m), b.live(m));
        assert_eq!((first.len(), second.len()), (1, 1));
        let (canonical_id, dup) = (first[0].0.incident_id, second[0].0.clone());
        assert_ne!(canonical_id, dup.incident_id);

        // The partition heals; each side still believes it owns the monitor and merges the
        // later incident into the earlier one, writing the same row.
        union(&[&a.store, &b.store]).await;
        clock.set(T0 + 10 * SEC);
        a.tick(&outage).await;
        b.tick(&outage).await;
        let (from_a, from_b) = (
            merges(&rows(&a.store).await.1),
            merges(&rows(&b.store).await.1),
        );
        assert_eq!(from_a, vec![merged_event(&dup, canonical_id)]);
        assert_eq!(from_a, from_b);
        union(&[&a.store, &b.store]).await;
        assert_eq!(rows(&a.store).await, rows(&b.store).await);
        for side in [&a, &b] {
            side.projection.refresh().await.unwrap();
            let live = side.live(m);
            assert_eq!(live.len(), 1);
            assert_eq!(live[0].0.incident_id, canonical_id);
        }

        // Views converge on one owner; operational for resolve_secs resolves the canonical
        // incident only.
        for side in [&a, &b] {
            side.owners.set(&[a.id, b.id]);
        }
        clock.set(T0 + 200 * SEC);
        let recovered = snapshot(&[(m, operational_since(T0 + 60 * SEC))]);
        a.tick(&recovered).await;
        b.tick(&recovered).await;
        union(&[&a.store, &b.store]).await;
        let resolves: Vec<IncidentEvent> = rows(&a.store)
            .await
            .1
            .into_iter()
            .filter(|e| matches!(e.change, IncidentChange::Resolved(_)))
            .collect();
        assert_eq!(resolves.len(), 1);
        assert_eq!(resolves[0].incident_id, canonical_id);
        for side in [&a, &b] {
            side.projection.refresh().await.unwrap();
            let all = side.projection.incidents_of(m);
            let state = |id| &all.iter().find(|(i, _)| i.incident_id == id).unwrap().1;
            assert_eq!(state(canonical_id).lifecycle, Lifecycle::Resolved);
            assert_eq!(
                state(dup.incident_id).lifecycle,
                Lifecycle::Merged { into: canonical_id }
            );
        }
    }

    /// Copies every incident row of `from` into `to` (replication in one direction only).
    async fn replicate(from: &MemoryStore, to: &MemoryStore) {
        let (identities, events) = rows(from).await;
        let writes: Vec<AlertingWrite> = identities
            .into_iter()
            .map(AlertingWrite::InsertIncident)
            .chain(events.into_iter().map(AlertingWrite::InsertIncidentEvent))
            .collect();
        for batch in pack_alerting(writes).unwrap() {
            to.apply_alerting(&batch).await.unwrap();
        }
    }

    /// What `materialize` derives, over every incident `peer` holds for `m`, for channels 1
    /// (every monitor), 2 (only `m`) and 3 (another monitor): `(incident, channel, on, text)`.
    fn announced(
        peer: &Peer,
        m: MonitorId,
    ) -> Vec<(
        IncidentId,
        u128,
        meshuptime_domain::notify::NotifyOn,
        String,
    )> {
        use crate::outbox::{ChannelTimeline, materialize};
        use meshuptime_domain::ids::ConfigDocId;
        use meshuptime_domain::notify::{
            ChannelSpec, ChannelTarget, MonitorSelector, default_events,
        };
        let channel = |monitors| ChannelSpec {
            name: "ops".into(),
            enabled: true,
            target: ChannelTarget::Webhook {
                url: "https://hooks.example.com/x".into(),
                secret_ref: None,
            },
            monitors,
            events: default_events(),
        };
        let channels: Vec<(ConfigDocId, ChannelTimeline)> = [
            (1, MonitorSelector::All),
            (2, MonitorSelector::Only(vec![m])),
            (3, MonitorSelector::Only(vec![mon(9)])),
        ]
        .into_iter()
        .map(|(n, monitors)| {
            (
                ConfigDocId::from_uuid(Uuid::from_u128(n)),
                ChannelTimeline::fixed(channel(monitors)),
            )
        })
        .collect();
        let names = [(m, "db".to_string())].into_iter().collect();
        let mut out = Vec::new();
        for (identity, _) in peer.projection.incidents_of(m) {
            let detail = peer.projection.get(identity.incident_id).unwrap();
            for n in materialize(&detail, &channels, &names) {
                out.push((
                    identity.incident_id,
                    n.channel_id.as_uuid().as_u128(),
                    n.on,
                    n.payload.text.clone(),
                ));
            }
        }
        out.sort_by_key(|(i, c, on, _)| (*i, *c, *on));
        out
    }

    /// A duplicate that each side announced as opened is announced as resolved by its merge,
    /// once per channel that routes it; a duplicate never confirmed, or already resolved on
    /// its side, is not.
    #[tokio::test]
    async fn a_merge_resolves_what_the_duplicate_announced_and_nothing_else() {
        use meshuptime_domain::notify::NotifyOn::{Opened, Resolved};
        let m = mon(1);
        let outage = snapshot(&[(m, down())]);
        let sides = |clock: &Arc<TestClock>| {
            let side = |n| Peer::new(n, Arc::new(MemoryStore::new()), clock.clone(), &[]);
            (side(1), side(2))
        };

        // Both sides confirm (and announce) their own incident, then the partition heals.
        let clock = clock();
        let (a, b) = sides(&clock);
        a.tick(&outage).await;
        clock.set(T0 + SEC);
        b.tick(&outage).await;
        clock.set(T0 + 61 * SEC);
        a.tick(&outage).await;
        b.tick(&outage).await;
        let (kept, dup) = (a.live(m)[0].0.incident_id, b.live(m)[0].0.incident_id);
        assert_eq!(b.live(m)[0].1.lifecycle, Lifecycle::Open);
        union(&[&a.store, &b.store]).await;
        clock.set(T0 + 70 * SEC);
        a.tick(&outage).await;
        b.tick(&outage).await;
        union(&[&a.store, &b.store]).await;
        let merged = format!("Merged into incident {kept}.");
        for side in [&a, &b] {
            side.projection.refresh().await.unwrap();
            let rows = announced(side, m);
            let of = |id| -> Vec<(u128, _)> {
                rows.iter()
                    .filter(|(i, ..)| *i == id)
                    .map(|(_, c, on, _)| (*c, *on))
                    .collect()
            };
            assert_eq!(of(kept), vec![(1, Opened), (2, Opened)]);
            assert_eq!(of(dup), vec![(1, Resolved), (2, Resolved)]);
            assert!(
                rows.iter()
                    .filter(|(i, ..)| *i == dup)
                    .all(|(.., text)| text.starts_with(&merged)),
                "{rows:?}"
            );
        }

        // Side B's incident is still provisional when the partition heals: never announced,
        // so its merge announces nothing.
        let clock = self::clock();
        let (a, b) = sides(&clock);
        a.tick(&outage).await;
        clock.set(T0 + 30 * SEC);
        let late = snapshot(&[(m, down_since(T0 + 30 * SEC))]);
        b.tick(&late).await;
        clock.set(T0 + 61 * SEC);
        a.tick(&outage).await;
        b.tick(&late).await;
        let dup = b.live(m)[0].0.incident_id;
        assert_eq!(b.live(m)[0].1.lifecycle, Lifecycle::Provisional);
        union(&[&a.store, &b.store]).await;
        clock.set(T0 + 70 * SEC);
        a.tick(&outage).await;
        b.tick(&late).await;
        union(&[&a.store, &b.store]).await;
        a.projection.refresh().await.unwrap();
        assert!(matches!(
            a.projection.get(dup).unwrap().state.lifecycle,
            Lifecycle::Merged { .. }
        ));
        assert!(announced(&a, m).iter().all(|(i, ..)| *i != dup));

        // Side B announced its incident and resolved it before the merge reached it (A merged
        // it while it still looked open): its own resolve already closed it, so the merge
        // announces nothing more.
        let clock = self::clock();
        let (a, b) = sides(&clock);
        a.tick(&outage).await;
        clock.set(T0 + SEC);
        b.tick(&outage).await;
        clock.set(T0 + 61 * SEC);
        a.tick(&outage).await;
        b.tick(&outage).await;
        let dup = b.live(m)[0].0.incident_id;
        replicate(&b.store, &a.store).await;
        clock.set(T0 + 70 * SEC);
        a.tick(&outage).await;
        assert!(!merges(&rows(&a.store).await.1).is_empty());
        clock.set(T0 + 190 * SEC);
        b.tick(&snapshot(&[(m, operational_since(T0 + 62 * SEC))]))
            .await;
        assert_eq!(b.live(m)[0].1.lifecycle, Lifecycle::Resolved);
        union(&[&a.store, &b.store]).await;
        for side in [&a, &b] {
            side.projection.refresh().await.unwrap();
            assert!(announced(side, m).iter().all(|(i, ..)| *i != dup));
        }
    }

    #[tokio::test]
    async fn three_sides_with_partial_views_converge_on_one_incident() {
        let clock = clock();
        let m = mon(1);
        let side = |n| Peer::new(n, Arc::new(MemoryStore::new()), clock.clone(), &[]);
        let (a, b, c) = (side(1), side(2), side(3));
        let outage = snapshot(&[(m, down())]);

        // Three sides each open an incident; C's is the earliest.
        c.tick(&outage).await;
        clock.set(T0 + SEC);
        a.tick(&outage).await;
        clock.set(T0 + 2 * SEC);
        b.tick(&outage).await;
        let id = |p: &Peer| p.live(m)[0].0.clone();
        let (inc_a, inc_b, inc_c) = (id(&a), id(&b), id(&c));

        // A and B heal while C is still cut off: B's incident merges into A's.
        union(&[&a.store, &b.store]).await;
        clock.set(T0 + 10 * SEC);
        a.tick(&outage).await;
        b.tick(&outage).await;
        union(&[&a.store, &b.store]).await;
        for side in [&a, &b] {
            side.projection.refresh().await.unwrap();
            assert_eq!(side.live(m)[0].0, inc_a);
            assert_eq!(side.live(m).len(), 1);
        }

        // B and C heal while A is cut off from C: A's incident merges into C's, written the
        // same by both.
        union(&[&b.store, &c.store]).await;
        clock.set(T0 + 20 * SEC);
        b.tick(&outage).await;
        c.tick(&outage).await;
        let merge_a = merged_event(&inc_a, inc_c.incident_id);
        assert!(merges(&rows(&b.store).await.1).contains(&merge_a));
        assert!(merges(&rows(&c.store).await.1).contains(&merge_a));
        union(&[&b.store, &c.store]).await;
        for side in [&b, &c] {
            side.projection.refresh().await.unwrap();
            assert_eq!(side.live(m).len(), 1);
            assert_eq!(side.live(m)[0].0, inc_c);
        }
        a.projection.refresh().await.unwrap();
        assert_eq!(a.live(m)[0].0, inc_a, "A has not seen C yet");

        // Everything heals: every node folds the same single incident, and the stores hold
        // the same rows, with one merge row per duplicate.
        union(&[&a.store, &b.store, &c.store]).await;
        clock.set(T0 + 30 * SEC);
        for side in [&a, &b, &c] {
            side.tick(&outage).await;
        }
        union(&[&a.store, &b.store, &c.store]).await;
        let all = rows(&a.store).await;
        assert_eq!(merges(&all.1), {
            let mut want = vec![merged_event(&inc_b, inc_a.incident_id), merge_a];
            want.sort_by_key(|e| (e.incident_id, e.clock, e.event_id));
            want
        });
        for side in [&a, &b, &c] {
            assert_eq!(rows(&side.store).await, all);
            side.projection.refresh().await.unwrap();
            assert_eq!(side.live(m).len(), 1);
            assert_eq!(side.live(m)[0].0, inc_c);
        }
    }

    #[tokio::test]
    async fn owner_change_needs_no_hand_over() {
        let clock = clock();
        let store = Arc::new(MemoryStore::new());
        let m = mon(1);
        let outage = snapshot(&[(m, down())]);
        // X owns the monitor and opens an incident.
        let x = Peer::new(1, store.clone(), clock.clone(), &[]);
        x.tick(&outage).await;
        let opened = x.live(m);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].1.lifecycle, Lifecycle::Provisional);

        // X departs and Y, the only node left, takes over from the replicated rows alone.
        let y = Peer::new(2, store.clone(), clock.clone(), &[]);
        clock.set(T0 + 60 * SEC - 1);
        y.tick(&outage).await;
        assert_eq!(y.live(m), opened, "nothing new before confirm_secs");
        clock.set(T0 + 60 * SEC);
        y.tick(&outage).await;
        let live = y.live(m);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].0, opened[0].0);
        assert_eq!(live[0].1.lifecycle, Lifecycle::Open);
        let (identities, events) = rows(&store).await;
        assert_eq!(identities.len(), 1);
        let confirmed = events
            .iter()
            .find(|e| e.change == IncidentChange::Confirmed)
            .unwrap();
        assert_eq!(confirmed.author.node_id, y.id);
        assert_eq!(confirmed.clock, RevisionClock(T0 + 60 * SEC));
    }

    #[tokio::test]
    async fn a_node_that_is_not_the_owner_writes_nothing() {
        let clock = clock();
        let store = Arc::new(MemoryStore::new());
        let (me, other) = (node(1), node(2));
        let m = (1u128..)
            .map(mon)
            .find(|m| owner(m.as_uuid().as_bytes(), &[me, other]) == Some(other))
            .unwrap();
        let peer = Peer::new(1, store.clone(), clock.clone(), &[other]);
        let outage = snapshot(&[(m, down())]);
        peer.tick(&outage).await;
        assert_eq!(rows(&store).await, (vec![], vec![]));
        assert!(peer.projection.incidents_of(m).is_empty());
        // Once the other node is gone, this one owns the monitor.
        peer.owners.set(&[]);
        peer.tick(&outage).await;
        assert_eq!(rows(&store).await.0.len(), 1);
    }

    #[tokio::test]
    async fn a_lifecycle_is_written_by_the_owner_and_counted() {
        let (recorder, metrics) = build_recorder();
        let _local = ::metrics::set_default_local_recorder(&recorder);
        let clock = clock();
        let store = Arc::new(MemoryStore::new());
        let m = mon(1);
        let peer = Peer::new(1, store.clone(), clock.clone(), &[]);
        let author = Author {
            node_id: node(1),
            principal: PrincipalId::system(),
        };
        let outage = snapshot(&[(m, down())]);

        // Down: an identity and its detected event, at the owner's time.
        peer.tick(&outage).await;
        let (identities, events) = rows(&store).await;
        let id = identities[0].incident_id;
        assert_eq!(
            identities,
            vec![IncidentIdentity {
                incident_id: id,
                kind: IncidentKind::Auto,
                monitor_id: Some(m),
                opened_at: TimestampMs(T0),
                created_by_node: node(1),
                created_by: PrincipalId::system(),
                created_op: None,
            }]
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].change, detected());
        assert_eq!(
            (events[0].clock, events[0].created_at),
            (RevisionClock(T0), TimestampMs(T0))
        );
        assert_eq!(events[0].author, author);

        // Still down after confirm_secs: confirmed.
        clock.set(T0 + 60 * SEC);
        peer.tick(&outage).await;
        // Operational, but not yet for resolve_secs: nothing; then resolved automatically.
        clock.set(T0 + 100 * SEC);
        peer.tick(&snapshot(&[(m, operational_since(T0 + 90 * SEC))]))
            .await;
        assert_eq!(peer.live(m)[0].1.lifecycle, Lifecycle::Open);
        clock.set(T0 + 210 * SEC);
        peer.tick(&snapshot(&[(m, operational_since(T0 + 90 * SEC))]))
            .await;
        assert_eq!(peer.live(m)[0].1.resolved_by, Some(ResolvedBy::Auto));
        // Down again within reopen_secs: a blip writes nothing; once it has lasted
        // confirm_secs the same incident reopens.
        let relapse = snapshot(&[(m, down_since(T0 + 300 * SEC))]);
        clock.set(T0 + 300 * SEC);
        peer.tick(&relapse).await;
        assert_eq!(rows(&store).await.1.len(), 3);
        clock.set(T0 + 360 * SEC);
        peer.tick(&relapse).await;
        let (identities, events) = rows(&store).await;
        assert_eq!(identities.len(), 1);
        let changes: Vec<(IncidentChange, RevisionClock)> = events
            .iter()
            .map(|e| {
                assert_eq!(e.author, author);
                (e.change.clone(), e.clock)
            })
            .collect();
        let auto = Resolution {
            by: ResolvedBy::Auto,
            message: None,
        };
        assert_eq!(
            changes,
            vec![
                (detected(), RevisionClock(T0)),
                (IncidentChange::Confirmed, RevisionClock(T0 + 60 * SEC)),
                (
                    IncidentChange::Resolved(auto.clone()),
                    RevisionClock(T0 + 210 * SEC)
                ),
                (
                    IncidentChange::Reopened(auto),
                    RevisionClock(T0 + 360 * SEC)
                ),
            ]
        );
        assert_eq!(peer.live(m)[0].1.lifecycle, Lifecycle::Open);

        // A duplicate that landed (say, an open whose outcome was unknown) is merged.
        let dup = IncidentIdentity {
            incident_id: inc(0xd0),
            opened_at: TimestampMs(T0 + 301 * SEC),
            ..identities[0].clone()
        };
        let dup_detected = IncidentEvent {
            event_id: IncidentEventId::from_uuid(Uuid::from_u128(0xd1)),
            incident_id: dup.incident_id,
            clock: RevisionClock(dup.opened_at.0),
            created_at: dup.opened_at,
            ..events[0].clone()
        };
        store
            .apply_alerting(&[
                AlertingWrite::InsertIncident(dup.clone()),
                AlertingWrite::InsertIncidentEvent(dup_detected),
            ])
            .await
            .unwrap();
        clock.set(T0 + 370 * SEC);
        peer.tick(&relapse).await;
        assert_eq!(merges(&rows(&store).await.1), vec![merged_event(&dup, id)]);

        let transitions = |t: &str| {
            counter(
                &metrics,
                &format!("meshuptime_incidents_total{{transition=\"{t}\"}}"),
            )
        };
        for t in ["opened", "confirmed", "resolved", "reopened", "merged"] {
            assert_eq!(transitions(t), 1, "{t}: {}", metrics.render());
        }
        assert_eq!(counter(&metrics, "meshuptime_reconcile_errors_total"), 0);
    }

    #[tokio::test]
    async fn a_failed_write_is_counted_and_the_next_snapshot_decides_again() {
        let (recorder, metrics) = build_recorder();
        let _local = ::metrics::set_default_local_recorder(&recorder);
        let clock = clock();
        let store = Arc::new(MemoryStore::new());
        let m = mon(1);
        let peer = Peer::new(1, store.clone(), clock.clone(), &[]);
        let outage = snapshot(&[(m, down())]);
        store.set_write_failure(Some(StorageError::Unavailable("test".into())));
        peer.tick(&outage).await;
        assert!(peer.projection.incidents_of(m).is_empty());
        assert_eq!(counter(&metrics, "meshuptime_reconcile_errors_total"), 1);
        store.set_write_failure(None);
        peer.tick(&outage).await;
        assert_eq!(rows(&store).await.0.len(), 1);
        assert_eq!(peer.live(m).len(), 1);
    }

    #[tokio::test]
    async fn nothing_is_written_until_the_projection_has_loaded() {
        let (recorder, metrics) = build_recorder();
        let _local = ::metrics::set_default_local_recorder(&recorder);
        let clock = clock();
        let store = Arc::new(MemoryStore::new());
        let m = mon(1);
        // An incident that was opened, confirmed and resolved automatically.
        let before = Peer::new(1, store.clone(), clock.clone(), &[]);
        before.tick(&snapshot(&[(m, down())])).await;
        clock.set(T0 + 60 * SEC);
        before.tick(&snapshot(&[(m, down())])).await;
        clock.set(T0 + 200 * SEC);
        before
            .tick(&snapshot(&[(m, operational_since(T0 + 70 * SEC))]))
            .await;
        let resolved = rows(&store).await;
        assert_eq!(resolved.0.len(), 1);
        assert_eq!(resolved.1.len(), 3);

        // A node starting with an empty projection, while the monitor has been down again
        // for confirm_secs: nothing until the projection has loaded, not even on a failed
        // first load.
        let starting = Peer::new(2, store.clone(), clock.clone(), &[]);
        let relapse = snapshot(&[(m, down_since(T0 + 300 * SEC))]);
        clock.set(T0 + 400 * SEC);
        starting.reconciler.reconcile(&relapse).await;
        assert_eq!(rows(&store).await, resolved);
        store.set_failure(Some(StorageError::Unavailable("test".into())));
        assert!(starting.projection.refresh().await.is_err());
        store.set_failure(None);
        starting.reconciler.reconcile(&relapse).await;
        assert_eq!(rows(&store).await, resolved);
        assert_eq!(counter(&metrics, "meshuptime_reconcile_skipped_total"), 2);

        // Loaded: the incident it resolved reopens; no second incident is opened.
        starting.projection.refresh().await.unwrap();
        starting.reconciler.reconcile(&relapse).await;
        let (identities, events) = rows(&store).await;
        assert_eq!(identities, resolved.0);
        let last = events.iter().max_by_key(|e| e.clock).unwrap();
        assert_eq!(
            (last.incident_id, &last.change),
            (identities[0].incident_id, &reopened())
        );
        assert_eq!(starting.live(m)[0].1.lifecycle, Lifecycle::Open);
    }

    #[tokio::test]
    async fn one_snapshot_writes_for_at_most_a_hundred_monitors() {
        let clock = clock();
        let store = Arc::new(MemoryStore::new());
        let peer = Peer::new(1, store.clone(), clock.clone(), &[]);
        // Monitors with nothing to do do not count against the bound.
        let quiet = (1..=50).map(|n| (mon(n), operational_since(T0)));
        let failing = (51..=151).map(|n| (mon(n), down()));
        let all: Vec<_> = quiet.chain(failing).collect();
        peer.tick(&snapshot(&all)).await;
        assert_eq!(rows(&store).await.0.len(), MAX_MONITORS_PER_PASS);
        peer.tick(&snapshot(&all)).await;
        assert_eq!(rows(&store).await.0.len(), 101);
    }

    #[tokio::test(start_paused = true)]
    async fn run_reconciles_each_new_snapshot_until_cancelled() {
        let clock = clock();
        let store = Arc::new(MemoryStore::new());
        let m = mon(1);
        let peer = Peer::new(1, store.clone(), clock.clone(), &[]);
        peer.projection.refresh().await.unwrap();
        let (tx, rx) = watch::channel(Arc::new(HealthSnapshot::default()));
        let cancel = CancellationToken::new();
        let task = tokio::spawn(peer.reconciler.clone().run(rx, cancel.clone()));
        let settle = || async {
            for _ in 0..50 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };

        tx.send_replace(Arc::new(snapshot(&[(m, down())])));
        settle().await;
        assert_eq!(peer.live(m)[0].1.lifecycle, Lifecycle::Provisional);
        clock.set(T0 + 60 * SEC);
        tx.send_replace(Arc::new(snapshot(&[(m, down())])));
        settle().await;
        assert_eq!(peer.live(m)[0].1.lifecycle, Lifecycle::Open);

        cancel.cancel();
        task.await.unwrap();
    }
}
