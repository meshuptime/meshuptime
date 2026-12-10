//! Incident histories for the summary and uptime tests, built event by event and folded as the
//! projection folds them.

use crate::ids::{IncidentEventId, IncidentId, MonitorId, NodeId, PrincipalId};
use crate::incident::{
    Detected, Impact, IncidentChange, IncidentDetail, IncidentEvent, IncidentIdentity,
    IncidentKind, MergedInto, Opened, Progress, Resolution, ResolvedBy, Scheduled, Update,
    fold_for_display,
};
use crate::monitor::Author;
use crate::time::{RevisionClock, TimestampMs};
use uuid::Uuid;

pub const DAY: i64 = 24 * 60 * 60 * 1000;
pub const HOUR: i64 = 60 * 60 * 1000;
pub const MINUTE: i64 = 60 * 1000;
/// Midnight UTC, 2027-01-15.
pub const T0: i64 = 1_800_000_000_000 - 1_800_000_000_000 % DAY;

pub fn monitor(n: u128) -> MonitorId {
    MonitorId::from_uuid(Uuid::from_u128(n))
}

pub fn incident_id(n: u128) -> IncidentId {
    IncidentId::from_uuid(Uuid::from_u128(0x1_0000 + n))
}

/// An incident under construction: its identity and the events added so far.
#[derive(Clone)]
pub struct Builder {
    identity: IncidentIdentity,
    events: Vec<IncidentEvent>,
    author: Author,
}

fn identity(n: u128, kind: IncidentKind, monitor: Option<MonitorId>, at: i64) -> IncidentIdentity {
    IncidentIdentity {
        incident_id: incident_id(n),
        kind,
        monitor_id: monitor,
        opened_at: TimestampMs(at),
        created_by_node: NodeId::from_uuid(Uuid::from_u128(0x7)),
        created_by: PrincipalId::system(),
        created_op: None,
    }
}

/// An automatic incident of `monitor`, detected at `at`.
pub fn auto(n: u128, monitor: MonitorId, at: i64) -> Builder {
    Builder {
        identity: identity(n, IncidentKind::Auto, Some(monitor), at),
        events: Vec::new(),
        author: Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(0x7)),
            principal: PrincipalId::system(),
        },
    }
    .detected(at)
}

/// A manual incident opened at `at`.
pub fn manual(n: u128, at: i64, title: &str, impact: Impact, monitors: &[MonitorId]) -> Builder {
    let b = Builder {
        identity: identity(n, IncidentKind::Manual, None, at),
        events: Vec::new(),
        author: Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(0x7)),
            principal: PrincipalId::new("user:operator").unwrap_or_else(|_| PrincipalId::cli()),
        },
    };
    b.push(
        at,
        IncidentChange::Opened(Opened {
            title: title.into(),
            impact,
            monitors: monitors.to_vec(),
            message: Some(format!("{title} opened")),
        }),
    )
}

/// A maintenance window scheduled at `at` for `[starts, ends)`.
pub fn maintenance(
    n: u128,
    at: i64,
    title: &str,
    monitors: &[MonitorId],
    starts: i64,
    ends: i64,
) -> Builder {
    let b = Builder {
        identity: identity(n, IncidentKind::Maintenance, None, at),
        events: Vec::new(),
        author: Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(0x7)),
            principal: PrincipalId::cli(),
        },
    };
    b.push(
        at,
        IncidentChange::Scheduled(Scheduled {
            title: title.into(),
            monitors: monitors.to_vec(),
            starts_at_ms: starts,
            ends_at_ms: ends,
            message: Some(format!("{title} scheduled")),
        }),
    )
}

impl Builder {
    pub fn push(mut self, at: i64, change: IncidentChange) -> Builder {
        let seq = self.events.len() as u128 + 1;
        let id = (self.identity.incident_id.as_uuid().as_u128() << 16) | seq;
        self.events.push(IncidentEvent {
            event_id: IncidentEventId::from_uuid(Uuid::from_u128(id)),
            incident_id: self.identity.incident_id,
            clock: RevisionClock(at),
            change,
            author: self.author.clone(),
            created_at: TimestampMs(at),
        });
        self
    }

