//! Repository interfaces (ADR-0009). Application services depend on these traits only; the
//! Corrosion implementation lives in `meshuptime-storage-corrosion`, an in-memory one here.
//!
//! Every write is idempotent by construction (fixed ids, `ON CONFLICT DO NOTHING`, absolute
//! or guarded upserts), so implementations may retry ambiguous writes. Reads return rows that
//! failed validation as `Err(InvalidRow)` instead of dropping them silently.

mod alerting;
mod auth;
mod error;
mod mesh;
mod types;

#[cfg(feature = "contract")]
pub mod contract;
#[cfg(feature = "memory")]
pub mod memory;
pub mod monitoring;

pub use alerting::{
    AlertingState, AlertingWrite, DocCounts, DocHead, MAX_ALERTING_BATCH, MAX_ALERTING_BATCH_BYTES,
    MAX_ALERTING_ROWS, pack_alerting, validate_alerting_batch, validate_notification,
};
/// Implementors of these traits need the same attribute macro.
pub use async_trait::async_trait;
pub use auth::{
    AuditRepository, AuthWrite, MAX_AUTH_BATCH, UserRepository, check_credential_kinds,
    kind_checked_credentials, validate_batch,
};
pub use error::StorageError;
pub use mesh::{MAX_MESH_BATCH, MAX_MESH_ROWS, MeshRegistry, MeshWrite, validate_mesh_batch};
pub use monitoring::{
    MAX_MONITORING_BATCH, MAX_MONITORING_ROWS, MonitoringState, MonitoringWrite,
    validate_monitoring_batch,
};
pub use types::{
    AuditKey, HistoryKey, InsertOutcome, InvalidRow, KeysetPage, Loaded, MonitorIdentity,
    ReplicationSignals, SchemaStatus, WriteReceipt,
};

use meshuptime_domain::ids::{MonitorId, NodeId, OperationId, RevisionId};
use meshuptime_domain::monitor::MonitorRevision;
use meshuptime_domain::node::{NodeHeartbeat, NodeRegistration};
use std::time::Duration;

#[async_trait]
pub trait MonitorRepository: Send + Sync + 'static {
    /// Insert the identity row (if absent) and the first revision, atomically. The outcome
    /// refers to the revision.
    async fn create(
        &self,
        identity: &MonitorIdentity,
        first: &MonitorRevision,
    ) -> Result<InsertOutcome, StorageError>;
    /// The identity row; `Some(Err)` when the stored row fails validation.
    async fn get_identity(
        &self,
        id: MonitorId,
    ) -> Result<Option<Loaded<MonitorIdentity>>, StorageError>;
    /// Identities of the referenced monitors only. Network stores batch this lookup.
    async fn identities_for(
        &self,
        ids: &[MonitorId],
    ) -> Result<Vec<Loaded<MonitorIdentity>>, StorageError> {
        let mut rows = Vec::new();
        for id in ids {
            if let Some(row) = self.get_identity(*id).await? {
                rows.push(row);
            }
        }
        Ok(rows)
    }
    /// Identity rows in ascending raw `monitor_id` text order, strictly after `after` (the
    /// `last_key` of the previous page).
    async fn list_identities(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<MonitorIdentity, String>, StorageError>;
    async fn count_monitors(&self) -> Result<u64, StorageError>;
}

#[async_trait]
pub trait MonitorRevisionRepository: Send + Sync + 'static {
    async fn append(&self, revision: &MonitorRevision) -> Result<InsertOutcome, StorageError>;
    async fn get(&self, id: RevisionId) -> Result<Option<Loaded<MonitorRevision>>, StorageError>;
    /// Every revision written by the operation (idempotency replay detection).
    async fn find_by_op(
        &self,
        op: &OperationId,
    ) -> Result<Vec<Loaded<MonitorRevision>>, StorageError>;
    /// Every revision of the given monitors (head selection runs on the validated set).
    async fn revisions_for(
        &self,
        monitors: &[MonitorId],
    ) -> Result<Vec<Loaded<MonitorRevision>>, StorageError>;
    /// Revisions of one monitor ordered by raw `(clock_ms, revision_id)` descending, strictly
    /// before `before` (the `last_key` of the previous page).
    async fn history(
        &self,
        monitor: MonitorId,
        before: Option<HistoryKey>,
        limit: u32,
    ) -> Result<KeysetPage<MonitorRevision, HistoryKey>, StorageError>;
    /// Delete revisions (compaction); returns how many existed.
    async fn delete(&self, ids: &[RevisionId]) -> Result<u64, StorageError>;
    async fn count_revisions(&self) -> Result<u64, StorageError>;
}

#[async_trait]
pub trait NodeRepository: Send + Sync + 'static {
    /// Absolute upsert of this node's own registration.
    async fn upsert_registration(
        &self,
        registration: &NodeRegistration,
    ) -> Result<WriteReceipt, StorageError>;
    /// Guarded upsert: ignored when it would move the same boot's `seq` backwards.
    async fn write_heartbeat(
        &self,
        heartbeat: &NodeHeartbeat,
    ) -> Result<WriteReceipt, StorageError>;
    async fn registrations(&self) -> Result<Vec<Loaded<NodeRegistration>>, StorageError>;
    async fn registration(
        &self,
        id: NodeId,
    ) -> Result<Option<Loaded<NodeRegistration>>, StorageError>;
    async fn heartbeats(&self) -> Result<Vec<Loaded<NodeHeartbeat>>, StorageError>;
    async fn count_nodes(&self) -> Result<u64, StorageError>;
}

#[async_trait]
pub trait StorageHealth: Send + Sync + 'static {
    /// Round-trip a trivial read.
    async fn ping(&self) -> Result<Duration, StorageError>;
    async fn schema_status(&self) -> Result<SchemaStatus, StorageError>;
    /// Replication signals, when the backend has any.
    async fn replication(&self) -> Result<Option<ReplicationSignals>, StorageError>;
}
