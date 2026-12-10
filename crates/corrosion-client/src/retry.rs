//! Bounded exponential backoff with full jitter.

use rand::RngExt;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Attempts including the first one.
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(50),
            max_delay: Duration::from_secs(2),
        }
    }
}

impl RetryPolicy {
    /// Delay before retry number `retry` (0-based): uniform in `[0, min(max, base * 2^retry)]`.
    pub fn backoff(&self, retry: u32) -> Duration {
        let cap = self
            .base_delay
            .saturating_mul(2u32.saturating_pow(retry.min(31)))
            .min(self.max_delay);
        let nanos = u64::try_from(cap.as_nanos()).unwrap_or(u64::MAX);
        Duration::from_nanos(rand::rng().random_range(0..=nanos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn backoff_bounded_full_jitter() {
        let p = RetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(50),
            max_delay: Duration::from_secs(2),
        };
        for retry in 0..12u32 {
            let cap = Duration::from_millis(50)
                .saturating_mul(2u32.saturating_pow(retry))
                .min(Duration::from_secs(2));
            let samples: Vec<Duration> = (0..500).map(|_| p.backoff(retry)).collect();
            assert!(
                samples.iter().all(|d| *d <= cap),
                "retry {retry}: a delay exceeded {cap:?}"
            );
            assert!(
                samples.iter().any(|d| *d != samples[0]),
                "retry {retry}: delays must be jittered"
            );
        }
    }

    #[test]
    fn defaults_match_the_documented_policy() {
        let p = RetryPolicy::default();
        assert_eq!(
            (p.max_attempts, p.base_delay, p.max_delay),
            (4, Duration::from_millis(50), Duration::from_secs(2))
        );
    }
}
