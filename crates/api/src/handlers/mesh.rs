use crate::dto::system::{
    MembershipResponse, MeshEnrollmentRequest, MeshEnrollmentResponse, MeshResponse,
    MeshRevokeRequest,
};
use crate::extract::{ApiJson, ApiPath};
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::time::TimestampMs;
use secrecy::ExposeSecret as _;
use std::time::Duration;

/// This node's view of the mesh.
#[utoipa::path(
    get,
    path = "/api/v1/mesh",
    tag = "mesh",
    description = "Peers as observed by this node, and Corrosion's replication signals. Each node \
has its own view; views converge but are never global. When `local_isolated` is true this node \
cannot read its own storage and peer liveness is frozen.",
    responses(
        (status = 200, description = "Mesh view", body = MeshResponse),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `mesh:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_mesh(
    auth: Auth,
    State(state): State<AppState>,
) -> Result<Json<MeshResponse>, ApiError> {
    auth.require(Scope::MeshRead)?;
    let mut response = MeshResponse::from(&state.mesh.mesh_view());
    response.membership = state
        .mesh_admin
        .membership(&auth.principal)
        .await?
        .as_ref()
        .map(MembershipResponse::from);
    Ok(Json(response))
}

/// Admit a node.
#[utoipa::path(
    post,
    path = "/api/v1/mesh/enrollments",
    operation_id = "create_mesh_enrollment",
    tag = "mesh",
    description = "Creates a one-time enrollment package for a new node; run `meshuptime join \
--package <file>` on it. The package is a secret shown once (`Cache-Control: no-store`): it \
carries a one-time token and the mesh's CA. Needs `mesh:write` from a session created in the \
last 15 minutes or the bootstrap token (admitting a node mints a credential; API tokens never \
do). Only nodes that manage their mesh (orchestration) can do this.",
    request_body(content = MeshEnrollmentRequest, content_type = "application/json"),
    responses(
        (status = 201, description = "Created; hand `package` to the new node now", body = MeshEnrollmentResponse),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `mesh:write`, not a recent session, an API token, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`mesh-not-managed`: this node does not manage its mesh", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name, role, lifetime or node id", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The mesh registry is unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_enrollment(
    auth: Auth,
    State(state): State<AppState>,
    ApiJson(body): ApiJson<MeshEnrollmentRequest>,
) -> Result<Response, ApiError> {
    let ttl = Duration::from_secs(u64::from(body.ttl_minutes.unwrap_or(60)) * 60);
    let issued = state
        .mesh_admin
        .create_enrollment(
            &auth.principal,
            &body.name,
            body.role
                .map_or(meshuptime_domain::membership::MeshRole::Full, Into::into),
            ttl,
            body.node_id.map(NodeId::from_uuid),
        )
        .await?;
    let created = MeshEnrollmentResponse {
        package: issued.package.expose_secret().to_string(),
        enrollment_id: issued.enrollment_id,
        expires_at: TimestampMs(issued.expires_at.0).to_rfc3339(),
        endpoints: issued.endpoints,
    };
    let mut response = (StatusCode::CREATED, Json(created)).into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// Revoke a node.
#[utoipa::path(
    post,
    path = "/api/v1/mesh/nodes/{id}/revoke",
    tag = "mesh",
    description = "Revokes a node permanently. Members refuse it on the peer protocol at once; \
Corrosion refuses its connections once the new revocation list is installed (each member \
restarts its agent). Needs `mesh:write`; sessions must be younger than 15 minutes.",
    params(("id" = Uuid, Path, description = "Node id")),
    request_body(content = MeshRevokeRequest, content_type = "application/json"),
    responses(
        (status = 204, description = "Revoked (or already revoked)"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `mesh:write`, not a recent session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`mesh-not-managed`, or `self-revocation`: a node cannot revoke itself", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid reason", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The mesh registry is unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn revoke_node(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<uuid::Uuid>,
    ApiJson(body): ApiJson<MeshRevokeRequest>,
) -> Result<StatusCode, ApiError> {
    state
        .mesh_admin
        .revoke(&auth.principal, NodeId::from_uuid(id), &body.reason)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
