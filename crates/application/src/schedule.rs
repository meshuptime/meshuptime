//! Which node runs which check window of a monitor, as this node sees it (spec Part B).

use crate::errors::AppError;
use crate::monitoring::{MonitoringService, readable_spec};
use crate::ports::CandidateSource;
use meshuptime_domain::ids::{MonitorId, NodeId};
use meshuptime_domain::monitor::observation::{
    monitor_phase_ms, next_window, window_index, window_start,
};
use meshuptime_domain::monitor::placement::{assigned_nodes, owner_of_window, rank, score};
use meshuptime_domain::monitor::{CheckSpec, LastRun, MonitoringPolicy};
use meshuptime_storage::NodeRepository;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Windows listed: the current one and the next three.
pub const SCHEDULE_WINDOWS: usize = 4;

/// What `MonitoringService::schedule` reads besides the monitor.
pub(crate) struct ScheduleReads {
    pub candidates: Arc<dyn CandidateSource>,
    pub nodes: Arc<dyn NodeRepository>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRef {
    pub node_id: NodeId,
    /// The registered name; the node id when the registration is missing.
    pub name: String,
    pub region: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub start_ms: i64,
    /// The node that runs this window; `None` when the mode runs every window on every
    /// assigned node, or when no node can run it.
    pub owner: Option<NodeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleView {
    pub monitor_id: MonitorId,
    /// The monitor's policy (its mode decides how the windows are shared).
    pub policy: MonitoringPolicy,
    /// The nodes that can run the monitor, best first. For multi-runner modes, the assigned set.
    pub rank: Vec<NodeRef>,
    /// Whether this node's view of the mesh has settled (until then the rank may be short).
    pub settled: bool,
    /// The current window and the next three. Multi-runner modes list the same windows
    /// (on the monitor's phase) with no owner: every assigned node runs each of them, but at
    /// its own per-node phase, so for them these windows are indicative only.
    pub windows: Vec<Window>,
    /// Multi-runner modes: the nodes that run every window.
    pub assigned: Vec<NodeId>,
    pub last_run: Option<LastRun>,
}

impl MonitoringService {
    /// Let `schedule` read the candidate nodes and their registrations.
    pub fn with_schedule(
        mut self,
        candidates: Arc<dyn CandidateSource>,
        nodes: Arc<dyn NodeRepository>,
    ) -> MonitoringService {
        self.schedule_reads = Some(ScheduleReads { candidates, nodes });
        self
    }

    pub async fn schedule(&self, id: MonitorId) -> Result<ScheduleView, AppError> {
        let view = self.monitors.get(id).await?;
        let spec = readable_spec(&view)?;
        let health = self.health_of(&view).await?;
        let (view_of_nodes, registrations) = match &self.schedule_reads {
            Some(reads) => {
                let candidates = reads.candidates.candidates().await.map_err(|e| {
                    // The view reads the node registrations: storage is unavailable.
                    tracing::warn!(error = %e, "schedule: reading the candidate nodes failed");
                    AppError::StorageUnavailable
                })?;
                let registrations: BTreeMap<NodeId, (String, String)> = reads
                    .nodes
                    .registrations()
                    .await
                    .map_err(crate::errors::read_error)?
                    .into_iter()
                    .filter_map(Result::ok)
                    .map(|r| (r.node_id, (r.name, r.region)))
                    .collect();
                (candidates, registrations)
            }
            None => Default::default(),
        };
        let node_ref = |c_region: Option<&str>, node_id: NodeId| {
            let registered = registrations.get(&node_id);
            NodeRef {
                node_id,
                name: registered.map_or_else(|| node_id.to_string(), |r| r.0.clone()),
                region: registered
                    .map(|r| r.1.clone())
                    .or_else(|| c_region.map(str::to_string))
                    .unwrap_or_default(),
            }
        };
        let region_of = |n: NodeId| {
            view_of_nodes
                .nodes
                .iter()
                .find(|c| c.node_id == n)
                .map(|c| c.region.as_str())
        };

        let monitor_type = spec.check.monitor_type();
        let heartbeat = matches!(spec.check, CheckSpec::Heartbeat(_));
        let (ranked, assigned): (Vec<NodeId>, Vec<NodeId>) = if heartbeat {
            (Vec::new(), Vec::new())
        } else if spec.policy.one_runner() {
            (rank(id, monitor_type, &view_of_nodes.nodes), Vec::new())
        } else {
            let set = assigned_nodes(id, &spec.policy, monitor_type, &view_of_nodes.nodes);
            let mut ordered: Vec<(f64, NodeId)> = set
                .iter()
                .map(|n| {
                    let weight = view_of_nodes
                        .nodes
                        .iter()
                        .find(|c| c.node_id == *n)
                        .map_or(0, |c| c.weight);
                    (score(id, *n, weight), *n)
                })
                .collect();
            ordered.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            let nodes: Vec<NodeId> = ordered.into_iter().map(|(_, n)| n).collect();
            (nodes.clone(), nodes)
        };

        let interval_ms = i64::from(spec.interval_secs) * 1000;
        let phase = monitor_phase_ms(id, interval_ms);
        let mut windows = Vec::new();
        if !heartbeat && interval_ms > 0 {
            let mut start = window_start(phase, interval_ms, self.now_ms());
            for _ in 0..SCHEDULE_WINDOWS {
                let owner = owner_of_window(
                    &spec.policy,
                    &ranked,
                    window_index(phase, interval_ms, start),
                );
                windows.push(Window {
                    start_ms: start,
                    owner,
                });
                start = next_window(phase, interval_ms, start);
            }
        }
        Ok(ScheduleView {
            monitor_id: id,
            policy: spec.policy.clone(),
            rank: ranked.iter().map(|n| node_ref(region_of(*n), *n)).collect(),
            settled: view_of_nodes.settled,
            windows,
            assigned,
            last_run: health.health.last_run,
        })
    }
}
