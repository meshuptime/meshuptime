//! The dispatcher's rate limit: one token bucket per channel on this node (design Part A §A5).

use meshuptime_domain::ids::ConfigDocId;
use std::collections::BTreeMap;

/// Tokens a channel's bucket holds at most: a burst of this many sends.
pub const BURST: u32 = 5;
/// Tokens added a minute.
pub const PER_MINUTE: u32 = 20;

/// Milliseconds of refill one token costs.
const TOKEN_MS: u64 = 60_000 / PER_MINUTE as u64;

#[derive(Clone, Copy, Debug)]
struct Bucket {
    /// Credit held, in milliseconds of refill: a token is [`TOKEN_MS`] of it.
    credit_ms: u64,
    at_ms: i64,
}

/// A token bucket per channel. A bucket starts full, refills at [`PER_MINUTE`] and holds at
/// most [`BURST`].
#[derive(Debug, Default)]
pub struct RateLimits {
    buckets: BTreeMap<ConfigDocId, Bucket>,
}

impl RateLimits {
    /// Takes a token from the channel's bucket at `now_ms`; false when it is empty.
    pub fn try_take(&mut self, channel: ConfigDocId, now_ms: i64) -> bool {
        let full = u64::from(BURST) * TOKEN_MS;
        let bucket = self.buckets.entry(channel).or_insert(Bucket {
            credit_ms: full,
            at_ms: now_ms,
        });
        // Time only moves forward here: a clock that steps back refills nothing.
        let elapsed = u64::try_from(now_ms.saturating_sub(bucket.at_ms)).unwrap_or(0);
        bucket.at_ms = bucket.at_ms.max(now_ms);
        bucket.credit_ms = bucket.credit_ms.saturating_add(elapsed).min(full);
        if bucket.credit_ms >= TOKEN_MS {
            bucket.credit_ms -= TOKEN_MS;
            true
        } else {
            false
        }
    }

    /// Forgets the buckets of channels that are gone.
    pub fn retain(&mut self, live: impl Fn(&ConfigDocId) -> bool) {
        self.buckets.retain(|id, _| live(id));
    }

    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn channel(n: u128) -> ConfigDocId {
        ConfigDocId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn a_burst_of_five_then_one_every_three_seconds_per_channel() {
        let mut limits = RateLimits::default();
        let a = channel(1);
        for _ in 0..5 {
            assert!(limits.try_take(a, 0));
        }
        assert!(!limits.try_take(a, 0));
        assert!(!limits.try_take(a, 2_999));
        assert!(limits.try_take(a, 3_000));
        assert!(!limits.try_take(a, 3_000));
        // Another channel has a bucket of its own.
        assert!(limits.try_take(channel(2), 0));
        // An hour idle refills only to the burst.
        for _ in 0..5 {
            assert!(limits.try_take(a, 3_600_000));
        }
        assert!(!limits.try_take(a, 3_600_000));
        // A clock stepping back neither refills nor panics.
        assert!(!limits.try_take(a, 0));
        limits.retain(|id| *id == a);
        assert_eq!(limits.len(), 1);
    }
}
