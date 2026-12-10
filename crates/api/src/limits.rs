//! Per-node rate limits for sign-in, enrollment, first-run setup and passkey registration
//! (design § Rate limits). There is no mesh-wide counter.

use crate::problem::ApiError;
use meshuptime_application::Principal;
pub use meshuptime_auth::client::rate_key;
use meshuptime_auth::ratelimit::{RateLimit, RateLimiter};
use meshuptime_observability::names::AUTH_RATE_LIMITED_TOTAL;
use std::time::Instant;

/// Keys tracked per limiter at most (memory stays bounded under address floods).
const MAX_KEYS: usize = 10_000;

/// Per-client buckets (client = [`rate_key`]). Start and finish count separately: passkey
/// autofill starts a sign-in on every page load.
#[derive(Debug)]
pub struct AuthLimiters {
    principal: Option<RateLimiter>,
    pub login_start: RateLimiter,
    pub login_finish: RateLimiter,
    pub enrollment_start: RateLimiter,
    pub enrollment_finish: RateLimiter,
    /// First-run setup (`POST /api/v1/setup`), checked before the bootstrap token: the
    /// enrollment ceremonies' budget.
    pub setup: RateLimiter,
    /// Per user: adding a passkey to an account.
    pub register: RateLimiter,
    /// Per address: heartbeat pings (public; the token is the credential).
    pub ping: RateLimiter,
}

impl Default for AuthLimiters {
    fn default() -> Self {
        let login = || {
            RateLimiter::new(
                RateLimit {
                    per_minute: 20,
                    burst: 10,
                },
                MAX_KEYS,
            )
        };
        let enrollment = || {
            RateLimiter::new(
                RateLimit {
                    per_minute: 10,
                    burst: 5,
                },
                MAX_KEYS,
            )
        };
        AuthLimiters {
            principal: None,
            login_start: login(),
            login_finish: login(),
            enrollment_start: enrollment(),
            enrollment_finish: enrollment(),
            setup: enrollment(),
            register: RateLimiter::new(
                RateLimit {
                    per_minute: 10,
                    burst: 5,
                },
                MAX_KEYS,
            ),
            // A host running many jobs pings many monitors; a flood is still bounded.
            ping: RateLimiter::new(
                RateLimit {
                    per_minute: 120,
                    burst: 60,
                },
                MAX_KEYS,
            ),
        }
    }
}

impl AuthLimiters {
    pub fn with_principal_limit(mut self, limit: Option<RateLimit>) -> Self {
        self.principal = limit.map(|rate| RateLimiter::new(rate, MAX_KEYS));
        self
    }

    pub(crate) fn check_principal(&self, principal: &Principal) -> Result<(), ApiError> {
        if let Some(limiter) = &self.principal
            && let Some(id) = principal.principal_id()
        {
            check(limiter, id.as_str(), "principal")?;
        }
        Ok(())
    }
}

/// 429 with `Retry-After` when `key` is over its limit.
pub(crate) fn check(limiter: &RateLimiter, key: &str, route: &'static str) -> Result<(), ApiError> {
    limiter.check(key, Instant::now()).map_err(|wait| {
        metrics::counter!(AUTH_RATE_LIMITED_TOTAL, "route" => route).increment(1);
        ApiError::RateLimited {
            retry_after_secs: (wait.as_secs() + u64::from(wait.subsec_nanos() != 0)).max(1),
        }
    })
}
