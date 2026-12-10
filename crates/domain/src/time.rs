//! Wall-clock timestamps and the monitor revision clock.

use serde::{Deserialize, Serialize};

/// Milliseconds since the Unix epoch (UTC), as stored in Corrosion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TimestampMs(pub i64);

impl TimestampMs {
    /// RFC 3339 in UTC with exactly three fractional digits (`2025-12-06T00:00:00.120Z`), so
    /// string order is time order. Values outside the representable calendar range (never
    /// produced by validated data) render as the raw number.
    pub fn to_rfc3339(&self) -> String {
        match jiff::Timestamp::from_millisecond(self.0) {
            Ok(t) => format!("{t:.3}"),
            Err(_) => self.0.to_string(),
        }
    }
}

/// Ordering key of a monitor revision (see ADR-0005).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RevisionClock(pub i64);

/// Upper bound for revision clocks: 3000-01-01T00:00:00Z in milliseconds.
pub const MAX_CLOCK_MS: i64 = 32_503_680_000_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClockError {
    #[error("revision clock {0} is outside 0..={MAX_CLOCK_MS}")]
    OutOfRange(i64),
    #[error("revision clock overflowed")]
    Overflow,
}

impl RevisionClock {
    pub fn is_valid(&self) -> bool {
        (0..=MAX_CLOCK_MS).contains(&self.0)
    }
}

/// Clock for a new revision: `max(now, parent + 1)`. A child therefore always sorts after
/// its parent, whatever the wall clocks of the two writers say.
pub fn next_clock(
    parent: Option<RevisionClock>,
    now: TimestampMs,
) -> Result<RevisionClock, ClockError> {
    let candidate = match parent {
        Some(p) => {
            let after_parent = p.0.checked_add(1).ok_or(ClockError::Overflow)?;
            now.0.max(after_parent)
        }
        None => now.0,
    };
    let clock = RevisionClock(candidate);
    if clock.is_valid() {
        Ok(clock)
    } else {
        Err(ClockError::OutOfRange(candidate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_clock_without_parent_is_now() {
        assert_eq!(
            next_clock(None, TimestampMs(1000)).unwrap(),
            RevisionClock(1000)
        );
    }

    #[test]
    fn next_clock_uses_now_when_ahead_of_parent() {
        assert_eq!(
            next_clock(Some(RevisionClock(1000)), TimestampMs(5000)).unwrap(),
            RevisionClock(5000)
        );
    }

    #[test]
    fn next_clock_is_strictly_after_parent_even_with_skew() {
        assert_eq!(
            next_clock(Some(RevisionClock(5000)), TimestampMs(1000)).unwrap(),
            RevisionClock(5001)
        );
        assert_eq!(
            next_clock(Some(RevisionClock(5000)), TimestampMs(5000)).unwrap(),
            RevisionClock(5001)
        );
    }

    #[test]
    fn next_clock_rejects_out_of_bound() {
        assert!(next_clock(Some(RevisionClock(MAX_CLOCK_MS)), TimestampMs(0)).is_err());
        assert!(next_clock(None, TimestampMs(-1)).is_err());
        assert!(next_clock(None, TimestampMs(MAX_CLOCK_MS + 1)).is_err());
        assert!(next_clock(Some(RevisionClock(i64::MAX)), TimestampMs(0)).is_err());
        assert_eq!(
            next_clock(None, TimestampMs(MAX_CLOCK_MS)).unwrap(),
            RevisionClock(MAX_CLOCK_MS)
        );
    }

    #[test]
    fn timestamp_renders_rfc3339_utc() {
        assert_eq!(TimestampMs(0).to_rfc3339(), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            TimestampMs(1_764_979_200_123).to_rfc3339(),
            "2025-12-06T00:00:00.123Z"
        );
    }

    #[test]
    fn rfc3339_always_has_three_fractional_digits() {
        // Fixed width keeps string order equal to time order.
        assert_eq!(
            TimestampMs(1_700_000_000_660).to_rfc3339(),
            "2023-11-14T22:13:20.660Z"
        );
        assert_eq!(
            TimestampMs(1_700_000_000_000).to_rfc3339(),
            "2023-11-14T22:13:20.000Z"
        );
        assert_eq!(
            TimestampMs(1_700_000_000_661).to_rfc3339(),
            "2023-11-14T22:13:20.661Z"
        );
    }
}
