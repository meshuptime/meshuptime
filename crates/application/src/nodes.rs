use crate::errors::read_error;
use crate::{AppError, MeshViewProvider};
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::mesh::PeerView;
use meshuptime_domain::node::NodeRegistration;
use meshuptime_storage::NodeRepository;
use std::sync::Arc;

/// A registered node and, when this node tracks it, its observed liveness.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeDetail {
    pub registration: NodeRegistration,
    pub peer: Option<PeerView>,
}

pub struct NodeService {
    nodes: Arc<dyn NodeRepository>,
    mesh: Arc<dyn MeshViewProvider>,
}

impl NodeService {
    pub fn new(nodes: Arc<dyn NodeRepository>, mesh: Arc<dyn MeshViewProvider>) -> Self {
        NodeService { nodes, mesh }
    }

    /// Every valid registration, ordered by node id.
    pub async fn list(&self) -> Result<Vec<NodeDetail>, AppError> {
        let registrations = self.nodes.registrations().await.map_err(read_error)?;
        let view = self.mesh.mesh_view();
        let mut out: Vec<NodeDetail> = registrations
            .into_iter()
            .filter_map(Result::ok)
            .map(|registration| NodeDetail {
                peer: view
                    .peers
                    .iter()
                    .find(|p| p.node_id == registration.node_id)
                    .cloned(),
                registration,
            })
            .collect();
        out.sort_by_key(|d| d.registration.node_id);
        Ok(out)
    }

    pub async fn get(&self, id: NodeId) -> Result<NodeDetail, AppError> {
        match self.nodes.registration(id).await.map_err(read_error)? {
            Some(Ok(registration)) => Ok(NodeDetail {
                peer: self
                    .mesh
                    .mesh_view()
                    .peers
                    .into_iter()
                    .find(|p| p.node_id == id),
                registration,
            }),
            // Absent, or a row that failed validation (counted by the store).
            _ => Err(AppError::NotFound),
        }
    }
}
