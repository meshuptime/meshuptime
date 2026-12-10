use meshuptime_domain::mesh::{ReadinessSnapshot, WarmupState};
use std::time::{Duration, Instant};

/// Heartbeat intervals without a successful write before the node reports not ready.
const WRITE_INTERVALS: u32 = 3;

#[derive(Clone, Copy, Debug)]
pub struct ReadinessInputs {
    pub local_read_ok: bool,
    pub last_write_ok_at: Option<Instant>,
    pub heartbeat_interval: Duration,
    pub schema_ok: bool,
    pub warmup: WarmupState,
    pub shutting_down: bool,
    pub now: Instant,
}

/// Ready = local reads work, a heartbeat write succeeded within the last three intervals, the
/// schema is compatible, warm-up allows it, and the node is not shutting down. Peer
/// reachability is deliberately not an input (ADR-0014).
pub fn compute_readiness(i: ReadinessInputs) -> ReadinessSnapshot {
    let local_write_ok = i.last_write_ok_at.is_some_and(|t| {
        i.now.saturating_duration_since(t) <= i.heartbeat_interval * WRITE_INTERVALS
    });
    ReadinessSnapshot {
        ready: i.local_read_ok
            && local_write_ok
            && i.schema_ok
            && i.warmup.allows_ready()
            && !i.shutting_down,
        local_read_ok: i.local_read_ok,
        local_write_ok,
        schema_ok: i.schema_ok,
        warmup: i.warmup,
        shutting_down: i.shutting_down,
    }
}
