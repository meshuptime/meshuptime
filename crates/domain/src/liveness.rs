//! Liveness as observed by *this* node (ADR-0007): a peer is alive while we keep seeing its
//! heartbeat change. Only our own monotonic clock is used, so wall-clock skew between nodes
//! cannot make a healthy peer look dead.

use crate::ids::{BootId, NodeId};
use crate::node::{NodeHeartbeat, NodeRunState};
use crate::time::TimestampMs;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Liveness {
    /// Not enough observations yet.
    Unknown,
    Alive,
    Suspect,
    Down,
    /// The peer announced a graceful departure.
    Left,
}

impl Liveness {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Alive => "alive",
            Self::Suspect => "suspect",
            Self::Down => "down",
            Self::Left => "left",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LivenessConfig {
    pub interval: Duration,
    /// Intervals without change before `Suspect`.
    pub suspect_after: u32,
    /// Intervals without change before `Down`.
    pub down_after: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerStatus {
    pub liveness: Liveness,
    /// Time since we last saw the heartbeat change, if we ever did.
    pub since_change: Option<Duration>,
    /// Smallest observed `local wall clock - sent_at`: clock offset plus replication delay.
    pub skew_estimate_ms: Option<i64>,
}

#[derive(Clone, Debug)]
struct PeerState {
    last_key: (BootId, u64, NodeRunState),
    first_seen: Instant,
    changed_at: Option<Instant>,
    min_skew: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct LivenessTracker {
    cfg: LivenessConfig,
    started: Instant,
    peers: HashMap<NodeId, PeerState>,
    reads_failing_since: Option<Instant>,
}

impl LivenessTracker {
    pub fn new(cfg: LivenessConfig, started: Instant) -> Self {
        Self {
            cfg,
            started,
            peers: HashMap::new(),
            reads_failing_since: None,
        }
    }

    pub fn observe(&mut self, hb: &NodeHeartbeat, now: Instant, local_wall: TimestampMs) {
        let key = (hb.boot_id, hb.seq, hb.state);
        let skew = local_wall.0.saturating_sub(hb.sent_at.0);
        match self.peers.get_mut(&hb.node_id) {
            None => {
                self.peers.insert(
                    hb.node_id,
                    PeerState {
                        last_key: key,
                        first_seen: now,
                        changed_at: None,
                        min_skew: None,
                    },
                );
            }
            Some(p) if p.last_key != key => {
                p.last_key = key;
                p.changed_at = Some(now);
                p.min_skew = Some(p.min_skew.map_or(skew, |m| m.min(skew)));
            }
            Some(_) => {}
        }
    }

    /// While our own storage reads fail we cannot see peers, so their liveness is frozen
    /// instead of decaying; the paused time is not counted afterwards.
    pub fn set_local_reads_ok(&mut self, ok: bool, now: Instant) {
        match (ok, self.reads_failing_since) {
            (false, None) => self.reads_failing_since = Some(now),
            (true, Some(since)) => {
                let paused = now.saturating_duration_since(since);
                self.started += paused;
                for p in self.peers.values_mut() {
                    p.first_seen += paused;
                    if let Some(c) = p.changed_at.as_mut() {
                        *c += paused;
                    }
                }
                self.reads_failing_since = None;
            }
            _ => {}
        }
    }

    pub fn local_isolated(&self) -> bool {
        self.reads_failing_since.is_some()
    }

    pub fn status(&self, node: NodeId, now: Instant) -> PeerStatus {
        let now = self.reads_failing_since.map_or(now, |since| since.min(now));
        let down_after = self.cfg.interval * self.cfg.down_after;
        let suspect_after = self.cfg.interval * self.cfg.suspect_after;
        let Some(p) = self.peers.get(&node) else {
            let liveness = if now.saturating_duration_since(self.started) >= down_after {
                Liveness::Down
            } else {
                Liveness::Unknown
            };
            return PeerStatus {
                liveness,
                since_change: None,
                skew_estimate_ms: None,
            };
        };
        if p.last_key.2 == NodeRunState::Stopping {
            return PeerStatus {
                liveness: Liveness::Left,
                since_change: p.changed_at.map(|c| now.saturating_duration_since(c)),
                skew_estimate_ms: p.min_skew,
            };
        }
        let (liveness, since_change) = match p.changed_at {
            None => {
                let waited = now.saturating_duration_since(p.first_seen);
                (
                    if waited >= down_after {
                        Liveness::Down
                    } else {
                        Liveness::Unknown
                    },
                    None,
                )
            }
            Some(c) => {
                let since = now.saturating_duration_since(c);
                let l = if since < suspect_after {
                    Liveness::Alive
                } else if since < down_after {
                    Liveness::Suspect
                } else {
                    Liveness::Down
                };
                (l, Some(since))
            }
        };
        PeerStatus {
            liveness,
            since_change,
            skew_estimate_ms: p.min_skew,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{BootId, NodeId};
    use crate::node::{NodeHeartbeat, NodeRunState};
    use crate::time::TimestampMs;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    const S: Duration = Duration::from_secs(1);

    fn cfg() -> LivenessConfig {
        LivenessConfig {
            interval: 5 * S,
            suspect_after: 3,
            down_after: 6,
        }
    }

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn hb(n: u128, boot: u128, seq: u64, sent: i64, state: NodeRunState) -> NodeHeartbeat {
        NodeHeartbeat {
            node_id: node(n),
            boot_id: BootId::from_uuid(Uuid::from_u128(boot)),
            seq,
            sent_at: TimestampMs(sent),
            state,
            ready: true,
        }
    }

    #[test]
    fn first_sighting_is_unknown_then_change_makes_alive_suspect_down() {
        let t0 = Instant::now();
        let mut t = LivenessTracker::new(cfg(), t0);
        t.observe(&hb(1, 1, 1, 0, NodeRunState::Running), t0, TimestampMs(0));
        assert_eq!(
            t.status(node(1), t0).liveness,
            Liveness::Unknown,
            "a single row may be stale"
        );
        let t1 = t0 + 5 * S;
        t.observe(
            &hb(1, 1, 2, 5_000, NodeRunState::Running),
            t1,
            TimestampMs(5_000),
        );
        assert_eq!(t.status(node(1), t1).liveness, Liveness::Alive);
        assert_eq!(t.status(node(1), t1 + 14 * S).liveness, Liveness::Alive);
        assert_eq!(t.status(node(1), t1 + 15 * S).liveness, Liveness::Suspect);
        assert_eq!(t.status(node(1), t1 + 29 * S).liveness, Liveness::Suspect);
        assert_eq!(t.status(node(1), t1 + 30 * S).liveness, Liveness::Down);
    }

    #[test]
    fn unchanged_heartbeat_does_not_refresh_liveness() {
        let t0 = Instant::now();
        let mut t = LivenessTracker::new(cfg(), t0);
        t.observe(&hb(1, 1, 1, 0, NodeRunState::Running), t0, TimestampMs(0));
        t.observe(
            &hb(1, 1, 2, 0, NodeRunState::Running),
            t0 + S,
            TimestampMs(0),
        );
        t.observe(
            &hb(1, 1, 2, 0, NodeRunState::Running),
            t0 + 20 * S,
            TimestampMs(0),
        );
        assert_eq!(t.status(node(1), t0 + 20 * S).liveness, Liveness::Suspect);
    }

    #[test]
    fn unknown_becomes_down_after_threshold_from_start() {
        let t0 = Instant::now();
        let mut t = LivenessTracker::new(cfg(), t0);
        assert_eq!(
            t.status(node(7), t0 + 29 * S).liveness,
            Liveness::Unknown,
            "never observed"
        );
        assert_eq!(t.status(node(7), t0 + 30 * S).liveness, Liveness::Down);
        t.observe(
            &hb(2, 1, 1, 0, NodeRunState::Running),
            t0 + 40 * S,
            TimestampMs(0),
        );
        assert_eq!(
            t.status(node(2), t0 + 69 * S).liveness,
            Liveness::Unknown,
            "seen but never changed"
        );
        assert_eq!(t.status(node(2), t0 + 70 * S).liveness, Liveness::Down);
    }

    #[test]
    fn stopping_heartbeat_means_left_and_restart_revives() {
        let t0 = Instant::now();
        let mut t = LivenessTracker::new(cfg(), t0);
        t.observe(&hb(1, 1, 1, 0, NodeRunState::Running), t0, TimestampMs(0));
        t.observe(
            &hb(1, 1, 2, 0, NodeRunState::Stopping),
            t0 + S,
            TimestampMs(0),
        );
        assert_eq!(t.status(node(1), t0 + 100 * S).liveness, Liveness::Left);
        t.observe(
            &hb(1, 2, 1, 0, NodeRunState::Running),
            t0 + 101 * S,
            TimestampMs(0),
        );
        assert_eq!(
            t.status(node(1), t0 + 101 * S).liveness,
            Liveness::Alive,
            "new boot is a change"
        );
    }

    #[test]
    fn aging_pauses_while_local_reads_fail() {
        let t0 = Instant::now();
        let mut t = LivenessTracker::new(cfg(), t0);
        t.observe(&hb(1, 1, 1, 0, NodeRunState::Running), t0, TimestampMs(0));
        t.observe(
            &hb(1, 1, 2, 0, NodeRunState::Running),
            t0 + S,
            TimestampMs(0),
        );
        t.set_local_reads_ok(false, t0 + 2 * S);
        assert!(t.local_isolated());
        assert_eq!(
            t.status(node(1), t0 + 60 * S).liveness,
            Liveness::Alive,
            "frozen at the failure instant"
        );
        t.set_local_reads_ok(true, t0 + 60 * S);
        assert!(!t.local_isolated());
        // Only 1s elapsed before the pause and 2s after it: still alive.
        assert_eq!(t.status(node(1), t0 + 62 * S).liveness, Liveness::Alive);
        assert_eq!(
            t.status(node(1), t0 + 60 * S + 16 * S).liveness,
            Liveness::Suspect
        );
    }

    #[test]
    fn skew_estimate_uses_minimum_observed_delta() {
        let t0 = Instant::now();
        let mut t = LivenessTracker::new(cfg(), t0);
        t.observe(
            &hb(1, 1, 1, 1_000, NodeRunState::Running),
            t0,
            TimestampMs(1_500),
        ); // 500
        t.observe(
            &hb(1, 1, 2, 2_000, NodeRunState::Running),
            t0 + S,
            TimestampMs(2_200),
        ); // 200
        t.observe(
            &hb(1, 1, 3, 3_000, NodeRunState::Running),
            t0 + 2 * S,
            TimestampMs(3_300),
        ); // 300
        assert_eq!(t.status(node(1), t0 + 2 * S).skew_estimate_ms, Some(200));
    }

    #[test]
    fn skew_steps_and_lost_beats_age_only_on_the_observers_monotonic_clock() {
        let start = Instant::now();
        let mut tracker = LivenessTracker::new(cfg(), start);
        let observe = |t: &mut LivenessTracker, elapsed, seq, remote, local| {
            t.observe(
                &hb(1, 1, seq, remote, NodeRunState::Running),
                start + elapsed * S,
                TimestampMs(local),
            );
        };
        // Both wall clocks step, in opposite directions; two beats never arrive.
        observe(&mut tracker, 0, 1, 1_000_000, 2_000_000);
        observe(&mut tracker, 14, 4, 4_600_000, 1_900_000);
        assert_eq!(
            tracker.status(node(1), start + 28 * S).liveness,
            Liveness::Alive
        );
        assert_eq!(
            tracker.status(node(1), start + 29 * S).liveness,
            Liveness::Suspect
        );
        assert_eq!(
            tracker.status(node(1), start + 44 * S).liveness,
            Liveness::Down
        );
        observe(&mut tracker, 45, 5, 900_000, 5_600_000);
        assert_eq!(
            tracker.status(node(1), start + 45 * S).liveness,
            Liveness::Alive
        );
    }
}
