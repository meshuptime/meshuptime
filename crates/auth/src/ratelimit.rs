//! A keyed token-bucket rate limiter with bounded memory (per node; there is no mesh-wide
//! counter). Time is passed in, so tests drive it deterministically.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimit {
    pub per_minute: u32,
    pub burst: u32,
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f64,
    last: Instant,
    full_at: Instant,
}

#[derive(Debug, Default)]
struct Buckets {
    map: HashMap<String, Bucket>,
    full: BTreeSet<(Instant, String)>,
    used: BTreeSet<(Instant, String)>,
}

impl Buckets {
    fn take(&mut self, key: &str) -> Option<Bucket> {
        let b = self.map.remove(key)?;
        self.full.remove(&(b.full_at, key.to_owned()));
        self.used.remove(&(b.last, key.to_owned()));
        Some(b)
    }
    fn put(&mut self, key: &str, bucket: Bucket) {
        self.full.insert((bucket.full_at, key.to_owned()));
        self.used.insert((bucket.last, key.to_owned()));
        self.map.insert(key.to_owned(), bucket);
    }
}

#[derive(Debug)]
pub struct RateLimiter {
    limit: RateLimit,
    max_keys: usize,
    buckets: Mutex<Buckets>,
}

impl RateLimiter {
    pub fn new(limit: RateLimit, max_keys: usize) -> RateLimiter {
        RateLimiter {
            limit,
            max_keys: max_keys.max(1),
            buckets: Mutex::default(),
        }
    }

    fn rate_per_sec(&self) -> f64 {
        f64::from(self.limit.per_minute.max(1)) / 60.0
    }

    fn capacity(&self) -> f64 {
        f64::from(self.limit.burst.max(1))
    }

    fn refilled(&self, b: Bucket, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(b.last).as_secs_f64();
        (b.tokens + elapsed * self.rate_per_sec()).min(self.capacity())
    }

    /// Takes one token for `key`; `Err(wait)` says how long until one is available.
    pub fn check(&self, key: &str, now: Instant) -> Result<(), Duration> {
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = buckets.take(key);
        if previous.is_none() && buckets.map.len() >= self.max_keys {
            // Free just the one slot we need. Both choices are indexed: address churn
            // costs O(log n) instead of scanning every bucket on a cache miss.
            if let Some((_, victim)) = buckets
                .full
                .first()
                .filter(|(at, _)| *at <= now)
                .or_else(|| buckets.used.first())
                .cloned()
            {
                buckets.take(&victim);
            }
        }
        let available = previous.map_or_else(|| self.capacity(), |b| self.refilled(b, now));
        let (tokens, result) = if available >= 1.0 {
            (available - 1.0, Ok(()))
        } else {
            (
                available,
                Err(Duration::from_secs_f64(
                    (1.0 - available) / self.rate_per_sec(),
                )),
            )
        };
        let full_at =
            now + Duration::from_secs_f64((self.capacity() - tokens) / self.rate_per_sec());
        buckets.put(
            key,
            Bucket {
                tokens,
                last: now,
                full_at,
            },
        );
        result
    }

    /// Number of tracked keys.
    pub fn len(&self) -> usize {
        self.buckets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn rate_limiter_allows_burst_then_refills() {
        let l = RateLimiter::new(
            RateLimit {
                per_minute: 60,
                burst: 3,
            },
            100,
        );
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(l.check("1.2.3.4", t0).is_ok());
        }
        let wait = l.check("1.2.3.4", t0).unwrap_err();
        assert!(
            wait >= Duration::from_millis(900) && wait <= Duration::from_millis(1000),
            "{wait:?}"
        );
        assert!(l.check("5.6.7.8", t0).is_ok(), "keys are independent");
        assert!(l.check("1.2.3.4", t0 + Duration::from_secs(1)).is_ok());
        assert!(l.check("1.2.3.4", t0 + Duration::from_secs(1)).is_err());
    }

    #[test]
    fn rate_limiter_memory_is_bounded() {
        let l = RateLimiter::new(
            RateLimit {
                per_minute: 10,
                burst: 2,
            },
            100,
        );
        let t0 = Instant::now();
        for i in 0..1000 {
            let _ = l.check(&format!("k{i}"), t0 + Duration::from_millis(i));
        }
        assert!(l.len() <= 100, "{}", l.len());
    }
}