    /// Every later event is written as `node`/`principal`.
    pub fn by(mut self, node: NodeId, principal: &str) -> Builder {
        self.author = Author {
            node_id: node,
            principal: PrincipalId::new(principal).unwrap_or_else(|_| PrincipalId::cli()),
        };
        self
    }

    pub fn created_by(mut self, node: NodeId, principal: &str) -> Builder {
        self.identity.created_by_node = node;
        self.identity.created_by =
            PrincipalId::new(principal).unwrap_or_else(|_| PrincipalId::cli());
        self
    }

    pub fn detected(self, at: i64) -> Builder {
        self.detected_as(at, "down", "rule_met")
    }

    pub fn detected_as(self, at: i64, state: &str, reason: &str) -> Builder {
        self.push(
            at,
            IncidentChange::Detected(Detected {
                state: state.into(),
                reason: reason.into(),
            }),
        )
    }

    pub fn confirmed(self, at: i64) -> Builder {
        self.push(at, IncidentChange::Confirmed)
    }

    pub fn acknowledged(self, at: i64) -> Builder {
        self.push(at, IncidentChange::Acknowledged)
    }

    pub fn resolved(self, at: i64) -> Builder {
        self.push(
            at,
            IncidentChange::Resolved(Resolution {
                by: ResolvedBy::Auto,
                message: None,
            }),
        )
    }

    pub fn resolved_saying(self, at: i64, message: &str) -> Builder {
        self.push(
            at,
            IncidentChange::Resolved(Resolution {
                by: ResolvedBy::User,
                message: Some(message.into()),
            }),
        )
    }

    pub fn reopened(self, at: i64) -> Builder {
        self.push(
            at,
            IncidentChange::Reopened(Resolution {
                by: ResolvedBy::Auto,
                message: None,
            }),
        )
    }

    pub fn update(self, at: i64, status: Progress, message: &str) -> Builder {
        self.push(
            at,
            IncidentChange::Update(Update {
                status,
                message: message.into(),
                impact: None,
                monitors: None,
            }),
        )
    }

    pub fn impact(self, at: i64, impact: Impact) -> Builder {
        self.push(
            at,
            IncidentChange::Update(Update {
                status: Progress::Identified,
                message: format!("now {impact:?}"),
                impact: Some(impact),
                monitors: None,
            }),
        )
    }

    pub fn monitors(self, at: i64, monitors: &[MonitorId]) -> Builder {
        self.push(
            at,
            IncidentChange::Update(Update {
                status: Progress::Identified,
                message: "scope changed".into(),
                impact: None,
                monitors: Some(monitors.to_vec()),
            }),
        )
    }

    pub fn rescheduled(
        self,
        at: i64,
        title: &str,
        monitors: &[MonitorId],
        starts: i64,
        ends: i64,
    ) -> Builder {
        self.push(
            at,
            IncidentChange::Scheduled(Scheduled {
                title: title.into(),
                monitors: monitors.to_vec(),
                starts_at_ms: starts,
                ends_at_ms: ends,
                message: None,
            }),
        )
    }

    pub fn cancelled(self, at: i64) -> Builder {
        self.push(at, IncidentChange::Cancelled)
    }

    pub fn merged_into(self, into: IncidentId) -> Builder {
        let at = self.identity.opened_at.0 + 1;
        self.push(at, IncidentChange::Merged(MergedInto { into }))
    }

    /// The incident as the projection holds it.
    pub fn detail(&self) -> IncidentDetail {
        let mut events = self.events.clone();
        events.sort_by_key(|e| (e.clock, e.event_id));
        IncidentDetail {
            state: fold_for_display(&self.identity, &events),
            identity: self.identity.clone(),
            events,
        }
    }
}
