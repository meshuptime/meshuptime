//! Checks and the target policy (spec §13, §22).
//!
//! A probe performs one check against one target under a deadline and reports a
//! [`ProbeOutcome`](meshuptime_domain::monitor::ProbeOutcome): up, down (the target's
//! fault) or a probe error (this node could not check). Probes never schedule, store or
//! retry; the engine does. Every connection goes through the [`TargetPolicy`]: by default
//! only globally routable addresses, so a monitor cannot be pointed at internal services.

pub mod dns;
pub mod http;
pub mod policy;
pub mod resolve;
pub mod tcp;
#[cfg(test)]
mod testutil;
pub mod tls;

pub use dns::{DnsProbe, HickoryLookup};
pub use http::{HttpProbe, literal_refusal};
pub use policy::TargetPolicy;
pub use resolve::{Failure, GuardedResolver, LookupError, NameLookup};
pub use tcp::TcpProbe;
pub use tls::TlsProbe;

use meshuptime_domain::monitor::ProbeOutcome;

/// What one check found: the outcome, how long the target took to answer, and a short
/// description of a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeReport {
    pub outcome: ProbeOutcome,
    /// Time to the target's answer (HTTP: response headers; TCP/TLS: handshake; DNS: answer).
    pub latency_ms: Option<u32>,
    /// HTTP status, when there was a response.
    pub status: Option<u16>,
    pub message: String,
}

impl ProbeReport {
    pub fn up(latency: std::time::Duration, status: Option<u16>) -> ProbeReport {
        ProbeReport {
            outcome: ProbeOutcome::Up,
            latency_ms: Some(millis(latency)),
            status,
            message: String::new(),
        }
    }

    pub fn failed(
        failure: Failure,
        latency: Option<std::time::Duration>,
        status: Option<u16>,
    ) -> ProbeReport {
        ProbeReport {
            outcome: failure.outcome,
            latency_ms: latency.map(millis),
            status,
            message: failure.message,
        }
    }
}

/// Cuts `s` to at most `max` characters (never inside a character).
pub fn truncate_chars(s: &mut String, max: usize) {
    if let Some((at, _)) = s.char_indices().nth(max) {
        s.truncate(at);
    }
}

pub(crate) fn millis(d: std::time::Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}
