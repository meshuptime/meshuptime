use meshuptime_domain::ids::{ActorId, MonitorId, NodeId, OperationId};
use meshuptime_domain::time::TimestampMs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted,
    /// A row with the same primary key already existed; nothing changed.
    AlreadyExisted,
}

/// The immutable identity row of a monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorIdentity {
    pub monitor_id: MonitorId,
    pub created_at: TimestampMs,
    pub created_by: NodeId,
    pub created_op: Option<OperationId>,
}

/// A replicated row that failed validation (forged, corrupt, or written by a buggy peer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidRow {
    pub table: &'static str,
    /// The row's primary key as stored (raw text, possibly not a valid id).
    pub key: String,
    pub reason: String,
}

/// One keyset page: rows in key order, invalid ones included as `Err` so callers can skip
/// them without losing their place, and the raw key of the last row, from which the next
/// page continues. A page shorter than the requested limit is the last one.
#[derive(Clone, Debug, PartialEq)]
pub struct KeysetPage<T, K> {
    pub rows: Vec<Loaded<T>>,
    pub last_key: Option<K>,
}

/// A position in a monitor's history: the raw `(clock_ms, revision_id)` of a row.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HistoryKey {
    pub clock_ms: i64,
    pub revision_id: String,
}

/// A position in the audit log: the raw `(occurred_at_ms, event_id)` of a row.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AuditKey {
    pub occurred_at_ms: i64,
    pub event_id: String,
}

pub type Loaded<T> = Result<T, InvalidRow>;

/// What the store reported about a committed write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteReceipt {
    /// The local replica's actor (Corrosion site id); detects wiped databases and clones.
    pub actor_id: Option<ActorId>,
    /// Local commit version; `None` when nothing changed.
    pub version: Option<u64>,
    /// The row now holds what was written. `false` when a guarded write was ignored (a
    /// heartbeat whose `seq` is not above the stored one).
    pub applied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaStatus {
    pub compatible: bool,
    /// `table.column` entries this build needs but the store lacks.
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplicationSignals {
    pub gaps: Option<i64>,
    pub members: Option<i64>,
    pub p99_lag_secs: Option<f64>,
    pub queue_size: Option<u64>,
}
