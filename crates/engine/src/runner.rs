//! Runs the engine on a node: assignment, scheduling, the pipeline and retention.

use crate::assign::{Candidate, assigned};
use crate::pipeline::{Pipeline, PipelineConfig};
use crate::probes::Probes;
use crate::scheduler::{Assignment, Checker, Clock, Scheduler, SchedulerConfig, SchedulerStats};
use futures::future::BoxFuture;
use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
use meshuptime_domain::monitor::placement::CandidateView;
use meshuptime_domain::monitor::{CheckSpec, MonitorSpec};
use meshuptime_observability::names;
use meshuptime_probe::TargetPolicy;
use meshuptime_storage::MonitoringState;
use meshuptime_telemetry::{Retention, TelemetryStore};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// A live monitor with a spec this build can use, at its head revision.
pub type LiveMonitor = (MonitorId, RevisionId, Arc<MonitorSpec>);

/// What the engine reads from the rest of the node.
pub trait Sources: Send + Sync {
    fn monitors(&self) -> BoxFuture<'_, Result<Vec<LiveMonitor>, String>>;
    /// The nodes that may run checks now (workers seen alive, this node included), and
    /// whether that view has settled enough to place one-runner monitors.
    fn candidates(&self) -> BoxFuture<'_, Result<CandidateView, String>>;
}

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub node_id: NodeId,
    pub region: String,
    pub max_concurrent_checks: usize,
    pub per_target_concurrency: usize,
    pub allow_targets: Vec<ipnet::IpNet>,
    pub nameservers: Vec<SocketAddr>,
    pub retention: Retention,
    pub assignment_interval: Duration,
    pub telemetry_path: PathBuf,
}

pub struct Engine {
    pub telemetry: TelemetryStore,
    pub stats: Arc<SchedulerStats>,
    pub assignments: watch::Receiver<Vec<Assignment>>,
}

/// The monitors `me` checks: enabled, not heartbeat (those are pinged), assigned here.
pub fn assignments_for(
    me: NodeId,
    monitors: &[LiveMonitor],
    candidates: &[Candidate],
) -> Vec<Assignment> {
    monitors
        .iter()
        .filter(|(_, _, spec)| spec.enabled && !matches!(spec.check, CheckSpec::Heartbeat(_)))
        .filter(|(id, _, spec)| {
            assigned(*id, &spec.policy, spec.check.monitor_type(), candidates, me)
        })
        .map(|(id, revision, spec)| Assignment {
            monitor_id: *id,
            revision_id: *revision,
            spec: spec.clone(),
        })
        .collect()
}

impl Engine {
    /// Opens local telemetry and starts the engine's tasks under `cancel`. Checks begin once
    /// the first assignment has been computed: the pipeline treats it as authoritative when
    /// it withdraws rows this node published before a restart.
    pub async fn start(
        cfg: EngineConfig,
        sources: Arc<dyn Sources>,
        store: Arc<dyn MonitoringState>,
        now: Clock,
        cancel: CancellationToken,
    ) -> Result<Engine, String> {
        let telemetry = TelemetryStore::open(&cfg.telemetry_path)
            .await
            .map_err(|e| e.to_string())?;
        let probes = Probes::new(
            TargetPolicy::allowing(cfg.allow_targets.clone()),
            &cfg.nameservers,
        )
        .map_err(|e| e.message)?;
        let checker: Arc<dyn Checker> = Arc::new(probes);
        let (sink, events) = mpsc::channel(1_024);
        let scheduler = Scheduler::new(
            SchedulerConfig {
                node_id: cfg.node_id,
                max_concurrent_checks: cfg.max_concurrent_checks,
                per_target_concurrency: cfg.per_target_concurrency,
            },
            checker,
            sink,
            now.clone(),
        );
        let stats = scheduler.stats();
        let pipeline = Pipeline::new(
            PipelineConfig {
                node_id: cfg.node_id,
                region: cfg.region.clone(),
            },
            Some(telemetry.clone()),
            store,
            now.clone(),
        );
        let (tx, assignments) = watch::channel(Vec::new());
        let (candidates, _) = watch::channel(CandidateView::default());
        let (multi_runner, _) = watch::channel(BTreeSet::new());
        tokio::spawn(assign_loop(
            cfg.clone(),
            sources,
            Published {
                assignments: tx,
                candidates,
                multi_runner,
            },
            assignments.clone(),
            Some((scheduler, pipeline, events)),
            cancel.clone(),
        ));
        tokio::spawn(retention_loop(
            telemetry.clone(),
            cfg.retention,
            now,
            cancel,
        ));
        Ok(Engine {
            telemetry,
            stats,
            assignments,
        })
    }
}

/// What the assignment loop publishes to the scheduler and the pipeline.
struct Published {
    /// This node's assignment.
    assignments: watch::Sender<Vec<Assignment>>,
    /// The candidate view the scheduler reads when a one-runner window is due.
    candidates: watch::Sender<CandidateView>,
    /// The live monitors under a multi-runner policy, mesh-wide: the pipeline withdraws a
    /// one-runner row whose monitor left this node by becoming one of them.
    multi_runner: watch::Sender<BTreeSet<MonitorId>>,
}

