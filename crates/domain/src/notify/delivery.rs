//! Delivery attempts and the state they fold to (design Part A §A5). Attempts are
//! append-only rows; every node derives the same state, including the next due time.

use crate::ids::{AttemptId, NodeId, NotificationId};
use crate::time::TimestampMs;

pub const MAX_DETAIL_CHARS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Delivered,
    /// A transient failure; try again later.
    Retry,
    /// A permanent failure (the receiver rejected it).
    Failed,
    /// Gave up: retries exhausted.
    Dead,
    /// Not sent on purpose (channel disabled, gone or unconfigured).
    Suppressed,
    /// A person asked for another go: attempts before it no longer count.
    Requeued,
}

impl Outcome {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Outcome::Delivered => "delivered",
            Outcome::Retry => "retry",
            Outcome::Failed => "failed",
            Outcome::Dead => "dead",
            Outcome::Suppressed => "suppressed",
            Outcome::Requeued => "requeued",
        }
    }

    pub fn parse(s: &str) -> Option<Outcome> {
        [
            Outcome::Delivered,
            Outcome::Retry,
            Outcome::Failed,
            Outcome::Dead,
            Outcome::Suppressed,
            Outcome::Requeued,
        ]
        .into_iter()
        .find(|o| o.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AttemptError {
    #[error("attempt detail must be at most {MAX_DETAIL_CHARS} characters")]
    DetailTooLong,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub attempt_id: AttemptId,
    pub notification_id: NotificationId,
    pub node_id: NodeId,
    pub at: TimestampMs,
    pub outcome: Outcome,
    /// A short note (status code, error class); never a URL or a response body.
    pub detail: String,
    /// The receiver's `Retry-After`, in milliseconds.
    pub retry_after_ms: Option<i64>,
}

impl Attempt {
    pub fn validate(&self) -> Result<(), AttemptError> {
        if self.detail.chars().count() > MAX_DETAIL_CHARS {
            return Err(AttemptError::DetailTooLong);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveryPolicy {
    /// Retries after which a notification is dead.
    pub max_attempts: u32,
    pub base_ms: i64,
    pub cap_ms: i64,
}

impl Default for DeliveryPolicy {
    fn default() -> Self {
        DeliveryPolicy {
            max_attempts: 8,
            base_ms: 30_000,
            cap_ms: 3_600_000,
        }
    }
}

impl DeliveryPolicy {
    /// Wait before retry `n` (1-based): `d = min(base * 2^(n-1), cap)`, then equal jitter
    /// `d/2 + (jitter mod (d/2 + 1))`. Pure, so every node computes the same due time.
    pub fn backoff_ms(&self, n: u32, jitter: u64) -> i64 {
        let shift = n.saturating_sub(1).min(32);
        let d = self
            .base_ms
            .saturating_mul(1i64 << shift)
            .min(self.cap_ms)
            .max(0);
        let half = d / 2;
        half + (jitter % (half as u64 + 1)) as i64
    }
}

/// [`DeliveryPolicy::backoff_ms`] with the default policy.
pub fn backoff_ms(n: u32, jitter: u64) -> i64 {
    DeliveryPolicy::default().backoff_ms(n, jitter)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    Delivered,
    Failed,
    Dead,
    Suppressed,
    Pending { due_at_ms: i64, attempts: u32 },
}

impl DeliveryState {
    /// Whether a notification may be sent at `now`. A pending one with no retry since it was
    /// created (or requeued) is due at once: its due time is then only a writer's clock (the
    /// row's `created_at`, the requeue's `at`), and a writer whose clock runs ahead must not
    /// hold delivery back on a node whose clock is right. A retry waits for its backoff.
    pub fn is_due(&self, now: i64) -> bool {
        match *self {
            DeliveryState::Pending { attempts: 0, .. } => true,
            DeliveryState::Pending { due_at_ms, .. } => due_at_ms <= now,
            _ => false,
        }
    }
}

/// Folds a notification's attempts. They apply in `(at, attempt_id)` order. A delivery
/// anywhere wins; otherwise only attempts after the last `Requeued` count.
pub fn delivery_state(
    created_at: TimestampMs,
    attempts: &[Attempt],
    policy: &DeliveryPolicy,
) -> DeliveryState {
    if attempts.iter().any(|a| a.outcome == Outcome::Delivered) {
        return DeliveryState::Delivered;
    }
    let mut sorted: Vec<&Attempt> = attempts.iter().collect();
    sorted.sort_by_key(|a| (a.at, a.attempt_id));
    let epoch_start = sorted
        .iter()
        .rposition(|a| a.outcome == Outcome::Requeued)
        .map_or(0, |i| i + 1);
    let epoch = &sorted[epoch_start..];
    let has = |o: Outcome| epoch.iter().any(|a| a.outcome == o);
    if has(Outcome::Failed) {
        return DeliveryState::Failed;
    }
    if has(Outcome::Dead) {
        return DeliveryState::Dead;
    }
    if has(Outcome::Suppressed) {
        return DeliveryState::Suppressed;
    }
    let retries: Vec<&&Attempt> = epoch
        .iter()
        .filter(|a| a.outcome == Outcome::Retry)
        .collect();
    let n = u32::try_from(retries.len()).unwrap_or(u32::MAX);
    if n >= policy.max_attempts {
        return DeliveryState::Dead;
    }
    let due_at_ms = match retries.last() {
        None => match epoch_start.checked_sub(1) {
            Some(i) => sorted[i].at.0,
            None => created_at.0,
        },
        Some(last) => {
            // The random half of the id: its first 8 bytes are a UUIDv7's timestamp, the same
            // for every attempt written in one millisecond.
            let id = last.attempt_id.as_uuid();
            let mut seed = [0u8; 8];
            seed.copy_from_slice(&id.as_bytes()[8..16]);
            let wait = policy.backoff_ms(n, u64::from_be_bytes(seed)).max(
                last.retry_after_ms
                    .map_or(0, |ms| ms.min(policy.cap_ms))
                    .max(0),
            );
            last.at.0.saturating_add(wait)
        }
    };
    DeliveryState::Pending {
        due_at_ms,
        attempts: n,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn nid() -> NotificationId {
        NotificationId::parse(&"ab".repeat(16)).unwrap()
    }

    fn at(n: u128, at: i64, outcome: Outcome, retry_after_ms: Option<i64>) -> Attempt {
        Attempt {
            attempt_id: AttemptId::from_uuid(Uuid::from_u128(n)),
            notification_id: nid(),
            node_id: NodeId::from_uuid(Uuid::from_u128(1)),
            at: TimestampMs(at),
            outcome,
            detail: String::new(),
            retry_after_ms,
        }
    }

    const CREATED: TimestampMs = TimestampMs(1_000);

    fn state(attempts: &[Attempt]) -> DeliveryState {
        delivery_state(CREATED, attempts, &DeliveryPolicy::default())
    }

    #[test]
    fn backoff_is_exponential_capped_and_deterministic() {
        // Equal jitter: d/2 + (seed mod (d/2 + 1)).
        assert_eq!(backoff_ms(1, 0), 15_000);
        assert_eq!(backoff_ms(1, u64::MAX), 15_000 + (u64::MAX % 15_001) as i64);
        for n in 1..=12 {
            let d = (30_000i64 << (n - 1).min(20)).min(3_600_000);
            for seed in [0, 1, 12345, u64::MAX] {
                let b = backoff_ms(n, seed);
                assert!((d / 2..=d).contains(&b), "n={n} seed={seed} b={b}");
                assert_eq!(b, backoff_ms(n, seed));
            }
        }
        assert_eq!(backoff_ms(100, 0), 1_800_000);
        assert_eq!(backoff_ms(u32::MAX, 0), 1_800_000);
    }

    #[test]
    fn delivery_state_table() {
        // Nothing yet: due at creation.
        assert_eq!(
            state(&[]),
            DeliveryState::Pending {
                due_at_ms: 1_000,
                attempts: 0
            }
        );
        // One retry: due at the attempt plus the seeded backoff.
        let r1 = at(5, 2_000, Outcome::Retry, None);
        let seed = 5u64; // the last 8 bytes of Uuid::from_u128(5)
        assert_eq!(
            state(std::slice::from_ref(&r1)),
            DeliveryState::Pending {
                due_at_ms: 2_000 + backoff_ms(1, seed),
                attempts: 1
            }
        );
        // Retry-After raises the wait but is capped at one hour.
        let ra = at(5, 2_000, Outcome::Retry, Some(120_000));
        assert_eq!(
            state(&[ra]),
            DeliveryState::Pending {
                due_at_ms: 2_000 + 120_000,
                attempts: 1
            }
        );
        let huge = at(5, 2_000, Outcome::Retry, Some(86_400_000));
        assert_eq!(
            state(&[huge]),
            DeliveryState::Pending {
                due_at_ms: 2_000 + 3_600_000,
                attempts: 1
            }
        );
        let small = at(5, 2_000, Outcome::Retry, Some(1));
        assert_eq!(
            state(&[small]),
            DeliveryState::Pending {
                due_at_ms: 2_000 + backoff_ms(1, seed),
                attempts: 1
            }
        );
        let negative = at(5, 2_000, Outcome::Retry, Some(-5));
        assert_eq!(
            state(&[negative]),
            DeliveryState::Pending {
                due_at_ms: 2_000 + backoff_ms(1, seed),
                attempts: 1
            }
        );
        // Input order does not matter; (at, attempt_id) decides.
        let r2 = at(6, 50_000, Outcome::Retry, None);
        assert_eq!(
            state(&[r2.clone(), r1.clone()]),
            state(&[r1.clone(), r2.clone()])
        );
        assert_eq!(
            state(&[r2, r1.clone()]),
            DeliveryState::Pending {
                due_at_ms: 50_000 + backoff_ms(2, 6),
                attempts: 2
            }
        );

        // Eight retries are dead; seven are not.
        let retries = |n: u128| -> Vec<Attempt> {
            (0..n)
                .map(|i| at(10 + i, 2_000 + i as i64, Outcome::Retry, None))
                .collect()
        };
        assert!(matches!(
            state(&retries(7)),
            DeliveryState::Pending { attempts: 7, .. }
        ));
        assert_eq!(state(&retries(8)), DeliveryState::Dead);

        // Terminal outcomes.
        assert_eq!(
            state(&[r1.clone(), at(7, 3_000, Outcome::Failed, None)]),
            DeliveryState::Failed
        );
        assert_eq!(
            state(&[r1.clone(), at(7, 3_000, Outcome::Dead, None)]),
            DeliveryState::Dead
        );
        assert_eq!(
            state(&[at(7, 3_000, Outcome::Suppressed, None)]),
            DeliveryState::Suppressed
        );
        assert_eq!(
            state(&[r1.clone(), at(7, 3_000, Outcome::Delivered, None)]),
            DeliveryState::Delivered
        );
        // Delivered beats everything, even a later failure from a racing node.
        assert_eq!(
            state(&[
                at(7, 3_000, Outcome::Delivered, None),
                at(8, 4_000, Outcome::Failed, None)
            ]),
            DeliveryState::Delivered
        );
    }

    #[test]
    fn nothing_but_a_retry_waits() {
        let fresh = DeliveryState::Pending {
            due_at_ms: 9_000,
            attempts: 0,
        };
        assert!(
            fresh.is_due(1_000),
            "a writer's clock ahead does not delay it"
        );
        let retry = DeliveryState::Pending {
            due_at_ms: 9_000,
            attempts: 1,
        };
        assert!(!retry.is_due(8_999));
        assert!(retry.is_due(9_000));
        for settled in [
            DeliveryState::Delivered,
            DeliveryState::Failed,
            DeliveryState::Dead,
            DeliveryState::Suppressed,
        ] {
            assert!(!settled.is_due(i64::MAX));
        }
    }

    #[test]
    fn requeued_resets_the_attempt_epoch() {
        let failed = at(1, 2_000, Outcome::Failed, None);
        let dead_by_retries: Vec<Attempt> = (0..8)
            .map(|i| at(10 + i, 2_000 + i as i64, Outcome::Retry, None))
            .collect();
        let requeued = at(30, 9_000, Outcome::Requeued, None);
        // After a requeue the notification is pending again, due at the requeue.
        assert_eq!(
            state(&[failed.clone(), requeued.clone()]),
            DeliveryState::Pending {
                due_at_ms: 9_000,
                attempts: 0
            }
        );
        let mut dead = dead_by_retries.clone();
        dead.push(requeued.clone());
        assert_eq!(
            state(&dead),
            DeliveryState::Pending {
                due_at_ms: 9_000,
                attempts: 0
            }
        );
        // Attempts after the requeue count afresh.
        let after = at(31, 10_000, Outcome::Retry, None);
        dead.push(after);
        assert_eq!(
            state(&dead),
            DeliveryState::Pending {
                due_at_ms: 10_000 + backoff_ms(1, 31),
                attempts: 1
            }
        );
        // A failure after the requeue is terminal again; a second requeue resets again.
        let failed2 = at(32, 11_000, Outcome::Failed, None);
        let mut v = vec![failed, requeued.clone(), failed2.clone()];
        assert_eq!(state(&v), DeliveryState::Failed);
        v.push(at(33, 12_000, Outcome::Requeued, None));
        assert_eq!(
            state(&v),
            DeliveryState::Pending {
                due_at_ms: 12_000,
                attempts: 0
            }
        );
        // A delivery before the requeue still counts.
        assert_eq!(
            state(&[at(1, 2_000, Outcome::Delivered, None), requeued]),
            DeliveryState::Delivered
        );
    }

    #[test]
    fn jitter_seed_is_the_last_retrys_attempt_id() {
        // The random half of the id (bytes 8..16), not the UUIDv7 timestamp.
        let id = (0xffff_u128 << 112) | 0x0102_0304_0506_0708_u128;
        let a = at(id, 2_000, Outcome::Retry, None);
        let seed = u64::from_be_bytes([1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            state(&[a]),
            DeliveryState::Pending {
                due_at_ms: 2_000 + backoff_ms(1, seed),
                attempts: 1
            }
        );
    }

    #[test]
    fn attempts_in_the_same_millisecond_get_different_due_times() {
        // Two UUIDv7 attempt ids from one millisecond share their first 8 bytes (the
        // timestamp, the version and a counter); only the rest is random.
        let ms = 0x0190_0000_0001_u128;
        let v7 = |random: u128| (ms << 80) | (0x7000_u128 << 64) | random;
        let a = at(v7(0x8000_0000_0000_1234), 2_000, Outcome::Retry, None);
        let b = at(v7(0x8000_0000_0000_9876), 2_000, Outcome::Retry, None);
        assert_eq!(
            a.attempt_id.as_uuid().as_bytes()[..8],
            b.attempt_id.as_uuid().as_bytes()[..8]
        );
        assert_ne!(state(&[a]), state(&[b]));
    }

    #[test]
    fn attempts_are_validated() {
        let mut a = at(1, 1, Outcome::Retry, None);
        assert!(a.validate().is_ok());
        a.detail = "x".repeat(MAX_DETAIL_CHARS);
        assert!(a.validate().is_ok());
        a.detail.push('x');
        assert!(a.validate().is_err());
        for o in [
            Outcome::Delivered,
            Outcome::Retry,
            Outcome::Failed,
            Outcome::Dead,
            Outcome::Suppressed,
            Outcome::Requeued,
        ] {
            assert_eq!(Outcome::parse(o.as_str()), Some(o));
        }
        assert_eq!(Outcome::parse("lost"), None);
    }
}
