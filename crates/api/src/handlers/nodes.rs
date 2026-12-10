use crate::dto::node::{NodeList, NodeResponse};
use crate::extract::ApiPath;
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::NodeId;

/// List registered nodes.
#[utoipa::path(
    get,
    path = "/api/v1/nodes",
    tag = "nodes",
    description = "Every node registered in this node's replica, with liveness as observed by this \
node (`self` for itself). Liveness comes from heartbeats changing, measured on this node's clock.",
    responses(
        (status = 200, description = "Registered nodes", body = NodeList),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `nodes:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_nodes(
    auth: Auth,
    State(state): State<AppState>,
) -> Result<Json<NodeList>, ApiError> {
    auth.require(Scope::NodesRead)?;
    let nodes = state.nodes.list().await?;
    Ok(Json(NodeList {
        items: nodes
            .iter()
            .map(|d| NodeResponse::new(d, d.registration.node_id == state.node_id))
            .collect(),
    }))
}

/// Get one node.
#[utoipa::path(
    get,
    path = "/api/v1/nodes/{id}",
    tag = "nodes",
    params(("id" = uuid::Uuid, Path, description = "Node id")),
    responses(
        (status = 200, description = "The node", body = NodeResponse),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `nodes:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not registered in this node's replica", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_node(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<NodeId>,
) -> Result<Json<NodeResponse>, ApiError> {
    auth.require(Scope::NodesRead)?;
    let detail = state.nodes.get(id).await?;
    Ok(Json(NodeResponse::new(&detail, id == state.node_id)))
}
