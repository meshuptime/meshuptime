//! Observation identity and probe outcomes (spec §15).
//!
//! An observation's logical identity is (monitor, revision, probe node, scheduled window).
//! Every (monitor, node) pair has a stable phase inside the interval, which spreads checks
//! over time (jitter) and survives restarts, so a restarted node lands on the same windows.

use crate::ids::{MonitorId, NodeId, RevisionId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;
use std::str::FromStr;

/// The logical identity of one observation: 16 bytes, shown as 32 hex characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObservationId(pub [u8; 16]);

impl fmt::Display for ObservationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("an observation id is 32 hex characters")]
pub struct InvalidObservationId;

impl FromStr for ObservationId {
    type Err = InvalidObservationId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = hex::decode(s).map_err(|_| InvalidObservationId)?;
        Ok(ObservationId(
            bytes.try_into().map_err(|_| InvalidObservationId)?,
        ))
    }
}

impl Serialize for ObservationId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ObservationId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The identity of the observation `node` makes of `monitor` at `revision` in the window
/// starting at `window_start_ms`.
pub fn logical_id(
    monitor: MonitorId,
    revision: RevisionId,
    node: NodeId,
    window_start_ms: i64,
) -> ObservationId {
    let mut hash = Sha256::new();
    hash.update(b"meshuptime/observation/v1\0");
    hash.update(monitor.as_uuid().as_bytes());
    hash.update(revision.as_uuid().as_bytes());
    hash.update(node.as_uuid().as_bytes());
    hash.update(window_start_ms.to_be_bytes());
    let digest = hash.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    ObservationId(id)
}

/// Where in each interval `node` checks `monitor`: stable, and spread across nodes.
pub fn phase_ms(monitor: MonitorId, node: NodeId, interval_ms: i64) -> i64 {
    if interval_ms <= 0 {
        return 0;
    }
    let mut hash = Sha256::new();
    hash.update(b"meshuptime/phase/v1\0");
    hash.update(monitor.as_uuid().as_bytes());
    hash.update(node.as_uuid().as_bytes());
    let digest = hash.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    let spread = u64::from_be_bytes(first) % interval_ms.unsigned_abs();
    i64::try_from(spread).unwrap_or(0)
}

/// Where in each interval a one-runner `monitor` checks: the same for every node, so the
/// windows are shared and exactly one node owns each.
pub fn monitor_phase_ms(monitor: MonitorId, interval_ms: i64) -> i64 {
    if interval_ms <= 0 {
        return 0;
    }
    let mut hash = Sha256::new();
    hash.update(b"meshuptime/phase/monitor/v1\0");
    hash.update(monitor.as_uuid().as_bytes());
    let digest = hash.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    let spread = u64::from_be_bytes(first) % interval_ms.unsigned_abs();
    i64::try_from(spread).unwrap_or(0)
}

/// The number of the window starting at `window_start_ms`, counted from the epoch.
pub fn window_index(phase_ms: i64, interval_ms: i64, window_start_ms: i64) -> i64 {
    if interval_ms <= 0 {
        return 0;
    }
    (window_start_ms - phase_ms).div_euclid(interval_ms)
}

/// The start of the window containing `t_ms`.
pub fn window_start(phase_ms: i64, interval_ms: i64, t_ms: i64) -> i64 {
    if interval_ms <= 0 {
        return t_ms;
    }
    phase_ms + (t_ms - phase_ms).div_euclid(interval_ms) * interval_ms
}

/// The first window that starts after `t_ms`.
pub fn next_window(phase_ms: i64, interval_ms: i64, t_ms: i64) -> i64 {
    window_start(phase_ms, interval_ms, t_ms).saturating_add(interval_ms.max(1))
}

macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(&self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
        }

        impl FromStr for $name {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok($name::$variant),)+
                    other => Err(format!("unknown {}: {other}", stringify!($name))),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

string_enum! {
    /// Why a check found the target unhealthy: the target's fault, as far as a probe can tell.
    TargetFailure {
        ConnectionRefused => "connection_refused",
        ConnectionFailed => "connection_failed",
        Timeout => "timeout",
        Tls => "tls",
        HttpStatus => "http_status",
        HttpHeader => "http_header",
        HttpBody => "http_body",
        DnsNoSuchName => "dns_no_such_name",
        DnsNoRecords => "dns_no_records",
        DnsMismatch => "dns_mismatch",
        DnsError => "dns_error",
        CertificateExpiring => "certificate_expiring",
        CertificateInvalid => "certificate_invalid",
    }
}

string_enum! {
    /// Why a probe could not check at all: never evidence about the target.
    ProbeFailure {
        TargetRefused => "target_refused",
        ResolverUnavailable => "resolver_unavailable",
        Capacity => "capacity",
        Internal => "internal",
    }
}

