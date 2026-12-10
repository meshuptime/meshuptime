//! Application-level node identity and heartbeats (ADR-0007).

use crate::ids::{ActorId, BootId, NodeId};
use crate::monitor::MonitorType;
use crate::time::TimestampMs;
use std::collections::BTreeMap;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    Api,
    Worker,
}

impl NodeRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Worker => "worker",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "api" => Some(Self::Api),
            "worker" => Some(Self::Worker),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GeoPoint {
    pub lat: f64,
    pub lon: f64,
}

/// A node's self-description; written only by that node.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeRegistration {
    pub node_id: NodeId,
    pub name: String,
    pub region: String,
    pub deployment_id: String,
    pub app_version: String,
    pub schema_version: u32,
    pub corrosion_actor_id: Option<ActorId>,
    pub roles: Vec<NodeRole>,
    pub capabilities: Vec<MonitorType>,
    pub capacity: u32,
    pub labels: BTreeMap<String, String>,
    pub geo: Option<GeoPoint>,
    pub registered_at: TimestampMs,
    pub updated_at: TimestampMs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeRunState {
    Running,
    /// The node announced a graceful departure.
    Stopping,
}

impl NodeRunState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopping => "stopping",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "running" => Some(Self::Running),
            "stopping" => Some(Self::Stopping),
            _ => None,
        }
    }
}

/// Liveness signal; written only by the node it describes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeHeartbeat {
    pub node_id: NodeId,
    pub boot_id: BootId,
    pub seq: u64,
    pub sent_at: TimestampMs,
    pub state: NodeRunState,
    pub ready: bool,
}

pub const NODE_NAME_MAX_CHARS: usize = 64;
pub const NODE_LABELS_MAX: usize = 32;
/// Labels are replicated as one JSON column; this bound keeps a registration write inside one
/// Corrosion broadcast chunk (upstream #628) whatever characters the labels use.
pub const NODE_LABELS_JSON_MAX_BYTES: usize = 2048;

/// Invariants checked on registrations, including ones read back from replicated state.
pub fn validate_registration(r: &NodeRegistration) -> Result<(), String> {
    let short = |field: &str, v: &str, allow_empty: bool| -> Result<(), String> {
        let n = v.chars().count();
        if (!allow_empty && n == 0) || n > NODE_NAME_MAX_CHARS || v.chars().any(char::is_control) {
            return Err(format!(
                "{field} must be {}1-{NODE_NAME_MAX_CHARS} printable characters",
                if allow_empty { "0 or " } else { "" }
            ));
        }
        Ok(())
    };
    short("name", &r.name, false)?;
    short("region", &r.region, false)?;
    short("deployment_id", &r.deployment_id, true)?;
    short("app_version", &r.app_version, true)?;
    if r.labels.len() > NODE_LABELS_MAX {
        return Err(format!("at most {NODE_LABELS_MAX} labels"));
    }
    for (k, v) in &r.labels {
        short("label key", k, false)?;
        short("label value", v, true)?;
    }
    let labels_bytes = serde_json::to_string(&r.labels).map_or(usize::MAX, |s| s.len());
    if labels_bytes > NODE_LABELS_JSON_MAX_BYTES {
        return Err(format!(
            "labels must serialize to at most {NODE_LABELS_JSON_MAX_BYTES} bytes of JSON (got {labels_bytes})"
        ));
    }
    if let Some(g) = r.geo
        && (!(-90.0..=90.0).contains(&g.lat) || !(-180.0..=180.0).contains(&g.lon))
    {
        return Err("geo must be lat -90..90, lon -180..180".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn reg() -> NodeRegistration {
        NodeRegistration {
            node_id: NodeId::from_uuid(Uuid::from_u128(1)),
            name: "node-a".into(),
            region: "eu-west".into(),
            deployment_id: "dev".into(),
            app_version: "0.1.0".into(),
            schema_version: 1,
            corrosion_actor_id: None,
            roles: vec![NodeRole::Api, NodeRole::Worker],
            capabilities: vec![MonitorType::Http],
            capacity: 100,
            labels: BTreeMap::new(),
            geo: None,
            registered_at: TimestampMs(1),
            updated_at: TimestampMs(2),
        }
    }

    #[test]
    fn valid_registration_passes() {
        assert_eq!(validate_registration(&reg()), Ok(()));
    }

    #[test]
    fn registration_limits_are_enforced() {
        let mut r = reg();
        r.name = String::new();
        assert!(validate_registration(&r).is_err());
        let mut r = reg();
        r.region = "r".repeat(65);
        assert!(validate_registration(&r).is_err());
        let mut r = reg();
        r.geo = Some(GeoPoint {
            lat: 91.0,
            lon: 0.0,
        });
        assert!(validate_registration(&r).is_err());
        let mut r = reg();
        r.labels = (0..33).map(|i| (format!("k{i}"), "v".into())).collect();
        assert!(validate_registration(&r).is_err());
    }

    #[test]
    fn roles_and_run_state_round_trip_as_lowercase_words() {
        assert_eq!(NodeRole::parse("worker"), Some(NodeRole::Worker));
        assert_eq!(NodeRole::Api.as_str(), "api");
        assert_eq!(
            NodeRunState::parse("stopping"),
            Some(NodeRunState::Stopping)
        );
        assert_eq!(NodeRunState::parse("bogus"), None);
    }

    #[test]
    fn labels_are_limited_in_serialized_bytes() {
        // Each write must fit one Corrosion broadcast chunk (#628), whatever the characters.
        let mut r = reg();
        for i in 0..8 {
            r.labels
                .insert(format!("{i}{}", "😀".repeat(63)), "😀".repeat(64));
        }
        assert!(serde_json::to_string(&r.labels).unwrap().len() > NODE_LABELS_JSON_MAX_BYTES);
        assert!(validate_registration(&r).unwrap_err().contains("labels"));
        r.labels.clear();
        r.labels.insert("k".into(), "v".repeat(64));
        assert!(validate_registration(&r).is_ok());
    }
}
