use meshuptime_domain::mesh::WarmupState;
use std::time::{Duration, Instant};

/// Consecutive identical row-count observations that count as "stable".
pub const STABLE_STEPS_REQUIRED: u32 = 3;

#[derive(Clone, Copy, Debug)]
pub struct WarmupInput {
    /// A peer's heartbeat was seen changing since this node started.
    pub peer_heartbeat_seen: bool,
    /// Corrosion's sync gaps, when it reports them.
    pub gaps: Option<i64>,
    /// (monitors, revisions, nodes) in the local database.
    pub counts: (u64, u64, u64),
    pub now: Instant,
}

/// The initial sync, as warm-up observes it: a peer's heartbeat was seen changing, and
/// Corrosion reports no sync gaps (or does not report them).
pub fn sync_observed(peer_heartbeat_seen: bool, gaps: Option<i64>) -> bool {
    peer_heartbeat_seen && gaps.is_none_or(|g| g <= 0)
}

/// Warm-up after a fresh local database in mesh mode (ADR-0014): wait until a peer is seen,
/// Corrosion reports no gaps and the row counts stop moving, or until the timeout. Terminal
/// states never change.
#[derive(Clone, Debug)]
pub struct WarmupMachine {
    state: WarmupState,
    timeout: Duration,
    started: Instant,
    last_counts: Option<(u64, u64, u64)>,
    stable_steps: u32,
}

impl WarmupMachine {
    pub fn new(required: bool, timeout: Duration, started: Instant) -> Self {
        WarmupMachine {
            state: if required {
                WarmupState::Waiting
            } else {
                WarmupState::NotRequired
            },
            timeout,
            started,
            last_counts: None,
            stable_steps: 0,
        }
    }

    pub fn state(&self) -> WarmupState {
        self.state
    }

    pub fn step(&mut self, input: WarmupInput) -> WarmupState {
        if self.state != WarmupState::Waiting {
            return self.state;
        }
        if self.last_counts == Some(input.counts) {
            self.stable_steps += 1;
        } else {
            self.last_counts = Some(input.counts);
            self.stable_steps = 1;
        }
        let synced = sync_observed(input.peer_heartbeat_seen, input.gaps)
            && self.stable_steps >= STABLE_STEPS_REQUIRED;
        if synced {
            self.state = WarmupState::Complete;
        } else if input.now.saturating_duration_since(self.started) >= self.timeout {
            self.state = WarmupState::TimedOut;
        }
        self.state
    }
}