/// One check's result, as this node keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub id: ObservationId,
    pub monitor_id: MonitorId,
    pub revision_id: RevisionId,
    pub window_start_ms: i64,
    pub started_at_ms: i64,
    pub outcome: ProbeOutcome,
    pub latency_ms: Option<u32>,
    pub status: Option<u16>,
    pub message: String,
}

/// What one check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "failure", rename_all = "snake_case")]
pub enum ProbeOutcome {
    Up,
    Down(TargetFailure),
    ProbeError(ProbeFailure),
}

impl ProbeOutcome {
    /// Probe errors say nothing about the target, so they never count for or against uptime.
    pub fn counts_for_uptime(&self) -> bool {
        !matches!(self, ProbeOutcome::ProbeError(_))
    }

    pub fn kind(&self) -> &'static str {
        match self {
            ProbeOutcome::Up => "up",
            ProbeOutcome::Down(_) => "down",
            ProbeOutcome::ProbeError(_) => "probe_error",
        }
    }

    pub fn failure(&self) -> Option<&'static str> {
        match self {
            ProbeOutcome::Up => None,
            ProbeOutcome::Down(f) => Some(f.as_str()),
            ProbeOutcome::ProbeError(f) => Some(f.as_str()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{MonitorId, NodeId, RevisionId};
    use uuid::Uuid;

    fn ids(n: u128) -> (MonitorId, RevisionId, NodeId) {
        (
            MonitorId::from_uuid(Uuid::from_u128(n)),
            RevisionId::from_uuid(Uuid::from_u128(n + 1)),
            NodeId::from_uuid(Uuid::from_u128(n + 2)),
        )
    }

    #[test]
    fn logical_id_is_deterministic_and_sensitive_to_every_input() {
        let (m, r, n) = ids(1);
        let base = logical_id(m, r, n, 60_000);
        assert_eq!(base, logical_id(m, r, n, 60_000));
        assert_eq!(base.to_string().len(), 32);
        let (m2, r2, n2) = ids(100);
        assert_ne!(base, logical_id(m2, r, n, 60_000));
        assert_ne!(base, logical_id(m, r2, n, 60_000));
        assert_ne!(base, logical_id(m, r, n2, 60_000));
        assert_ne!(base, logical_id(m, r, n, 120_000));
        assert_eq!(base.to_string().parse::<ObservationId>().unwrap(), base);
    }

    #[test]
    fn phase_is_stable_and_within_the_interval() {
        let (m, _, n) = ids(7);
        let phase = phase_ms(m, n, 60_000);
        assert!((0..60_000).contains(&phase));
        assert_eq!(phase, phase_ms(m, n, 60_000));
        // Different nodes are spread over the interval (not all at the same instant).
        let phases: std::collections::BTreeSet<i64> = (0..50u128)
            .map(|i| phase_ms(m, NodeId::from_uuid(Uuid::from_u128(1000 + i)), 60_000))
            .collect();
        assert!(phases.len() > 40);
    }

    #[test]
    fn monitor_phase_is_stable_and_window_index_counts_windows() {
        let (m, _, _) = ids(7);
        let phase = monitor_phase_ms(m, 60_000);
        assert!((0..60_000).contains(&phase));
        assert_eq!(phase, monitor_phase_ms(m, 60_000));
        assert_eq!(window_index(5_000, 60_000, 5_000), 0);
        assert_eq!(window_index(5_000, 60_000, 65_000), 1);
        assert_eq!(window_index(5_000, 60_000, -55_000), -1);
        let start = window_start(phase, 60_000, 1_700_000_123_456);
        assert_eq!(
            window_index(phase, 60_000, start + 60_000),
            window_index(phase, 60_000, start) + 1
        );
    }

    #[test]
    fn windows_start_at_the_phase_and_cover_time_exactly_once() {
        assert_eq!(window_start(5_000, 60_000, 5_000), 5_000);
        assert_eq!(window_start(5_000, 60_000, 64_999), 5_000);
        assert_eq!(window_start(5_000, 60_000, 65_000), 65_000);
        assert_eq!(window_start(5_000, 60_000, 4_999), -55_000);
        assert_eq!(next_window(5_000, 60_000, 5_000), 65_000);
        assert_eq!(next_window(5_000, 60_000, 4_000), 5_000);
    }

    #[test]
    fn failures_classify_as_target_or_probe() {
        assert!(ProbeOutcome::Up.counts_for_uptime());
        assert!(ProbeOutcome::Down(TargetFailure::Timeout).counts_for_uptime());
        assert!(!ProbeOutcome::ProbeError(ProbeFailure::Capacity).counts_for_uptime());
        for &f in TargetFailure::ALL {
            assert_eq!(f.as_str().parse::<TargetFailure>().unwrap(), f);
        }
        for &f in ProbeFailure::ALL {
            assert_eq!(f.as_str().parse::<ProbeFailure>().unwrap(), f);
        }
    }
}
