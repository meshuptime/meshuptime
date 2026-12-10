use super::node::PeerResponse;
use super::rfc3339;
use meshuptime_domain::mesh::{MeshView, ReadinessSnapshot, TransportSignals, WarmupState};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct SystemResponse {
    pub node_id: Uuid,
    /// Cluster UUID from this member's enrolled identity; null on unmanaged nodes.
    pub cluster_id: Option<Uuid>,
    pub node_name: String,
    pub region: String,
    pub app_version: String,
    pub git_sha: String,
    /// Storage schema version this build requires.
    pub schema_version: u32,
    /// Pinned Corrosion release.
    pub corrosion_version: String,
    /// `standalone` or `mesh`.
    pub mesh_mode: String,
    pub started_at: String,
    pub uptime_seconds: u64,
}

/// Corrosion's own replication signals (informational; never used for readiness).
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct TransportResponse {
    pub gaps: Option<i64>,
    pub members: Option<i64>,
    pub p99_lag_seconds: Option<f64>,
    pub queue_size: Option<u64>,
    pub observed_at: String,
}

impl From<&TransportSignals> for TransportResponse {
    fn from(t: &TransportSignals) -> Self {
        TransportResponse {
            gaps: t.gaps,
            members: t.members,
            p99_lag_seconds: t.p99_lag_secs,
            queue_size: t.queue_size,
            observed_at: rfc3339(t.observed_at),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshResponse {
    pub local_node_id: Uuid,
    /// This node's own storage reads are failing: peer liveness below is frozen.
    pub local_isolated: bool,
    pub peers: Vec<PeerResponse>,
    pub transport: Option<TransportResponse>,
    /// Membership kept apart by kind; present when this node manages its mesh.
    pub membership: Option<MembershipResponse>,
}

impl From<&MeshView> for MeshResponse {
    fn from(m: &MeshView) -> Self {
        MeshResponse {
            local_node_id: m.local_node.as_uuid(),
            local_isolated: m.local_isolated,
            peers: m.peers.iter().map(PeerResponse::from).collect(),
            transport: m.transport.as_ref().map(TransportResponse::from),
            membership: None,
        }
    }
}

/// A member's role in the mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MeshRoleDto {
    Full,
    Api,
    Worker,
}

impl From<meshuptime_domain::membership::MeshRole> for MeshRoleDto {
    fn from(r: meshuptime_domain::membership::MeshRole) -> Self {
        use meshuptime_domain::membership::MeshRole as R;
        match r {
            R::Full => MeshRoleDto::Full,
            R::Api => MeshRoleDto::Api,
            R::Worker => MeshRoleDto::Worker,
        }
    }
}

impl From<MeshRoleDto> for meshuptime_domain::membership::MeshRole {
    fn from(r: MeshRoleDto) -> Self {
        use meshuptime_domain::membership::MeshRole as R;
        match r {
            MeshRoleDto::Full => R::Full,
            MeshRoleDto::Api => R::Api,
            MeshRoleDto::Worker => R::Worker,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct MemberResponse {
    pub node_id: Uuid,
    pub name: String,
    pub role: MeshRoleDto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReachablePeerResponse {
    pub node_id: Uuid,
    pub name: String,
    pub role: MeshRoleDto,
    /// The peer holds the certificate authority.
    pub authority: bool,
    pub verified_at: String,
}

/// The kinds of membership the mesh keeps apart: enrolled members, peers this node verified,
/// Corrosion's own members, and members by role.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct MembershipResponse {
    /// Enrolled and not revoked.
    pub authorized_members: Vec<MemberResponse>,
    pub revoked: Vec<Uuid>,
    /// Verified by this node over the peer protocol recently.
    pub reachable_peers: Vec<ReachablePeerResponse>,
    /// SWIM members this node's Corrosion agent reports (absent when it could not be asked).
    pub database_members: Option<u64>,
    /// Authorized members that hold a database replica.
    pub replication_peers: Vec<Uuid>,
    pub api_replicas: Vec<Uuid>,
    pub workers: Vec<Uuid>,
    /// This node holds the certificate authority.
    pub authority: bool,
}

impl From<&meshuptime_application::MembershipView> for MembershipResponse {
    fn from(v: &meshuptime_application::MembershipView) -> Self {
        MembershipResponse {
            authorized_members: v
                .authorized_members
                .iter()
                .map(|m| MemberResponse {
                    node_id: m.node_id.as_uuid(),
                    name: m.name.clone(),
                    role: m.role.into(),
                })
                .collect(),
            revoked: v.revoked.iter().map(|n| n.as_uuid()).collect(),
            reachable_peers: v
                .reachable_peers
                .iter()
                .map(|p| ReachablePeerResponse {
                    node_id: p.node_id.as_uuid(),
                    name: p.name.clone(),
                    role: p.role.into(),
                    authority: p.authority,
                    verified_at: p.verified_at.to_rfc3339(),
                })
                .collect(),
            database_members: v.database_members.map(|n| n as u64),
            replication_peers: v.replication_peers.iter().map(|n| n.as_uuid()).collect(),
            api_replicas: v.api_replicas.iter().map(|n| n.as_uuid()).collect(),
            workers: v.workers.iter().map(|n| n.as_uuid()).collect(),
            authority: v.authority,
        }
    }
}

/// Admit a node: a one-time enrollment package for it.
#[derive(Clone, Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MeshEnrollmentRequest {
    /// The new node's name, 1–64 characters.
    pub name: String,
    /// Defaults to `full` (a database replica).
    pub role: Option<MeshRoleDto>,
    /// How long the package works: 1–10080 minutes (default 60).
    pub ttl_minutes: Option<u32>,
    /// Re-enroll this existing node identity (after its certificate expired).
    pub node_id: Option<Uuid>,
}

/// The package to hand to the new node (`meshuptime join --package <file>`). Shown once.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct MeshEnrollmentResponse {
    pub package: String,
    pub enrollment_id: Uuid,
    pub expires_at: String,
    /// The enrollment endpoints the package names, tried in order.
    pub endpoints: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MeshRevokeRequest {
    /// Why (recorded with the revocation; at most 200 characters).
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarmupDto {
    NotRequired,
    Waiting,
    Complete,
    /// Serving although the initial sync could not be verified.
    TimedOut,
}

impl From<WarmupState> for WarmupDto {
    fn from(w: WarmupState) -> Self {
        match w {
            WarmupState::NotRequired => WarmupDto::NotRequired,
            WarmupState::Waiting => WarmupDto::Waiting,
            WarmupState::Complete => WarmupDto::Complete,
            WarmupState::TimedOut => WarmupDto::TimedOut,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, ToSchema)]
pub struct ReadinessDto {
    pub ready: bool,
    pub local_read_ok: bool,
    pub local_write_ok: bool,
    pub schema_ok: bool,
    pub warmup: WarmupDto,
    pub shutting_down: bool,
}

impl From<ReadinessSnapshot> for ReadinessDto {
    fn from(r: ReadinessSnapshot) -> Self {
        ReadinessDto {
            ready: r.ready,
            local_read_ok: r.local_read_ok,
            local_write_ok: r.local_write_ok,
            schema_ok: r.schema_ok,
            warmup: r.warmup.into(),
            shutting_down: r.shutting_down,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshSummary {
    pub peers: usize,
    pub alive: usize,
    pub suspect: usize,
    pub down: usize,
    pub unknown: usize,
    pub left: usize,
    pub local_isolated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MonitoringStatus {
    /// This node runs checks (its monitoring engine is on and it has the worker role).
    Running,
    /// This node runs no checks: monitoring is disabled here, or the node is not a worker.
    /// Other nodes may still check monitors; health is mesh-wide.
    NotRunning,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, ToSchema)]
pub struct MonitoringSummary {
    pub status: MonitoringStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, ToSchema)]
pub struct ProcessSummary {
    pub uptime_seconds: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverallStatus {
    Ok,
    Degraded,
}

/// A detailed view of this node's health, for operators.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct HealthResponse {
    pub status: OverallStatus,
    pub process: ProcessSummary,
    pub readiness: ReadinessDto,
    pub mesh: MeshSummary,
    pub replication: Option<TransportResponse>,
    pub monitoring: MonitoringSummary,
}
