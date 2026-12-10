//! Incidents: an identity row plus append-only events folded deterministically
//! (design Part A §A1–A3).

mod change;
mod fold;

pub use change::*;
pub use fold::*;

use crate::ids::{IncidentEventId, IncidentId, MonitorId, NodeId, OperationId, PrincipalId};
use crate::monitor::Author;
use crate::time::{ClockError, RevisionClock, TimestampMs, next_clock};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IncidentDomainError {
    #[error("invalid incident event: {0}")]
    InvalidEvent(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IncidentKind {
    /// Opened by the monitor's owner when it saw an outage.
    Auto,
    /// Opened by a person.
    Manual,
    /// A scheduled maintenance window.
    Maintenance,
}

impl IncidentKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            IncidentKind::Auto => "auto",
            IncidentKind::Manual => "manual",
            IncidentKind::Maintenance => "maintenance",
        }
    }

    pub fn parse(s: &str) -> Result<IncidentKind, IncidentDomainError> {
        match s {
            "auto" => Ok(IncidentKind::Auto),
            "manual" => Ok(IncidentKind::Manual),
            "maintenance" => Ok(IncidentKind::Maintenance),
            _ => Err(IncidentDomainError::InvalidEvent(format!(
                "unknown incident kind {s:?}"
            ))),
        }
    }
}

/// The identity row: written once, never deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentIdentity {
    pub incident_id: IncidentId,
    pub kind: IncidentKind,
    /// The monitor an automatic incident watches; manual and maintenance incidents name their
    /// monitors in events.
    pub monitor_id: Option<MonitorId>,
    pub opened_at: TimestampMs,
    pub created_by_node: NodeId,
    pub created_by: PrincipalId,
    pub created_op: Option<OperationId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentEvent {
    pub event_id: IncidentEventId,
    pub incident_id: IncidentId,
    pub clock: RevisionClock,
    pub change: IncidentChange,
    pub author: Author,
    pub created_at: TimestampMs,
}

/// One incident in full: its identity, folded state ([`fold_for_display`]) and every event in
/// fold order. What the incident projection holds, and what status pages are computed from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentDetail {
    pub identity: IncidentIdentity,
    pub state: IncidentState,
    pub events: Vec<IncidentEvent>,
}

/// Clock for a new event: `max(now, latest + 1)`, floored at `opened_at + 2` so that only the
/// creator's initial rows can sort at or before a merge event (pinned at `opened_at + 1`).
pub fn next_incident_clock(
    identity: &IncidentIdentity,
    events: &[IncidentEvent],
    now: TimestampMs,
) -> Result<RevisionClock, ClockError> {
    let floor = identity.opened_at.0.saturating_add(1);
    let parent = events.iter().map(|e| e.clock.0).max().unwrap_or(i64::MIN);
    next_clock(Some(RevisionClock(parent.max(floor))), now)
}

const MERGE_TAG: &[u8] = b"meshuptime/incident-merge/v1\0";

/// The id of the event that merges `dup` into `into`: the same for every writer.
pub fn merged_event_id(dup: IncidentId, into: IncidentId) -> IncidentEventId {
    let digest = Sha256::new()
        .chain_update(MERGE_TAG)
        .chain_update(dup.as_uuid().as_bytes())
        .chain_update(into.as_uuid().as_bytes())
        .finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    IncidentEventId::from_uuid(uuid::Builder::from_custom_bytes(bytes).into_uuid())
}

/// The whole `merged` event for a duplicate, byte-identical whichever owner writes it: it
/// sorts right after the duplicate's opening, authored by the node that created it.
pub fn merged_event(dup: &IncidentIdentity, into: IncidentId) -> IncidentEvent {
    let clock = dup.opened_at.0.saturating_add(1);
    IncidentEvent {
        event_id: merged_event_id(dup.incident_id, into),
        incident_id: dup.incident_id,
        clock: RevisionClock(clock),
        change: IncidentChange::Merged(MergedInto { into }),
        author: Author {
            node_id: dup.created_by_node,
            principal: PrincipalId::system(),
        },
        created_at: TimestampMs(clock),
    }
}

/// The incident duplicates merge into: among a monitor's unresolved automatic incidents the
/// smallest `(opened_at, incident_id)`. Callers pass one monitor's incidents.
pub fn canonical(incidents: &[(IncidentIdentity, IncidentState)]) -> Option<IncidentId> {
    incidents
        .iter()
        .filter(|(id, state)| {
            id.kind == IncidentKind::Auto
                && matches!(state.lifecycle, Lifecycle::Provisional | Lifecycle::Open)
        })
        .map(|(id, _)| (id.opened_at, id.incident_id))
        .min()
        .map(|(_, incident_id)| incident_id)
}
