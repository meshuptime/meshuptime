//! One incident event's payload. `kind`/`value` are the stored columns; every value is a
//! canonical JSON object (`{}` when there is nothing to say) and `parse` accepts only what
//! `value` produces, so two nodes never disagree about the bytes of a row.

use super::IncidentDomainError;
use crate::ids::{IncidentId, MonitorId};
use crate::time::MAX_CLOCK_MS;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub const MAX_VALUE_BYTES: usize = 2048;
pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_MESSAGE_CHARS: usize = 1500;
pub const MAX_MONITORS: usize = 20;
pub const MAX_DETECTED_TEXT_CHARS: usize = 32;
pub const MAX_WINDOW_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Impact {
    Minor,
    Major,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Progress {
    Investigating,
    Identified,
    Monitoring,
}

/// Who resolved or reopened: the owner's watcher or a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedBy {
    Auto,
    User,
}

/// The health state and reason the owner saw (`down`, `rule_met`), kept as short strings so a
/// newer build's vocabulary never makes an older build reject the row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detected {
    pub state: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    pub title: String,
    pub impact: Impact,
    pub monitors: Vec<MonitorId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub status: Progress,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<Impact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitors: Option<Vec<MonitorId>>,
}

/// Payload of `resolved` and `reopened`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    pub by: ResolvedBy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergedInto {
    pub into: IncidentId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scheduled {
    pub title: String,
    pub monitors: Vec<MonitorId>,
    pub starts_at_ms: i64,
    pub ends_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// No payload: stored as `{}`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IncidentChange {
    Detected(Detected),
    Confirmed,
    Opened(Opened),
    Update(Update),
    Acknowledged,
    Resolved(Resolution),
    Reopened(Resolution),
    Merged(MergedInto),
    Scheduled(Scheduled),
    Cancelled,
}

fn bad(kind: &str, m: &str) -> IncidentDomainError {
    IncidentDomainError::InvalidEvent(format!("{kind}: {m}"))
}

/// Text rule shared by titles and messages: 1..=max chars, no control characters but `\n`.
fn check_text(kind: &str, what: &str, s: &str, max: usize) -> Result<(), IncidentDomainError> {
    let n = s.chars().count();
    if n == 0 || n > max {
        return Err(bad(kind, &format!("{what} must be 1-{max} characters")));
    }
    if s.chars().any(|c| c.is_control() && c != '\n') {
        return Err(bad(kind, &format!("{what} has a control character")));
    }
    Ok(())
}

fn check_message(kind: &str, m: &Option<String>) -> Result<(), IncidentDomainError> {
    match m {
        Some(m) => check_text(kind, "message", m, MAX_MESSAGE_CHARS),
        None => Ok(()),
    }
}

fn check_monitors(kind: &str, ids: &[MonitorId]) -> Result<(), IncidentDomainError> {
    if ids.is_empty() || ids.len() > MAX_MONITORS {
        return Err(bad(kind, &format!("1-{MAX_MONITORS} monitors required")));
    }
    let mut seen = ids.to_vec();
    seen.sort();
    seen.dedup();
    if seen.len() != ids.len() {
        return Err(bad(kind, "monitors must be distinct"));
    }
    Ok(())
}

/// A maintenance window: `0 < ends − starts ≤ 30 days`, both inside the clock range.
pub fn check_window(kind: &str, starts: i64, ends: i64) -> Result<(), IncidentDomainError> {
    let in_range = (0..=MAX_CLOCK_MS).contains(&starts) && (0..=MAX_CLOCK_MS).contains(&ends);
    if !in_range || ends <= starts || ends - starts > MAX_WINDOW_MS {
        return Err(bad(kind, "window must be 0 < ends - starts <= 30 days"));
    }
    Ok(())
}

fn check_detected_text(kind: &str, what: &str, s: &str) -> Result<(), IncidentDomainError> {
    let ok = !s.is_empty()
        && s.len() <= MAX_DETECTED_TEXT_CHARS
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'));
    if ok {
        Ok(())
    } else {
        Err(bad(
            kind,
            &format!("{what} must be 1-32 chars of [a-z0-9_]"),
        ))
    }
}

/// Deserializes `value` as `T`, validates it, and requires it to be byte-identical to the
/// re-serialization.
fn decode<T: Serialize + DeserializeOwned>(
    kind: &str,
    value: &str,
    validate: impl FnOnce(&T) -> Result<(), IncidentDomainError>,
) -> Result<T, IncidentDomainError> {
    let parsed: T = serde_json::from_str(value).map_err(|_| bad(kind, "not a valid object"))?;
    validate(&parsed)?;
    if serde_json::to_string(&parsed).ok().as_deref() != Some(value) {
        return Err(bad(kind, "not in canonical form"));
    }
    Ok(parsed)
}