/// Every `assignment_interval`: recomputes this node's assignment and its candidate view,
/// which the scheduler reads when a one-runner window is due.
async fn assign_loop(
    cfg: EngineConfig,
    sources: Arc<dyn Sources>,
    out: Published,
    rx: watch::Receiver<Vec<Assignment>>,
    mut pending: Option<(
        Scheduler,
        Pipeline,
        mpsc::Receiver<crate::scheduler::ObservationEvent>,
    )>,
    cancel: CancellationToken,
) {
    let mut every = tokio::time::interval(cfg.assignment_interval);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = every.tick() => {}
        }
        let computed = async {
            let monitors = sources.monitors().await?;
            let view = sources.candidates().await?;
            let next = assignments_for(cfg.node_id, &monitors, &view.nodes);
            let multi: BTreeSet<MonitorId> = monitors
                .iter()
                .filter(|(_, _, spec)| !spec.policy.one_runner())
                .map(|(id, _, _)| *id)
                .collect();
            Ok::<_, String>((next, view, multi))
        }
        .await;
        let (next, view, multi) = match computed {
            Ok(computed) => computed,
            Err(e) => {
                tracing::warn!(error = %e, "computing this node's monitor assignment");
                continue;
            }
        };
        out.candidates.send_if_modified(|current| {
            let changed = *current != view;
            if changed {
                *current = view;
            }
            changed
        });
        // Before the assignment: the pipeline reads it when the assignment changes.
        out.multi_runner.send_if_modified(|current| {
            let changed = *current != multi;
            if changed {
                *current = multi;
            }
            changed
        });
        metrics::gauge!(names::MONITORS_ASSIGNED).set(next.len() as f64);
        if *out.assignments.borrow() != next || pending.is_some() {
            out.assignments.send_replace(next);
        }
        if let Some((scheduler, pipeline, events)) = pending.take() {
            tracing::info!(monitors = rx.borrow().len(), "monitoring engine started");
            tokio::spawn(scheduler.run(rx.clone(), out.candidates.subscribe(), cancel.clone()));
            tokio::spawn(pipeline.run(
                events,
                rx.clone(),
                out.multi_runner.subscribe(),
                cancel.clone(),
            ));
        }
    }
}

async fn retention_loop(
    telemetry: TelemetryStore,
    retention: Retention,
    now: Clock,
    cancel: CancellationToken,
) {
    let mut every = tokio::time::interval(Duration::from_secs(3_600));
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = every.tick() => {}
        }
        match telemetry.prune(now(), retention).await {
            Ok((raw, rollups)) if raw + rollups > 0 => {
                tracing::debug!(raw, rollups, "pruned local monitoring history");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "pruning local monitoring history"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_domain::monitor::{HeartbeatCheck, MonitorType, MonitoringPolicy, TcpCheck};
    use std::collections::BTreeSet;
    use uuid::Uuid;

    fn spec(check: CheckSpec, enabled: bool, policy: MonitoringPolicy) -> Arc<MonitorSpec> {
        Arc::new(MonitorSpec {
            name: "m".into(),
            check,
            interval_secs: 60,
            timeout_ms: 1000,
            enabled,
            policy,
            health: Default::default(),
        })
    }

    #[test]
    fn heartbeat_disabled_and_unassigned_monitors_are_not_checked() {
        let me = NodeId::from_uuid(Uuid::from_u128(1));
        let other = NodeId::from_uuid(Uuid::from_u128(2));
        let tcp = || {
            CheckSpec::Tcp(TcpCheck {
                host: "a.example".into(),
                port: 1,
            })
        };
        let m = |n| MonitorId::from_uuid(Uuid::from_u128(n));
        let r = RevisionId::from_uuid(Uuid::from_u128(99));
        let monitors = vec![
            (m(10), r, spec(tcp(), true, MonitoringPolicy::AllEligible)),
            (m(11), r, spec(tcp(), false, MonitoringPolicy::AllEligible)),
            (
                m(12),
                r,
                spec(
                    CheckSpec::Heartbeat(HeartbeatCheck { grace_secs: 0 }),
                    true,
                    MonitoringPolicy::AllEligible,
                ),
            ),
            (
                m(13),
                r,
                spec(
                    tcp(),
                    true,
                    MonitoringPolicy::Regions {
                        regions: vec!["us".into()],
                        per_region: 1,
                    },
                ),
            ),
        ];
        let candidate = |id, region: &str| Candidate {
            node_id: id,
            region: region.into(),
            weight: 1,
            types: MonitorType::ALL.into_iter().collect::<BTreeSet<_>>(),
            rotation: true,
        };
        let candidates = vec![candidate(me, "eu"), candidate(other, "us")];
        let ids: Vec<MonitorId> = assignments_for(me, &monitors, &candidates)
            .into_iter()
            .map(|a| a.monitor_id)
            .collect();
        assert_eq!(ids, vec![m(10)]);
    }
}
