//! Heartbeat monitors: ping tokens and the newest ping each node received (spec §13).

use crate::ids::{MonitorId, NodeId};
use crate::monitor::health::{MAX_PROBE_MESSAGE_CHARS, ProbeState};
use crate::time::TimestampMs;
use serde::{Deserialize, Serialize};

/// A ping token's SHA-256 (64 lowercase hex), written once by the node that issued it. The
/// newest token of a monitor is the valid one, so rotating means issuing another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatToken {
    pub token_hash: String,
    pub monitor_id: MonitorId,
    pub issued_by: NodeId,
    pub issued_at: TimestampMs,
}

/// The newest ping a node received for a monitor; that node is the row's only writer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatPing {
    pub monitor_id: MonitorId,
    pub node_id: NodeId,
    pub last_ping_at_ms: i64,
}

/// The token that is valid for a monitor: the newest issued (ties: the larger hash).
pub fn current_token<'a>(
    tokens: impl IntoIterator<Item = &'a HeartbeatToken>,
) -> Option<&'a HeartbeatToken> {
    tokens.into_iter().max_by(|a, b| {
        a.issued_at
            .0
            .cmp(&b.issued_at.0)
            .then(a.token_hash.cmp(&b.token_hash))
    })
}

pub fn validate_heartbeat_token(t: &HeartbeatToken) -> Result<(), String> {
    if t.token_hash.len() != 64
        || !t
            .token_hash
            .chars()
            .all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    {
        return Err("token_hash must be 64 lowercase hex characters".into());
    }
    if t.issued_at.0 <= 0 {
        return Err("issued_at must be positive".into());
    }
    Ok(())
}

pub fn validate_heartbeat_ping(p: &HeartbeatPing) -> Result<(), String> {
    if p.last_ping_at_ms <= 0 {
        return Err("last_ping_at_ms must be positive".into());
    }
    Ok(())
}

pub fn validate_probe_state(s: &ProbeState) -> Result<(), String> {
    if s.region.chars().count() > 64 || s.region.chars().any(char::is_control) {
        return Err("region: at most 64 characters, no control characters".into());
    }
    if s.message.chars().count() > MAX_PROBE_MESSAGE_CHARS {
        return Err(format!(
            "message: at most {MAX_PROBE_MESSAGE_CHARS} characters"
        ));
    }
    if s.observed_at_ms <= 0 {
        return Err("observed_at_ms must be positive".into());
    }
    if s.fingerprint.len() > 64 || !s.fingerprint.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("fingerprint: at most 64 hex characters".into());
    }
    Ok(())
}
