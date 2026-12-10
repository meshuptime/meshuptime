//! The monitoring engine on this node: what it reads from the rest of the server.

use futures::future::BoxFuture;
use meshuptime_application::{MeshViewProvider, MonitorFilter, MonitorService};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::monitor::RevisionBody;
use meshuptime_domain::monitor::placement::CandidateView;
use meshuptime_domain::node::{NodeRegistration, NodeRole};
use meshuptime_engine::assign::Candidate;
use meshuptime_engine::runner::{LiveMonitor, Sources};
use meshuptime_storage::NodeRepository;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Monitors from this node's replica; candidates from the registered workers this node sees
/// alive (or suspect: a node that just missed heartbeats keeps its monitors), itself always.
pub struct NodeSources {
    pub monitors: Arc<MonitorService>,
    pub nodes: Arc<dyn NodeRepository>,
    pub mesh: Arc<dyn MeshViewProvider>,
    pub me: NodeRegistration,
    /// The mesh heartbeat interval (`mesh.heartbeat_interval_ms`).
    pub heartbeat_interval: Duration,
    /// When this node's engine started.
    pub started: Instant,
}

/// After this many heartbeat intervals the candidate view counts as settled even if some
/// peers are still unclassified (for example registered nodes that are long gone).
pub const SETTLE_AFTER_HEARTBEATS: u32 = 3;

/// The first schema with the monitoring engine's tables: older builds never run checks.
pub const FIRST_MONITORING_SCHEMA: u32 = 4;

/// The first schema whose nodes run the one-runner policy modes (`round_robin`, `single`).
pub const FIRST_ROTATION_SCHEMA: u32 = 6;

/// A node runs checks when it is a worker on a build with the engine and advertises check
/// types (it advertises none when its engine is disabled).
fn candidate(r: &NodeRegistration) -> Option<Candidate> {
    let runs_checks = r.roles.contains(&NodeRole::Worker)
        && r.schema_version >= FIRST_MONITORING_SCHEMA
        && !r.capabilities.is_empty();
    runs_checks.then(|| Candidate {
        node_id: r.node_id,
        region: r.region.clone(),
        weight: r.capacity,
        types: r.capabilities.iter().copied().collect(),
        rotation: r.schema_version >= FIRST_ROTATION_SCHEMA,
    })
}

impl Sources for NodeSources {
    fn monitors(&self) -> BoxFuture<'_, Result<Vec<LiveMonitor>, String>> {
        Box::pin(async move {
            let mut out = Vec::new();
            let mut cursor = None;
            loop {
                let (views, next) = self
                    .monitors
                    .list(cursor, 200, MonitorFilter::default())
                    .await
                    .map_err(|e| e.to_string())?;
                for view in views {
                    if let RevisionBody::Spec { spec, .. } = &view.head.body {
                        out.push((
                            view.identity.monitor_id,
                            view.head.revision_id,
                            Arc::new((**spec).clone()),
                        ));
                    }
                }
                match next {
                    Some(next) => cursor = Some(next),
                    None => return Ok(out),
                }
            }
        })
    }

    fn candidates(&self) -> BoxFuture<'_, Result<CandidateView, String>> {
        self.candidate_view()
    }
}

impl meshuptime_application::CandidateSource for NodeSources {
    fn candidates(&self) -> BoxFuture<'_, Result<CandidateView, String>> {
        self.candidate_view()
    }
}

