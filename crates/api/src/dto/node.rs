use super::rfc3339;
use meshuptime_application::NodeDetail;
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::PeerView;
use meshuptime_domain::monitor::MonitorType;
use meshuptime_domain::node::NodeRole;
use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::ToSchema;
use uuid::Uuid;

/// Liveness as observed by the serving node; `self` is the serving node itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LivenessDto {
    #[serde(rename = "self")]
    #[schema(rename = "self")]
    Local,
    Unknown,
    Alive,
    Suspect,
    Down,
    Left,
}

impl From<Liveness> for LivenessDto {
    fn from(l: Liveness) -> Self {
        match l {
            Liveness::Unknown => LivenessDto::Unknown,
            Liveness::Alive => LivenessDto::Alive,
            Liveness::Suspect => LivenessDto::Suspect,
            Liveness::Down => LivenessDto::Down,
            Liveness::Left => LivenessDto::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, ToSchema)]
pub struct GeoDto {
    pub lat: f64,
    pub lon: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct NodeResponse {
    pub id: Uuid,
    pub name: String,
    pub region: String,
    pub deployment_id: String,
    pub app_version: String,
    pub schema_version: u32,
    /// Corrosion actor (site id) the node writes with.
    pub corrosion_actor_id: Option<String>,
    pub roles: Vec<String>,
    pub capabilities: Vec<String>,
    pub capacity: u32,
    pub labels: BTreeMap<String, String>,
    pub geo: Option<GeoDto>,
    pub registered_at: String,
    pub updated_at: String,
    /// The node serving this request.
    pub local: bool,
    pub liveness: LivenessDto,
    /// Milliseconds since the serving node last saw this node's heartbeat change.
    pub since_change_ms: Option<u64>,
    /// Smallest observed (local clock − heartbeat send time): clock skew plus replication delay.
    pub skew_estimate_ms: Option<i64>,
    /// Readiness reported in the node's latest heartbeat.
    pub ready: Option<bool>,
}

impl NodeResponse {
    pub fn new(d: &NodeDetail, local: bool) -> Self {
        let r = &d.registration;
        NodeResponse {
            id: r.node_id.as_uuid(),
            name: r.name.clone(),
            region: r.region.clone(),
            deployment_id: r.deployment_id.clone(),
            app_version: r.app_version.clone(),
            schema_version: r.schema_version,
            corrosion_actor_id: r
                .corrosion_actor_id
                .as_ref()
                .map(|a| a.as_str().to_string()),
            roles: r
                .roles
                .iter()
                .map(NodeRole::as_str)
                .map(str::to_string)
                .collect(),
            capabilities: r
                .capabilities
                .iter()
                .map(MonitorType::as_str)
                .map(str::to_string)
                .collect(),
            capacity: r.capacity,
            labels: r.labels.clone(),
            geo: r.geo.map(|g| GeoDto {
                lat: g.lat,
                lon: g.lon,
            }),
            registered_at: rfc3339(r.registered_at),
            updated_at: rfc3339(r.updated_at),
            local,
            liveness: if local {
                LivenessDto::Local
            } else {
                d.peer
                    .as_ref()
                    .map_or(LivenessDto::Unknown, |p| p.liveness.into())
            },
            since_change_ms: d.peer.as_ref().and_then(|p| p.since_change_ms),
            skew_estimate_ms: d.peer.as_ref().and_then(|p| p.skew_estimate_ms),
            ready: d.peer.as_ref().and_then(|p| p.ready),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct NodeList {
    pub items: Vec<NodeResponse>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct PeerResponse {
    pub id: Uuid,
    pub name: String,
    pub region: String,
    pub liveness: LivenessDto,
    pub since_change_ms: Option<u64>,
    pub skew_estimate_ms: Option<i64>,
    pub ready: Option<bool>,
    pub app_version: String,
    pub schema_version: u32,
}

impl From<&PeerView> for PeerResponse {
    fn from(p: &PeerView) -> Self {
        PeerResponse {
            id: p.node_id.as_uuid(),
            name: p.name.clone(),
            region: p.region.clone(),
            liveness: p.liveness.into(),
            since_change_ms: p.since_change_ms,
            skew_estimate_ms: p.skew_estimate_ms,
            ready: p.ready,
            app_version: p.app_version.clone(),
            schema_version: p.schema_version,
        }
    }
}
