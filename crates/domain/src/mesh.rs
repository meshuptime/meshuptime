//! Snapshots of this node's view of itself and the mesh (spec §25 health concepts).

use crate::ids::NodeId;
use crate::liveness::Liveness;
use crate::time::TimestampMs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WarmupState {
    /// Standalone mode, or the local database already held data.
    NotRequired,
    /// Fresh local database in mesh mode: waiting for the initial sync.
    Waiting,
    Complete,
    /// Gave up waiting; serving, but the sync could not be verified.
    TimedOut,
}

impl WarmupState {
    pub fn allows_ready(&self) -> bool {
        !matches!(self, Self::Waiting)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadinessSnapshot {
    pub ready: bool,
    pub local_read_ok: bool,
    pub local_write_ok: bool,
    pub schema_ok: bool,
    pub warmup: WarmupState,
    pub shutting_down: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TransportSignals {
    pub gaps: Option<i64>,
    pub members: Option<i64>,
    pub p99_lag_secs: Option<f64>,
    pub queue_size: Option<u64>,
    pub observed_at: TimestampMs,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PeerView {
    pub node_id: NodeId,
    pub name: String,
    pub region: String,
    pub liveness: Liveness,
    pub since_change_ms: Option<u64>,
    pub skew_estimate_ms: Option<i64>,
    pub ready: Option<bool>,
    pub app_version: String,
    pub schema_version: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeshView {
    pub local_node: NodeId,
    /// Our own storage reads are failing: peer liveness is frozen, not trustworthy.
    pub local_isolated: bool,
    pub peers: Vec<PeerView>,
    pub transport: Option<TransportSignals>,
}
