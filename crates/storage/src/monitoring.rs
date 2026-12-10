//! Replicated monitoring state: each probe node's verdict per monitor, heartbeat ping tokens
//! and the newest ping each node received (ADR-0003: bounded, never raw history).
//!
//! Every row has one writer: a probe state and a ping row belong to their node, a token to
//! the node that issued it (insert-only). Writes go through one atomic, bounded batch.

use crate::{Loaded, StorageError, WriteReceipt};
use async_trait::async_trait;
use meshuptime_domain::ids::{MonitorId, NodeId};
use meshuptime_domain::monitor::{
    HeartbeatPing, HeartbeatToken, ProbeState, validate_heartbeat_ping, validate_heartbeat_token,
    validate_probe_state,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitoringWrite {
    /// The probe node's own row for a monitor, replaced by its every write, the schema 6 streak
    /// columns included. For one-runner monitors (spec version 3), which only nodes on schema 6
    /// or newer run or read.
    PutProbeState(ProbeState),
    /// The same row without the schema 6 streak columns (`window_start_ms`, `failures`,
    /// `successes`, `errors`, `target`): they keep their stored values, or their defaults when
    /// the row is new, whatever `ProbeState` holds. For multi-runner monitors, which nodes on
    /// schema 5 still run and read: Corrosion leaves a change that touches a column a node does
    /// not have unapplied there until it restarts (upstream #620).
    PutProbeVerdict(ProbeState),
    /// The probe node withdraws its own row when it stops checking the monitor: the row stays
    /// (verdict `withdrawn`) and readers skip it, because deleting a key and re-inserting it
    /// later hits Corrosion #596. The node's next put revives it.
    WithdrawProbeState {
        monitor_id: MonitorId,
        node_id: NodeId,
        at_ms: i64,
    },
    /// Insert-only, by the issuing node.
    InsertHeartbeatToken(HeartbeatToken),
    /// The receiving node's own row; only a newer ping replaces it.
    PutHeartbeatPing(HeartbeatPing),
}

impl MonitoringWrite {
    /// Whether the write touches a schema 6 column. A node on an older schema cannot apply a
    /// transaction that does (upstream #620), so such writes never share a batch with others.
    pub fn needs_schema_6(&self) -> bool {
        matches!(self, MonitoringWrite::PutProbeState(_))
    }
}

/// The largest monitoring batch a store accepts (keeps each Corrosion version small).
pub const MAX_MONITORING_BATCH: usize = 16;
/// Rows one read returns at most.
pub const MAX_MONITORING_ROWS: u32 = 100_000;

pub fn validate_monitoring_batch(writes: &[MonitoringWrite]) -> Result<(), StorageError> {
    if writes.len() > MAX_MONITORING_BATCH {
        return Err(StorageError::Rejected(format!(
            "a monitoring batch has at most {MAX_MONITORING_BATCH} writes"
        )));
    }
    for w in writes {
        let checked = match w {
            MonitoringWrite::PutProbeState(s) | MonitoringWrite::PutProbeVerdict(s) => {
                validate_probe_state(s)
            }
            MonitoringWrite::WithdrawProbeState { .. } => Ok(()),
            MonitoringWrite::InsertHeartbeatToken(t) => validate_heartbeat_token(t),
            MonitoringWrite::PutHeartbeatPing(p) => validate_heartbeat_ping(p),
        };
        checked.map_err(StorageError::Rejected)?;
    }
    Ok(())
}

#[async_trait]
pub trait MonitoringState: Send + Sync + 'static {
    /// Commits every write atomically; `Rejected` (nothing written) when a row is invalid.
    async fn apply_monitoring(
        &self,
        writes: &[MonitoringWrite],
    ) -> Result<WriteReceipt, StorageError>;
    /// Every probe node's verdict on `monitor`, by node id.
    async fn probe_states(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<ProbeState>>, StorageError>;
    /// Every verdict, by monitor then node.
    async fn all_probe_states(&self) -> Result<Vec<Loaded<ProbeState>>, StorageError>;
    async fn heartbeat_token(
        &self,
        token_hash: &str,
    ) -> Result<Option<Loaded<HeartbeatToken>>, StorageError>;
    async fn heartbeat_tokens(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<HeartbeatToken>>, StorageError>;
    /// The newest ping each node received for `monitor`, by node id.
    async fn heartbeat_pings(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<HeartbeatPing>>, StorageError>;
    /// Every ping row, by monitor then node.
    async fn all_heartbeat_pings(&self) -> Result<Vec<Loaded<HeartbeatPing>>, StorageError>;
}