impl NodeSources {
    /// Settled once liveness has classified every peer that runs checks (alive, suspect,
    /// down or left; a peer missing from the mesh view is not classified yet), or once
    /// [`SETTLE_AFTER_HEARTBEATS`] heartbeat intervals have passed since the engine started.
    fn candidate_view(&self) -> BoxFuture<'_, Result<CandidateView, String>> {
        Box::pin(async move {
            let liveness: BTreeMap<_, _> = self
                .mesh
                .mesh_view()
                .peers
                .into_iter()
                .map(|p| (p.node_id, p.liveness))
                .collect();
            let peers: Vec<NodeRegistration> = self
                .nodes
                .registrations()
                .await
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter_map(Result::ok)
                .filter(|r| r.node_id != self.me.node_id)
                .collect();
            let classified = peers.iter().filter(|r| candidate(r).is_some()).all(|r| {
                liveness
                    .get(&r.node_id)
                    .is_some_and(|l| *l != Liveness::Unknown)
            });
            let settled = classified
                || self.started.elapsed() >= self.heartbeat_interval * SETTLE_AFTER_HEARTBEATS;
            let mut nodes: Vec<Candidate> = peers
                .iter()
                .filter(|r| {
                    matches!(
                        liveness.get(&r.node_id),
                        Some(Liveness::Alive | Liveness::Suspect)
                    )
                })
                .filter_map(candidate)
                .collect();
            nodes.extend(candidate(&self.me));
            Ok(CandidateView { nodes, settled })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_domain::ids::NodeId;
    use meshuptime_domain::mesh::{MeshView, PeerView};
    use meshuptime_domain::monitor::MonitorType;
    use meshuptime_storage::contract::registration;
    use meshuptime_storage::memory::MemoryStore;
    use std::collections::BTreeSet;
    use std::time::{Duration, Instant};

    struct View(Vec<(NodeId, Liveness)>);

    impl MeshViewProvider for View {
        fn mesh_view(&self) -> MeshView {
            MeshView {
                local_node: NodeId::from_uuid(uuid::Uuid::from_u128(1)),
                local_isolated: false,
                peers: self
                    .0
                    .iter()
                    .map(|(id, liveness)| PeerView {
                        node_id: *id,
                        name: String::new(),
                        region: String::new(),
                        liveness: *liveness,
                        since_change_ms: None,
                        skew_estimate_ms: None,
                        app_version: String::new(),
                        schema_version: 4,
                        ready: Some(true),
                    })
                    .collect(),
                transport: None,
            }
        }
    }

    fn worker(n: u128, schema: u32, capabilities: Vec<MonitorType>) -> NodeRegistration {
        let mut r = registration(n, &format!("n{n}"));
        r.schema_version = schema;
        r.capabilities = capabilities;
        r
    }

    #[tokio::test]
    async fn only_nodes_that_run_checks_are_candidates() {
        let store = Arc::new(MemoryStore::new());
        let all = MonitorType::ALL.to_vec();
        let peers = [
            worker(2, 4, all.clone()), // runs checks
            worker(3, 4, vec![]),      // a worker with monitoring disabled
            worker(4, 3, all.clone()), // an older build: no monitoring engine
            {
                let mut api = worker(5, 4, all.clone());
                api.roles = vec![NodeRole::Api];
                api
            },
            worker(6, 4, all.clone()), // seen down
        ];
        for r in &peers {
            store.upsert_registration(r).await.unwrap();
        }
        let id = |n| NodeId::from_uuid(uuid::Uuid::from_u128(n));
        let view = View(
            (2..=5)
                .map(|n| (id(n), Liveness::Alive))
                .chain([(id(6), Liveness::Down)])
                .collect(),
        );
        let sources = sources(store, view, worker(1, 4, all), Instant::now());
        let ids: BTreeSet<NodeId> = sources
            .candidates()
            .await
            .unwrap()
            .nodes
            .into_iter()
            .map(|c| c.node_id)
            .collect();
        assert_eq!(ids, [id(1), id(2)].into_iter().collect());
    }

    fn sources(
        store: Arc<MemoryStore>,
        view: View,
        me: NodeRegistration,
        started: Instant,
    ) -> NodeSources {
        NodeSources {
            monitors: Arc::new(MonitorService::new(
                store.clone(),
                store.clone(),
                Arc::new(meshuptime_application::SystemClock),
                Arc::new(meshuptime_application::UuidV7Ids),
            )),
            nodes: store,
            mesh: Arc::new(view),
            me,
            heartbeat_interval: HEARTBEAT,
            started,
        }
    }

    const HEARTBEAT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn the_view_settles_once_every_peer_that_runs_checks_is_classified() {
        let store = Arc::new(MemoryStore::new());
        let all = MonitorType::ALL.to_vec();
        for r in [worker(2, 6, all.clone()), worker(3, 6, all.clone())] {
            store.upsert_registration(&r).await.unwrap();
        }
        // A worker that runs no checks never holds the view back.
        store
            .upsert_registration(&worker(4, 6, vec![]))
            .await
            .unwrap();
        let id = |n| NodeId::from_uuid(uuid::Uuid::from_u128(n));
        let settled = |liveness: Vec<(NodeId, Liveness)>, started: Instant| {
            let s = sources(
                store.clone(),
                View(liveness),
                worker(1, 6, all.clone()),
                started,
            );
            async move { s.candidates().await.unwrap().settled }
        };
        let now = Instant::now();
        // Just started, and one peer is not classified yet (or not in the view at all).
        assert!(
            !settled(
                vec![(id(2), Liveness::Alive), (id(3), Liveness::Unknown)],
                now
            )
            .await
        );
        assert!(
            !settled(
                vec![(id(2), Liveness::Alive), (id(4), Liveness::Unknown)],
                now
            )
            .await
        );
        // Every peer that runs checks classified, whatever it was classified as.
        assert!(
            settled(
                vec![
                    (id(2), Liveness::Alive),
                    (id(3), Liveness::Down),
                    (id(4), Liveness::Unknown)
                ],
                now
            )
            .await
        );
        // Three heartbeat intervals after the engine started, the view counts as settled.
        let early = now.checked_sub(HEARTBEAT * 3).unwrap();
        assert!(settled(vec![(id(3), Liveness::Unknown)], early).await);
        let almost = now
            .checked_sub(HEARTBEAT * 3 - Duration::from_millis(500))
            .unwrap();
        assert!(!settled(vec![(id(3), Liveness::Unknown)], almost).await);
    }
}
