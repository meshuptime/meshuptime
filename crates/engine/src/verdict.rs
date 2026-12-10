//! One node's verdict on one monitor, with hysteresis (spec §16).
//!
//! The target is called down after `fail_after` consecutive target failures and up again
//! after `recover_after` consecutive successes (a first success decides at once: there is
//! nothing to recover from). Probe errors say nothing about the target: they leave the
//! target streaks alone, and only when `fail_after` of them follow each other does the
//! published verdict become `probe_error`.
//!
//! For a one-runner monitor the streak travels with the published row: each run's owner
//! seeds its tracker from the newest row ([`Tracker::seeded`]), so "down after two failures"
//! can mean two failures seen by two different nodes.

use meshuptime_domain::monitor::{ProbeOutcome, ProbeState, ProbeVerdict};

/// Whether a row's streak columns are the ones its verdict was decided from, as in every row a
/// tracker publishes in full: the counter of the published verdict is `consecutive`, and an
/// up or down verdict is the target (a pending one has none).
fn carries_its_streak(r: &ProbeState) -> bool {
    let any = r.failures != 0 || r.successes != 0 || r.errors != 0;
    any && match r.verdict {
        ProbeVerdict::Up => r.target == Some(ProbeVerdict::Up) && r.successes == r.consecutive,
        ProbeVerdict::Down => r.target == Some(ProbeVerdict::Down) && r.failures == r.consecutive,
        ProbeVerdict::ProbeError => r.errors == r.consecutive,
        ProbeVerdict::Pending => r.target.is_none() && r.consecutive == 0,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracker {
    fail_after: u32,
    recover_after: u32,
    target: Option<ProbeVerdict>,
    successes: u32,
    failures: u32,
    errors: u32,
    published: Option<ProbeVerdict>,
}

impl Tracker {
    pub fn new(fail_after: u8, recover_after: u8) -> Tracker {
        Tracker {
            fail_after: u32::from(fail_after.max(1)),
            recover_after: u32::from(recover_after.max(1)),
            target: None,
            successes: 0,
            failures: 0,
            errors: 0,
            published: None,
        }
    }

    /// A tracker that continues the streak of `from`, a row another node (or this one)
    /// published: a one-runner monitor's owner seeds from the chain head before each run.
    /// Only one-runner runs write the streak columns. A multi-runner row has none (all zero,
    /// which no tracker that has observed anything publishes), or still has the ones an
    /// earlier one-runner run left, which then disagree with its newer verdict; either way its
    /// verdict and `consecutive` stand in for them. A `pending` row is a streak that has not
    /// decided yet: the tracker has no verdict either.
    pub fn seeded(fail_after: u8, recover_after: u8, from: &ProbeState) -> Tracker {
        let mut t = Tracker::new(fail_after, recover_after);
        if !carries_its_streak(from) {
            match from.verdict {
                ProbeVerdict::Up => {
                    t.target = Some(ProbeVerdict::Up);
                    t.successes = from.consecutive;
                }
                ProbeVerdict::Down => {
                    t.target = Some(ProbeVerdict::Down);
                    t.failures = from.consecutive;
                }
                // Probe errors say nothing about the target.
                ProbeVerdict::ProbeError => t.errors = from.consecutive,
                // A pending row always carries its streak, so it is never from before the chain.
                ProbeVerdict::Pending => {}
            }
        } else {
            t.target = from.target;
            t.failures = from.failures;
            t.successes = from.successes;
            t.errors = from.errors;
        }
        t.published = (from.verdict != ProbeVerdict::Pending).then_some(from.verdict);
        t
    }

    /// The streaks a published row carries: target, failures, successes and errors.
    pub fn streaks(&self) -> (Option<ProbeVerdict>, u32, u32, u32) {
        (self.target, self.failures, self.successes, self.errors)
    }

    /// Takes one observation; returns the new verdict when it changed.
    pub fn observe(&mut self, outcome: ProbeOutcome) -> Option<ProbeVerdict> {
        match outcome {
            ProbeOutcome::Up => {
                self.successes = self.successes.saturating_add(1);
                self.failures = 0;
                self.errors = 0;
                if self.target != Some(ProbeVerdict::Down) || self.successes >= self.recover_after {
                    self.target = Some(ProbeVerdict::Up);
                }
            }
            ProbeOutcome::Down(_) => {
                self.failures = self.failures.saturating_add(1);
                self.successes = 0;
                self.errors = 0;
                if self.failures >= self.fail_after {
                    self.target = Some(ProbeVerdict::Down);
                }
            }
            ProbeOutcome::ProbeError(_) => {
                self.errors = self.errors.saturating_add(1);
            }
        }
        let published = if self.errors >= self.fail_after {
            Some(ProbeVerdict::ProbeError)
        } else {
            self.target
        };
        let changed = published != self.published;
        self.published = published;
        changed.then_some(published).flatten()
    }

    pub fn verdict(&self) -> Option<ProbeVerdict> {
        self.published
    }

    /// Consecutive observations agreeing with the published verdict.
    pub fn consecutive(&self) -> u32 {
        match self.published {
            Some(ProbeVerdict::Up) => self.successes,
            Some(ProbeVerdict::Down) => self.failures,
            Some(ProbeVerdict::ProbeError) => self.errors,
            Some(ProbeVerdict::Pending) | None => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
    use meshuptime_domain::monitor::{
        ProbeFailure, ProbeOutcome, ProbeState, ProbeVerdict, TargetFailure,
    };
    use uuid::Uuid;

    const UP: ProbeOutcome = ProbeOutcome::Up;
    const DOWN: ProbeOutcome = ProbeOutcome::Down(TargetFailure::Timeout);
    const ERR: ProbeOutcome = ProbeOutcome::ProbeError(ProbeFailure::Capacity);

    fn run(t: &mut Tracker, outcomes: &[ProbeOutcome]) -> Vec<Option<ProbeVerdict>> {
        outcomes.iter().map(|o| t.observe(*o)).collect()
    }

    #[test]
    fn hysteresis_needs_consecutive_results() {
        let mut t = Tracker::new(2, 2);
        use ProbeVerdict::{Down, Up};
        assert_eq!(
            run(&mut t, &[UP, DOWN, DOWN, UP, DOWN, UP, UP]),
            vec![Some(Up), None, Some(Down), None, None, None, Some(Up)]
        );
        assert_eq!(t.verdict(), Some(Up));
        assert_eq!(t.consecutive(), 2);
        // A first failure alone decides nothing.
        let mut fresh = Tracker::new(2, 2);
        assert_eq!(run(&mut fresh, &[DOWN]), vec![None]);
        assert_eq!(fresh.verdict(), None);
    }

    #[test]
    fn probe_errors_never_flip_the_target_verdict_but_persistent_ones_are_reported() {
        use ProbeVerdict::{Down, ProbeError, Up};
        let mut t = Tracker::new(2, 2);
        assert_eq!(
            run(&mut t, &[UP, ERR, ERR, UP]),
            vec![Some(Up), None, Some(ProbeError), Some(Up)]
        );
        // A probe error between two failures does not break the failure streak.
        let mut t = Tracker::new(2, 2);
        assert_eq!(
            run(&mut t, &[UP, DOWN, ERR, DOWN]),
            vec![Some(Up), None, None, Some(Down)]
        );
    }

    fn row(verdict: ProbeVerdict, consecutive: u32) -> ProbeState {
        ProbeState {
            monitor_id: MonitorId::from_uuid(Uuid::from_u128(1)),
            node_id: NodeId::from_uuid(Uuid::from_u128(0xA)),
            region: "eu".into(),
            revision_id: RevisionId::from_uuid(Uuid::from_u128(2)),
            verdict,
            observed_at_ms: 1_800_000_040_100,
            consecutive,
            latency_ms: None,
            message: String::new(),
            fingerprint: "00".into(),
            window_start_ms: 0,
            failures: 0,
            successes: 0,
            errors: 0,
            target: None,
        }
    }

    /// The row a tracker's node would publish for a one-runner monitor (`pending` until the
    /// streak decides).
    fn published(t: &Tracker) -> ProbeState {
        let (target, failures, successes, errors) = t.streaks();
        ProbeState {
            target,
            failures,
            successes,
            errors,
            window_start_ms: 1_800_000_000_000,
            ..row(
                t.verdict().unwrap_or(ProbeVerdict::Pending),
                t.consecutive(),
            )
        }
    }

    #[test]
    fn seeded_tracker_continues_another_nodes_streak() {
        use ProbeVerdict::{Down, Up};
        // Node A saw the target fail once; it still calls it up (fail_after = 2).
        let from = ProbeState {
            window_start_ms: 1_800_000_040_000,
            target: Some(Up),
            failures: 1,
            ..row(Up, 0)
        };
        let mut t = Tracker::seeded(2, 2, &from);
        assert_eq!(t.verdict(), Some(Up));
        // This node's failure is the second in a row: down.
        assert_eq!(t.observe(DOWN), Some(Down));
        assert_eq!(t.streaks(), (Some(Down), 2, 0, 0));
        assert_eq!(t.consecutive(), 2);
    }

    #[test]
    fn seed_from_pre_chain_row() {
        use ProbeVerdict::{Down, ProbeError, Up};
        // Written before the chain (no streak columns): restored from verdict and consecutive.
        let mut t = Tracker::seeded(2, 2, &row(Down, 3));
        assert_eq!(t.streaks(), (Some(Down), 3, 0, 0));
        assert_eq!(t.observe(UP), None);
        assert_eq!(t.verdict(), Some(Down));
        assert_eq!(t.observe(UP), Some(Up));
        // A schema-6 placeholder row (a window, but zero streaks) is from before the chain too.
        let placeholder = ProbeState {
            window_start_ms: 1_800_000_000_000,
            ..row(Up, 4)
        };
        let t = Tracker::seeded(2, 2, &placeholder);
        assert_eq!((t.verdict(), t.streaks()), (Some(Up), (Some(Up), 0, 4, 0)));
        // Persistent probe errors say nothing about the target.
        let t = Tracker::seeded(2, 2, &row(ProbeError, 2));
        assert_eq!(
            (t.verdict(), t.streaks()),
            (Some(ProbeError), (None, 0, 0, 2))
        );
    }

    #[test]
    fn seed_ignores_a_streak_its_verdict_has_left_behind() {
        use ProbeVerdict::{Down, Up};
        // A one-runner run wrote the streak (up, five successes); the monitor then ran
        // multi-runner, whose verdict-only writes (schema 5-compatible) left those columns as
        // they were while the verdict went down. The verdict and `consecutive` are the truth.
        let stale = ProbeState {
            window_start_ms: 1_800_000_000_000,
            target: Some(Up),
            successes: 5,
            ..row(Down, 2)
        };
        let mut t = Tracker::seeded(2, 2, &stale);
        assert_eq!(
            (t.verdict(), t.streaks()),
            (Some(Down), (Some(Down), 2, 0, 0))
        );
        assert_eq!(
            t.observe(UP),
            None,
            "one success does not recover a down target"
        );
        // Up since, with three successes; the columns still hold one old failure.
        let stale = ProbeState {
            window_start_ms: 1_800_000_000_000,
            target: Some(Up),
            failures: 1,
            ..row(Up, 3)
        };
        let mut t = Tracker::seeded(2, 2, &stale);
        assert_eq!(t.streaks(), (Some(Up), 0, 3, 0));
        assert_eq!(t.observe(DOWN), None, "one failure is not two");
    }

    #[test]
    fn seed_from_pending_row() {
        use ProbeVerdict::{Down, Pending};
        // Node A saw the first failure of a target nobody has decided on: a pending row.
        let from = ProbeState {
            window_start_ms: 1_800_000_000_000,
            failures: 1,
            ..row(Pending, 0)
        };
        let mut t = Tracker::seeded(2, 2, &from);
        assert_eq!((t.verdict(), t.streaks()), (None, (None, 1, 0, 0)));
        // The second failure in a row, on another node: down.
        assert_eq!(t.observe(DOWN), Some(Down));
        assert_eq!(t.streaks(), (Some(Down), 2, 0, 0));
    }

    #[test]
    fn a_tracker_seeded_from_its_own_row_is_the_same_tracker() {
        // Handing the streak from node to node through rows behaves like one node checking
        // every window: every sequence of up to six outcomes, for a few thresholds.
        let outcomes = [UP, DOWN, ERR];
        for (fail_after, recover_after) in [(1, 1), (2, 2), (3, 1), (1, 3)] {
            for len in 1..=6u32 {
                for code in 0..3usize.pow(len) {
                    let mut alone = Tracker::new(fail_after, recover_after);
                    let mut chained = Tracker::new(fail_after, recover_after);
                    let mut c = code;
                    for _ in 0..len {
                        let o = outcomes[c % 3];
                        c /= 3;
                        let a = alone.observe(o);
                        let b = chained.observe(o);
                        assert_eq!(a, b);
                        // Every run publishes, decided or pending; the next run seeds from it.
                        chained = Tracker::seeded(fail_after, recover_after, &published(&chained));
                        assert_eq!(chained, alone, "code {code} len {len}");
                    }
                }
            }
        }
    }
}
