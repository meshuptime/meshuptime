//! The node's event streams (`GET /api/v1/events`): their limits and timings (config
//! `[streams]`), the slots open streams hold, and the signal that ends them all at shutdown.

use crate::ApiError;
use meshuptime_domain::ids::PrincipalId;
use meshuptime_observability::names::EVENT_STREAMS_REFUSED_TOTAL;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Limits and timings of event streams (config `[streams]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamSettings {
    /// Streams the node serves at once; one more is refused with 429 `too-many-streams` (not
    /// 503: proxies bench a node after a few 503s, for all its traffic).
    pub max_streams: usize,
    /// Streams one principal holds at once on the node, so that one caller cannot take every
    /// slot; one more is refused the same way.
    pub per_principal: usize,
    /// A stream ends after this long; the client reconnects with the last id it received.
    pub lifetime: Duration,
    /// A comment this often keeps proxies from closing a quiet stream and shows clients it
    /// lives.
    pub keepalive: Duration,
    /// How often a stream authenticates its credential again.
    pub recheck: Duration,
}

impl Default for StreamSettings {
    fn default() -> Self {
        StreamSettings {
            max_streams: 1000,
            per_principal: 100,
            lifetime: Duration::from_secs(3600),
            keepalive: Duration::from_secs(15),
            recheck: Duration::from_secs(60),
        }
    }
}

#[derive(Default)]
struct Held {
    total: usize,
    by_principal: HashMap<PrincipalId, usize>,
}

/// The event streams of a node.
pub struct EventStreams {
    settings: StreamSettings,
    held: Mutex<Held>,
    closing: CancellationToken,
}

impl EventStreams {
    pub fn new(settings: StreamSettings) -> EventStreams {
        EventStreams {
            settings,
            held: Mutex::default(),
            closing: CancellationToken::new(),
        }
    }

    pub fn settings(&self) -> &StreamSettings {
        &self.settings
    }

    /// Ends every open stream at once with `event: end`, and every stream opened from now on
    /// right after it starts: called at shutdown, before HTTP drains, so streams do not hold
    /// the drain for its whole grace period.
    pub fn close(&self) {
        self.closing.cancel();
    }

    /// Fires when [`close`](Self::close) is called.
    pub(crate) fn closing(&self) -> CancellationToken {
        self.closing.clone()
    }

    /// Streams open now.
    pub fn open(&self) -> usize {
        self.held().total
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        // Every change is one step: a poisoned lock still holds consistent counts.
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A slot for one more stream of `who`, or 429 when the node or the caller holds as many
    /// streams as it may.
    pub(crate) fn acquire(self: &Arc<Self>, who: PrincipalId) -> Result<Slot, ApiError> {
        let mut held = self.held();
        if held.total >= self.settings.max_streams {
            metrics::counter!(EVENT_STREAMS_REFUSED_TOTAL, "limit" => "node").increment(1);
            return Err(ApiError::TooManyStreams);
        }
        let mine = held.by_principal.entry(who.clone()).or_default();
        if *mine >= self.settings.per_principal {
            metrics::counter!(EVENT_STREAMS_REFUSED_TOTAL, "limit" => "principal").increment(1);
            return Err(ApiError::TooManyCallerStreams);
        }
        *mine += 1;
        held.total += 1;
        Ok(Slot {
            streams: self.clone(),
            who,
        })
    }
}

/// One open stream's place in the node's and its caller's limits, given back when dropped.
pub(crate) struct Slot {
    streams: Arc<EventStreams>,
    who: PrincipalId,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut held = self.streams.held();
        held.total = held.total.saturating_sub(1);
        if let Some(mine) = held.by_principal.get_mut(&self.who) {
            *mine = mine.saturating_sub(1);
            if *mine == 0 {
                held.by_principal.remove(&self.who);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn principal(n: u8) -> PrincipalId {
        match n {
            0 => PrincipalId::bootstrap(),
            _ => PrincipalId::cli(),
        }
    }

    #[test]
    fn slots_count_per_node_and_per_principal_and_come_back() {
        let streams = Arc::new(EventStreams::new(StreamSettings {
            max_streams: 3,
            per_principal: 2,
            ..StreamSettings::default()
        }));
        let a1 = streams.acquire(principal(0)).ok();
        let a2 = streams.acquire(principal(0)).ok();
        assert!(a1.is_some() && a2.is_some());
        assert!(matches!(
            streams.acquire(principal(0)),
            Err(ApiError::TooManyCallerStreams)
        ));
        let b1 = streams.acquire(principal(1)).ok();
        assert!(b1.is_some());
        assert_eq!(streams.open(), 3);
        assert!(matches!(
            streams.acquire(principal(1)),
            Err(ApiError::TooManyStreams)
        ));
        drop(a1);
        assert_eq!(streams.open(), 2);
        assert!(streams.acquire(principal(0)).is_ok());
        drop((a2, b1));
        assert_eq!(streams.open(), 0);
        assert!(streams.held().by_principal.is_empty(), "nothing left over");
    }
}