fn encode<T: Serialize>(payload: &T) -> String {
    serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string())
}

impl IncidentChange {
    pub const fn kind(&self) -> &'static str {
        match self {
            IncidentChange::Detected(_) => "detected",
            IncidentChange::Confirmed => "confirmed",
            IncidentChange::Opened(_) => "opened",
            IncidentChange::Update(_) => "update",
            IncidentChange::Acknowledged => "acknowledged",
            IncidentChange::Resolved(_) => "resolved",
            IncidentChange::Reopened(_) => "reopened",
            IncidentChange::Merged(_) => "merged",
            IncidentChange::Scheduled(_) => "scheduled",
            IncidentChange::Cancelled => "cancelled",
        }
    }

    pub fn value(&self) -> String {
        match self {
            IncidentChange::Detected(p) => encode(p),
            IncidentChange::Opened(p) => encode(p),
            IncidentChange::Update(p) => encode(p),
            IncidentChange::Resolved(p) | IncidentChange::Reopened(p) => encode(p),
            IncidentChange::Merged(p) => encode(p),
            IncidentChange::Scheduled(p) => encode(p),
            IncidentChange::Confirmed
            | IncidentChange::Acknowledged
            | IncidentChange::Cancelled => encode(&Empty {}),
        }
    }

    /// Parses stored columns, accepting only the canonical form this build writes.
    pub fn parse(kind: &str, value: &str) -> Result<IncidentChange, IncidentDomainError> {
        if value.len() > MAX_VALUE_BYTES {
            return Err(bad(kind, "value too large"));
        }
        let none = |_: &Empty| Ok(());
        Ok(match kind {
            "detected" => IncidentChange::Detected(decode(kind, value, |p: &Detected| {
                check_detected_text(kind, "state", &p.state)?;
                check_detected_text(kind, "reason", &p.reason)
            })?),
            "confirmed" => {
                decode(kind, value, none)?;
                IncidentChange::Confirmed
            }
            "opened" => IncidentChange::Opened(decode(kind, value, |p: &Opened| {
                check_text(kind, "title", &p.title, MAX_TITLE_CHARS)?;
                check_monitors(kind, &p.monitors)?;
                check_message(kind, &p.message)
            })?),
            "update" => IncidentChange::Update(decode(kind, value, |p: &Update| {
                check_text(kind, "message", &p.message, MAX_MESSAGE_CHARS)?;
                match &p.monitors {
                    Some(m) => check_monitors(kind, m),
                    None => Ok(()),
                }
            })?),
            "acknowledged" => {
                decode(kind, value, none)?;
                IncidentChange::Acknowledged
            }
            "resolved" => IncidentChange::Resolved(decode(kind, value, |p: &Resolution| {
                check_message(kind, &p.message)
            })?),
            "reopened" => IncidentChange::Reopened(decode(kind, value, |p: &Resolution| {
                check_message(kind, &p.message)
            })?),
            "merged" => IncidentChange::Merged(decode(kind, value, |_: &MergedInto| Ok(()))?),
            "scheduled" => IncidentChange::Scheduled(decode(kind, value, |p: &Scheduled| {
                check_text(kind, "title", &p.title, MAX_TITLE_CHARS)?;
                check_monitors(kind, &p.monitors)?;
                check_window(kind, p.starts_at_ms, p.ends_at_ms)?;
                check_message(kind, &p.message)
            })?),
            "cancelled" => {
                decode(kind, value, none)?;
                IncidentChange::Cancelled
            }
            _ => return Err(bad(kind, "unknown kind")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn mon(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn all_changes() -> Vec<IncidentChange> {
        vec![
            IncidentChange::Detected(Detected {
                state: "down".into(),
                reason: "rule_met".into(),
            }),
            IncidentChange::Confirmed,
            IncidentChange::Opened(Opened {
                title: "Checkout slow".into(),
                impact: Impact::Major,
                monitors: vec![mon(1), mon(2)],
                message: Some("Looking.\nSecond line".into()),
            }),
            IncidentChange::Opened(Opened {
                title: "t".into(),
                impact: Impact::Minor,
                monitors: vec![mon(1)],
                message: None,
            }),
            IncidentChange::Update(Update {
                status: Progress::Identified,
                message: "Found it".into(),
                impact: Some(Impact::Critical),
                monitors: Some(vec![mon(3)]),
            }),
            IncidentChange::Update(Update {
                status: Progress::Monitoring,
                message: "m".into(),
                impact: None,
                monitors: None,
            }),
            IncidentChange::Acknowledged,
            IncidentChange::Resolved(Resolution {
                by: ResolvedBy::Auto,
                message: None,
            }),
            IncidentChange::Reopened(Resolution {
                by: ResolvedBy::User,
                message: Some("again".into()),
            }),
            IncidentChange::Merged(MergedInto {
                into: IncidentId::from_uuid(Uuid::from_u128(9)),
            }),
            IncidentChange::Scheduled(Scheduled {
                title: "DB upgrade".into(),
                monitors: vec![mon(1)],
                starts_at_ms: 1000,
                ends_at_ms: 2000,
                message: None,
            }),
            IncidentChange::Cancelled,
        ]
    }

    #[test]
    fn changes_round_trip_in_canonical_form_only() {
        for c in all_changes() {
            assert!(c.value().len() <= MAX_VALUE_BYTES);
            assert_eq!(
                IncidentChange::parse(c.kind(), &c.value()).unwrap(),
                c,
                "{}",
                c.kind()
            );
        }
        assert_eq!(IncidentChange::Confirmed.value(), "{}");
        assert_eq!(
            IncidentChange::Resolved(Resolution {
                by: ResolvedBy::Auto,
                message: None
            })
            .value(),
            r#"{"by":"auto"}"#
        );

        let m = "00000000-0000-0000-0000-000000000001";
        let long = "x".repeat(MAX_MESSAGE_CHARS + 1);
        let bad_values: Vec<(&str, String)> = vec![
            ("confirmed", "{ }".into()),
            ("confirmed", r#"{"x":1}"#.into()),
            ("acknowledged", "null".into()),
            ("cancelled", "".into()),
            ("detected", r#"{"reason":"rule_met","state":"down"}"#.into()),
            ("detected", r#"{"state":"Down","reason":"rule_met"}"#.into()),
            ("detected", r#"{"state":"","reason":"rule_met"}"#.into()),
            ("resolved", r#"{"by":"auto","message":null}"#.into()),
            ("resolved", r#"{"by":"robot"}"#.into()),
            ("resolved", r#"{"by":"auto","message":""}"#.into()),
            ("resolved", format!(r#"{{"by":"auto","message":"{long}"}}"#)),
            ("reopened", r#"{"by":"user","message":"a\u0007b"}"#.into()),
            (
                "opened",
                format!(r#"{{"title":"","impact":"minor","monitors":["{m}"]}}"#),
            ),
            (
                "opened",
                format!(r#"{{"title":"t","impact":"severe","monitors":["{m}"]}}"#),
            ),
            (
                "opened",
                r#"{"title":"t","impact":"minor","monitors":[]}"#.into(),
            ),
            (
                "opened",
                format!(r#"{{"title":"t","impact":"minor","monitors":["{m}","{m}"]}}"#),
            ),
            (
                "opened",
                format!(
                    r#"{{"title":"t","impact":"minor","monitors":["{}"]}}"#,
                    "0000000a-0000-0000-0000-00000000000b".to_uppercase()
                ),
            ),
            ("update", r#"{"status":"done","message":"x"}"#.into()),
            (
                "update",
                r#"{"status":"identified","message":"x","monitors":[]}"#.into(),
            ),
            ("merged", r#"{"into":"nope"}"#.into()),
            (
                "scheduled",
                format!(r#"{{"title":"t","monitors":["{m}"],"starts_at_ms":5,"ends_at_ms":5}}"#),
            ),
            (
                "scheduled",
                format!(
                    r#"{{"title":"t","monitors":["{m}"],"starts_at_ms":0,"ends_at_ms":{}}}"#,
                    MAX_WINDOW_MS + 1
                ),
            ),
            (
                "scheduled",
                format!(r#"{{"title":"t","monitors":["{m}"],"starts_at_ms":-1,"ends_at_ms":5}}"#),
            ),
            ("mystery", "{}".into()),
        ];
        for (kind, value) in bad_values {
            assert!(
                IncidentChange::parse(kind, &value).is_err(),
                "{kind}={value}"
            );
        }
        // At the limits, accepted.
        let max_window = format!(
            r#"{{"title":"t","monitors":["{m}"],"starts_at_ms":0,"ends_at_ms":{MAX_WINDOW_MS}}}"#
        );
        assert!(IncidentChange::parse("scheduled", &max_window).is_ok());
    }

    #[test]
    fn oversized_values_are_rejected() {
        let monitors: Vec<MonitorId> = (1..=20).map(mon).collect();
        let c = IncidentChange::Opened(Opened {
            title: "t".into(),
            impact: Impact::Minor,
            monitors,
            message: Some("é".repeat(MAX_MESSAGE_CHARS)),
        });
        assert!(c.value().len() > MAX_VALUE_BYTES);
        assert!(IncidentChange::parse("opened", &c.value()).is_err());
    }
}
