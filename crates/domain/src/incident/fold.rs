//! The deterministic fold from an incident's events to its state.

use super::{
    Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, Progress, ResolvedBy,
};
use crate::ids::{IncidentId, MonitorId, PrincipalId};
use crate::time::{RevisionClock, TimestampMs};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Provisional,
    Open,
    Resolved,
    Merged { into: IncidentId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub starts_at: TimestampMs,
    pub ends_at: TimestampMs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaintenancePhase {
    Scheduled,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentState {
    pub lifecycle: Lifecycle,
    pub progress: Option<Progress>,
    pub impact: Option<Impact>,
    pub title: String,
    pub monitors: Vec<MonitorId>,
    pub acknowledged: Option<(PrincipalId, RevisionClock)>,
    pub detected_at: Option<TimestampMs>,
    /// When the current outage episode began: the first detection, then every reopen that
    /// applies. Automatic confirmation counts from here, so a reopened incident waits a
    /// whole confirmation period again.
    pub episode_started_at: Option<TimestampMs>,
    pub confirmed_at: Option<TimestampMs>,
    pub resolved_at: Option<TimestampMs>,
    pub resolved_by: Option<ResolvedBy>,
    pub window: Option<Window>,
    pub cancelled: bool,
    /// When the (first) cancel was written, for a cancelled maintenance window.
    pub cancelled_at: Option<TimestampMs>,
}

/// Reduces an incident's events. They apply in `(clock, event_id)` order; one that does not
/// fit the current lifecycle (or the incident's kind) is skipped, never an error, and stays
/// in history. Events of other incidents are ignored. `Merged` is terminal.
pub fn fold(identity: &IncidentIdentity, events: &[IncidentEvent]) -> IncidentState {
    let auto = identity.kind == IncidentKind::Auto;
    let mut state = IncidentState {
        lifecycle: if auto {
            Lifecycle::Provisional
        } else {
            Lifecycle::Open
        },
        progress: None,
        impact: None,
        title: String::new(),
        monitors: Vec::new(),
        acknowledged: None,
        detected_at: auto.then_some(identity.opened_at),
        episode_started_at: auto.then_some(identity.opened_at),
        confirmed_at: None,
        resolved_at: None,
        resolved_by: None,
        window: None,
        cancelled: false,
        cancelled_at: None,
    };
    let mut mine: Vec<&IncidentEvent> = events
        .iter()
        .filter(|e| e.incident_id == identity.incident_id)
        .collect();
    mine.sort_by_key(|e| (e.clock, e.event_id));
    let mut seen_detected = false;
    for e in mine {
        let at = TimestampMs(e.clock.0);
        let live = matches!(state.lifecycle, Lifecycle::Provisional | Lifecycle::Open);
        if matches!(state.lifecycle, Lifecycle::Merged { .. }) {
            break;
        }
        match &e.change {
            IncidentChange::Detected(_) if auto => {
                if !seen_detected {
                    seen_detected = true;
                    state.detected_at = Some(at);
                    state.episode_started_at = Some(at);
                }
            }
            IncidentChange::Confirmed if auto && state.lifecycle == Lifecycle::Provisional => {
                state.lifecycle = Lifecycle::Open;
                state.confirmed_at = Some(at);
            }
            IncidentChange::Opened(o) if identity.kind == IncidentKind::Manual => {
                state.title = o.title.clone();
                state.impact = Some(o.impact);
                state.monitors = o.monitors.clone();
                state.progress = Some(Progress::Investigating);
            }
            IncidentChange::Update(u) => {
                state.progress = Some(u.status);
                if let Some(impact) = u.impact {
                    state.impact = Some(impact);
                }
                if let Some(monitors) = &u.monitors {
                    state.monitors = monitors.clone();
                }
            }
            IncidentChange::Acknowledged if live => {
                state.acknowledged = Some((e.author.principal.clone(), e.clock));
            }
            IncidentChange::Resolved(r) if live => {
                state.lifecycle = Lifecycle::Resolved;
                state.resolved_at = Some(at);
                state.resolved_by = Some(r.by);
            }
            IncidentChange::Reopened(_) if state.lifecycle == Lifecycle::Resolved => {
                // Only an automatic incident that never confirmed goes back to provisional.
                state.lifecycle = if auto && state.confirmed_at.is_none() {
                    Lifecycle::Provisional
                } else {
                    Lifecycle::Open
                };
                state.episode_started_at = Some(at);
                state.resolved_at = None;
                state.resolved_by = None;
                state.acknowledged = None;
            }
            IncidentChange::Merged(m) if live || state.lifecycle == Lifecycle::Resolved => {
                state.lifecycle = Lifecycle::Merged { into: m.into };
            }
            IncidentChange::Scheduled(s) if identity.kind == IncidentKind::Maintenance => {
                state.title = s.title.clone();
                state.monitors = s.monitors.clone();
                state.window = Some(Window {
                    starts_at: TimestampMs(s.starts_at_ms),
                    ends_at: TimestampMs(s.ends_at_ms),
                });
            }
            IncidentChange::Cancelled if identity.kind == IncidentKind::Maintenance => {
                state.cancelled = true;
                state.cancelled_at.get_or_insert(at);
            }
            _ => {}
        }
    }
    state
}

/// The incident's own history: [`fold`] over every event except merges. For a merged
/// duplicate this is what it went through on its side of a partition (confirmed,
/// acknowledged, resolved), which `fold` stops short of: a merge sorts right after the
/// duplicate's opening (`opened_at + 1`), before its own later events.
pub fn fold_unmerged(identity: &IncidentIdentity, events: &[IncidentEvent]) -> IncidentState {
    let own: Vec<IncidentEvent> = events
        .iter()
        .filter(|e| !matches!(e.change, IncidentChange::Merged(_)))
        .cloned()
        .collect();
    fold(identity, &own)
}

/// What an incident shows: its [`fold`], except that a merged duplicate keeps the history it
/// had on its own ([`fold_unmerged`]: confirmed, acknowledged, resolved) with the lifecycle
/// `Merged`, so it never hides that it was announced.
pub fn fold_for_display(identity: &IncidentIdentity, events: &[IncidentEvent]) -> IncidentState {
    let state = fold(identity, events);
    match state.lifecycle {
        Lifecycle::Merged { into } => IncidentState {
            lifecycle: Lifecycle::Merged { into },
            ..fold_unmerged(identity, events)
        },
        _ => state,
    }
}

/// The message of an incident's newest `opened`, `update` or `scheduled` event, in fold order
/// (`(clock, event id)`): what a list shows as its latest word. A new maintenance window
/// replaces it with its own, even none, as it replaces the window's other fields; the note of a
/// resolve or a reopen is not one.
pub fn latest_message(events: &[IncidentEvent]) -> Option<&str> {
    events
        .iter()
        .filter_map(|e| {
            let message = match &e.change {
                IncidentChange::Opened(o) => o.message.as_deref(),
                IncidentChange::Update(u) => Some(u.message.as_str()),
                IncidentChange::Scheduled(s) => s.message.as_deref(),
                _ => return None,
            };
            Some(((e.clock, e.event_id), message))
        })
        .max_by_key(|(order, _)| *order)
        .and_then(|(_, message)| message)
}

/// Where a maintenance incident stands at `now`; `None` before any window is scheduled.
pub fn maintenance_phase(state: &IncidentState, now: TimestampMs) -> Option<MaintenancePhase> {
    if state.cancelled {
        return Some(MaintenancePhase::Cancelled);
    }
    let w = state.window?;
    Some(if now < w.starts_at {
        MaintenancePhase::Scheduled
    } else if now < w.ends_at {
        MaintenancePhase::InProgress
    } else {
        MaintenancePhase::Completed
    })
}

/// The lifecycle and resolution time an incident has at `now`. The fold is independent of the
/// clock, so a maintenance window stays `Open` in it for good; here one whose phase is
/// completed or cancelled counts as resolved, `resolved_at` being the end of its window or the
/// time its cancel was written. Everything else is the fold's own. Never stored.
pub fn effective_lifecycle(
    state: &IncidentState,
    kind: IncidentKind,
    now: TimestampMs,
) -> (Lifecycle, Option<TimestampMs>) {
    if kind == IncidentKind::Maintenance && state.lifecycle == Lifecycle::Open {
        match maintenance_phase(state, now) {
            Some(MaintenancePhase::Cancelled) => {
                return (Lifecycle::Resolved, state.cancelled_at);
            }
            Some(MaintenancePhase::Completed) => {
                return (Lifecycle::Resolved, state.window.map(|w| w.ends_at));
            }
            _ => {}
        }
    }
    (state.lifecycle.clone(), state.resolved_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{IncidentEventId, NodeId};
    use crate::incident::*;
    use crate::monitor::Author;
    use uuid::Uuid;

    fn inc(n: u128) -> IncidentId {
        IncidentId::from_uuid(Uuid::from_u128(n))
    }

    fn mon(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn identity(n: u128, kind: IncidentKind, opened_at: i64) -> IncidentIdentity {
        IncidentIdentity {
            incident_id: inc(n),
            kind,
            monitor_id: (kind == IncidentKind::Auto).then(|| mon(1)),
            opened_at: TimestampMs(opened_at),
            created_by_node: node(7),
            created_by: PrincipalId::system(),
            created_op: None,
        }
    }

    fn ev_by(id: u128, n: u128, clock: i64, who: &str, change: IncidentChange) -> IncidentEvent {
        IncidentEvent {
            event_id: IncidentEventId::from_uuid(Uuid::from_u128(id)),
            incident_id: inc(n),
            clock: RevisionClock(clock),
            change,
            author: Author {
                node_id: node(7),
                principal: PrincipalId::new(who).unwrap(),
            },
            created_at: TimestampMs(clock),
        }
    }

    fn ev(id: u128, clock: i64, change: IncidentChange) -> IncidentEvent {
        ev_by(id, 1, clock, "system", change)
    }

    fn detected() -> IncidentChange {
        IncidentChange::Detected(Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        })
    }

    fn resolved(by: ResolvedBy) -> IncidentChange {
        IncidentChange::Resolved(Resolution { by, message: None })
    }

    fn reopened(by: ResolvedBy) -> IncidentChange {
        IncidentChange::Reopened(Resolution { by, message: None })
    }

    fn auto(events: &[IncidentEvent]) -> IncidentState {
        fold(&identity(1, IncidentKind::Auto, 100), events)
    }

    #[test]
    fn fold_lifecycle_table() {
        // Auto: nothing yet is provisional, with detected_at defaulting to opened_at.
        let s = auto(&[]);
        assert_eq!(s.lifecycle, Lifecycle::Provisional);
        assert_eq!(s.detected_at, Some(TimestampMs(100)));

        // detected -> confirmed -> resolved -> reopened.
        let s = auto(&[ev(1, 100, detected())]);
        assert_eq!(
            (s.lifecycle.clone(), s.detected_at),
            (Lifecycle::Provisional, Some(TimestampMs(100)))
        );
        let s = auto(&[
            ev(1, 100, detected()),
            ev(2, 160, IncidentChange::Confirmed),
        ]);
        assert_eq!(s.lifecycle, Lifecycle::Open);
        assert_eq!(s.confirmed_at, Some(TimestampMs(160)));
        let s = auto(&[
            ev(1, 100, detected()),
            ev(2, 160, IncidentChange::Confirmed),
            ev(3, 300, resolved(ResolvedBy::Auto)),
        ]);
        assert_eq!(s.lifecycle, Lifecycle::Resolved);
        assert_eq!(s.resolved_at, Some(TimestampMs(300)));
        assert_eq!(s.resolved_by, Some(ResolvedBy::Auto));
        let s = auto(&[
            ev(1, 100, detected()),
            ev(2, 160, IncidentChange::Confirmed),
            ev(3, 300, resolved(ResolvedBy::Auto)),
            ev(4, 400, reopened(ResolvedBy::Auto)),
        ]);
        assert_eq!(
            s.lifecycle,
            Lifecycle::Open,
            "confirmed before: reopens as open"
        );
        assert_eq!((s.resolved_at, s.resolved_by), (None, None));

        // Resolved while still provisional reopens provisional.
        let s = auto(&[
            ev(1, 100, detected()),
            ev(2, 150, resolved(ResolvedBy::Auto)),
            ev(3, 200, reopened(ResolvedBy::Auto)),
        ]);
        assert_eq!(s.lifecycle, Lifecycle::Provisional);

        // Events that do not apply are ignored: confirm after resolve, reopen when open.
        let s = auto(&[
            ev(1, 100, detected()),
            ev(2, 150, resolved(ResolvedBy::User)),
            ev(3, 200, IncidentChange::Confirmed),
            ev(4, 210, IncidentChange::Acknowledged),
        ]);
        assert_eq!(s.lifecycle, Lifecycle::Resolved);
        assert_eq!((s.confirmed_at, s.acknowledged), (None, None));
        let s = auto(&[
            ev(1, 100, IncidentChange::Confirmed),
            ev(2, 120, reopened(ResolvedBy::User)),
        ]);
        assert_eq!(s.lifecycle, Lifecycle::Open);

        // Acknowledge is kept while open and cleared by a reopen.
        let s = auto(&[
            ev(1, 100, IncidentChange::Confirmed),
            ev_by(2, 1, 120, "user:abc", IncidentChange::Acknowledged),
        ]);
        assert_eq!(
            s.acknowledged,
            Some((PrincipalId::new("user:abc").unwrap(), RevisionClock(120)))
        );
        let s = auto(&[
            ev(1, 100, IncidentChange::Confirmed),
            ev(2, 120, IncidentChange::Acknowledged),
            ev(3, 130, resolved(ResolvedBy::User)),
            ev(4, 140, reopened(ResolvedBy::User)),
        ]);
        assert_eq!(s.acknowledged, None);

        // An update on a resolved incident is a note: progress changes, lifecycle does not.
        let note = IncidentChange::Update(Update {
            status: Progress::Monitoring,
            message: "all quiet".into(),
            impact: Some(Impact::Minor),
            monitors: Some(vec![mon(5)]),
        });
        let s = auto(&[
            ev(1, 100, IncidentChange::Confirmed),
            ev(2, 120, resolved(ResolvedBy::User)),
            ev(3, 130, note),
        ]);
        assert_eq!(s.lifecycle, Lifecycle::Resolved);
        assert_eq!(s.progress, Some(Progress::Monitoring));
        assert_eq!((s.impact, s.monitors), (Some(Impact::Minor), vec![mon(5)]));

        // The first detected event wins.
        let s = auto(&[ev(1, 120, detected()), ev(2, 130, detected())]);
        assert_eq!(s.detected_at, Some(TimestampMs(120)));
    }

    #[test]
    fn an_episode_starts_at_the_first_detection() {
        // Before any event it is the identity's own time, like detected_at.
        assert_eq!(auto(&[]).episode_started_at, Some(TimestampMs(100)));
        let s = auto(&[ev(1, 120, detected()), ev(2, 130, detected())]);
        assert_eq!(s.episode_started_at, Some(TimestampMs(120)));
        // Confirming, resolving and an ignored reopen leave it alone.
        let s = auto(&[
            ev(1, 120, detected()),
            ev(2, 150, reopened(ResolvedBy::Auto)),
            ev(3, 180, IncidentChange::Confirmed),
            ev(4, 300, resolved(ResolvedBy::Auto)),
        ]);
        assert_eq!(s.episode_started_at, Some(TimestampMs(120)));
        // Manual and maintenance incidents have no detection.
        let manual = fold(&identity(1, IncidentKind::Manual, 100), &[]);
        assert_eq!(manual.episode_started_at, None);
    }

    #[test]
    fn a_reopen_starts_a_new_episode() {
        let s = auto(&[
            ev(1, 100, detected()),
            ev(2, 150, resolved(ResolvedBy::Auto)),
            ev(3, 900, reopened(ResolvedBy::Auto)),
        ]);
        assert_eq!(s.lifecycle, Lifecycle::Provisional);
        assert_eq!(s.detected_at, Some(TimestampMs(100)));
        assert_eq!(s.episode_started_at, Some(TimestampMs(900)));
        // Every reopen that applies moves it; one that does not apply does not.
        let s = auto(&[
            ev(1, 100, detected()),
            ev(2, 150, resolved(ResolvedBy::Auto)),
            ev(3, 900, reopened(ResolvedBy::Auto)),
            ev(4, 950, reopened(ResolvedBy::User)),
            ev(5, 1000, resolved(ResolvedBy::User)),
            ev(6, 2000, reopened(ResolvedBy::User)),
        ]);
        assert_eq!(s.episode_started_at, Some(TimestampMs(2000)));
    }

    #[test]
    fn merged_is_terminal() {
        let id = identity(1, IncidentKind::Auto, 100);
        let merged = merged_event(&id, inc(2));
        let s = fold(
            &id,
            &[
                ev(1, 100, detected()),
                merged.clone(),
                ev(3, 300, IncidentChange::Confirmed),
                ev(4, 400, resolved(ResolvedBy::User)),
                ev(5, 500, reopened(ResolvedBy::User)),
                ev(
                    6,
                    600,
                    IncidentChange::Update(Update {
                        status: Progress::Identified,
                        message: "x".into(),
                        impact: None,
                        monitors: None,
                    }),
                ),
            ],
        );
        assert_eq!(s.lifecycle, Lifecycle::Merged { into: inc(2) });
        assert_eq!(s.progress, None);
        assert_eq!(s.confirmed_at, None);
        // A resolved duplicate is merged too.
        let s = fold(
            &id,
            &[
                ev(1, 100, resolved(ResolvedBy::Auto)),
                ev(2, 100, IncidentChange::Cancelled),
                merged,
            ],
        );
        assert_eq!(s.lifecycle, Lifecycle::Merged { into: inc(2) });
    }

    #[test]
    fn a_merged_duplicate_keeps_its_own_history_for_display() {
        let id = identity(1, IncidentKind::Auto, 100);
        let merged = merged_event(&id, inc(2));
        // The merge sorts right after the opening, before the duplicate's own confirmation.
        let events = [
            ev(1, 100, detected()),
            merged.clone(),
            ev(3, 300, IncidentChange::Confirmed),
            ev_by(4, 1, 400, "user:abc", IncidentChange::Acknowledged),
        ];
        let own = fold_unmerged(&id, &events);
        assert_eq!(own.lifecycle, Lifecycle::Open);
        assert_eq!(own.confirmed_at, Some(TimestampMs(300)));
        let shown = fold_for_display(&id, &events);
        assert_eq!(shown.lifecycle, Lifecycle::Merged { into: inc(2) });
        assert_eq!(
            shown,
            IncidentState {
                lifecycle: Lifecycle::Merged { into: inc(2) },
                ..own
            }
        );
        // Resolved on its side: shown as merged, with its resolve.
        let resolved_too = [
            events.to_vec(),
            vec![ev(5, 500, resolved(ResolvedBy::Auto))],
        ]
        .concat();
        let shown = fold_for_display(&id, &resolved_too);
        assert_eq!(shown.lifecycle, Lifecycle::Merged { into: inc(2) });
        assert_eq!(shown.resolved_at, Some(TimestampMs(500)));
        // An incident that is not merged shows its fold.
        let plain = [
            ev(1, 100, detected()),
            ev(3, 300, IncidentChange::Confirmed),
        ];
        assert_eq!(fold_for_display(&id, &plain), fold(&id, &plain));
        assert_eq!(fold_unmerged(&id, &plain), fold(&id, &plain));
    }

    #[test]
    fn a_resolve_sorting_before_the_merge_does_not_lose_it() {
        let id = identity(1, IncidentKind::Auto, 100);
        let merged = merged_event(&id, inc(2));
        // Same clock as the merge, smaller event id: applies first.
        let early = ev(0, merged.clock.0, resolved(ResolvedBy::User));
        let later_reopen = ev(9, 900, reopened(ResolvedBy::User));
        let s = fold(&id, &[early, merged, later_reopen]);
        assert_eq!(s.lifecycle, Lifecycle::Merged { into: inc(2) });
    }

    #[test]
    fn next_clock_is_floored_after_the_merge_slot() {
        let id = identity(1, IncidentKind::Auto, 1000);
        assert_eq!(
            next_incident_clock(&id, &[], TimestampMs(5)).unwrap(),
            RevisionClock(1002)
        );
        let old = [ev(1, 10, detected())];
        assert_eq!(
            next_incident_clock(&id, &old, TimestampMs(20)).unwrap(),
            RevisionClock(1002)
        );
        assert_eq!(
            next_incident_clock(&id, &old, TimestampMs(5000)).unwrap(),
            RevisionClock(5000)
        );
        let newer = [ev(1, 7000, detected())];
        assert_eq!(
            next_incident_clock(&id, &newer, TimestampMs(5000)).unwrap(),
            RevisionClock(7001)
        );
    }

    #[test]
    fn user_resolve_versus_auto_reopen_is_settled_by_clock_order() {
        let base = [ev(1, 100, IncidentChange::Confirmed)];
        let user = ev(2, 500, resolved(ResolvedBy::User));
        let auto_reopen = ev(3, 400, reopened(ResolvedBy::Auto));
        // Reopen at 400 is ignored (still open), the later user resolve closes it.
        let s = auto(&[base[0].clone(), user.clone(), auto_reopen]);
        assert_eq!(
            (s.lifecycle, s.resolved_by),
            (Lifecycle::Resolved, Some(ResolvedBy::User))
        );
        // Auto reopen after the user resolve wins.
        let later = ev(3, 600, reopened(ResolvedBy::Auto));
        let s = auto(&[later, user.clone(), base[0].clone()]);
        assert_eq!(s.lifecycle, Lifecycle::Open);
        // Same clock: the larger event id applies last.
        let a = ev(10, 700, resolved(ResolvedBy::User));
        let b = ev(11, 700, reopened(ResolvedBy::Auto));
        assert_eq!(
            auto(&[base[0].clone(), user.clone(), a.clone(), b.clone()]).lifecycle,
            Lifecycle::Open
        );
        let a = ev(12, 700, resolved(ResolvedBy::User));
        assert_eq!(
            auto(&[base[0].clone(), user, b, a]).lifecycle,
            Lifecycle::Resolved
        );
    }

    #[test]
    fn manual_incidents_open_without_confirmation() {
        let id = identity(1, IncidentKind::Manual, 100);
        let s = fold(&id, &[]);
        assert_eq!((s.lifecycle, s.title.as_str()), (Lifecycle::Open, ""));
        let opened = IncidentChange::Opened(Opened {
            title: "Checkout slow".into(),
            impact: Impact::Major,
            monitors: vec![mon(1), mon(2)],
            message: None,
        });
        let s = fold(
            &id,
            &[
                ev(1, 100, opened),
                ev(2, 120, resolved(ResolvedBy::User)),
                ev(3, 130, reopened(ResolvedBy::User)),
            ],
        );
        assert_eq!(s.title, "Checkout slow");
        assert_eq!(s.impact, Some(Impact::Major));
        assert_eq!(s.monitors, vec![mon(1), mon(2)]);
        assert_eq!(s.progress, Some(Progress::Investigating));
        assert_eq!(
            s.lifecycle,
            Lifecycle::Open,
            "manual reopens open, never provisional"
        );
        // Detection events belong to automatic incidents only.
        let s = fold(&id, &[ev(1, 100, detected())]);
        assert_eq!(s.detected_at, None);
    }

    #[test]
    fn maintenance_phases_and_cancel() {
        let id = identity(1, IncidentKind::Maintenance, 100);
        let scheduled = |title: &str, starts: i64, ends: i64| {
            IncidentChange::Scheduled(Scheduled {
                title: title.into(),
                monitors: vec![mon(1)],
                starts_at_ms: starts,
                ends_at_ms: ends,
                message: None,
            })
        };
        let s = fold(&id, &[]);
        assert_eq!(maintenance_phase(&s, TimestampMs(0)), None);

        let s = fold(&id, &[ev(1, 100, scheduled("Upgrade", 1000, 2000))]);
        assert_eq!(s.title, "Upgrade");
        assert_eq!(s.monitors, vec![mon(1)]);
        let phase = |t| maintenance_phase(&s, TimestampMs(t));
        assert_eq!(phase(999), Some(MaintenancePhase::Scheduled));
        assert_eq!(phase(1000), Some(MaintenancePhase::InProgress));
        assert_eq!(phase(1999), Some(MaintenancePhase::InProgress));
        assert_eq!(phase(2000), Some(MaintenancePhase::Completed));

        // A later schedule moves the window.
        let s2 = fold(
            &id,
            &[
                ev(1, 100, scheduled("Upgrade", 1000, 2000)),
                ev(2, 200, scheduled("Upgrade 2", 5000, 6000)),
            ],
        );
        assert_eq!(s2.title, "Upgrade 2");
        assert_eq!(
            maintenance_phase(&s2, TimestampMs(2500)),
            Some(MaintenancePhase::Scheduled)
        );

        // Cancel beats every phase, and a cancel on a non-maintenance incident does nothing.
        let s3 = fold(
            &id,
            &[
                ev(1, 100, scheduled("Upgrade", 1000, 2000)),
                ev(2, 150, IncidentChange::Cancelled),
            ],
        );
        assert!(s3.cancelled);
        assert_eq!(
            maintenance_phase(&s3, TimestampMs(1500)),
            Some(MaintenancePhase::Cancelled)
        );
        assert!(
            !fold(
                &identity(1, IncidentKind::Manual, 1),
                &[ev(1, 2, IncidentChange::Cancelled)]
            )
            .cancelled
        );
    }

    #[test]
    fn maintenance_ends_by_the_clock() {
        let id = identity(1, IncidentKind::Maintenance, 100);
        let scheduled = IncidentChange::Scheduled(Scheduled {
            title: "Upgrade".into(),
            monitors: vec![mon(1)],
            starts_at_ms: 1000,
            ends_at_ms: 2000,
            message: None,
        });
        let at = |s: &IncidentState, t| {
            effective_lifecycle(s, IncidentKind::Maintenance, TimestampMs(t))
        };
        let s = fold(&id, &[ev(1, 100, scheduled.clone())]);
        // Not yet scheduled: open. Before and during the window: open, no resolution time.
        let empty = fold(&id, &[]);
        assert_eq!(at(&empty, 5000), (Lifecycle::Open, None));
        assert_eq!(at(&s, 999), (Lifecycle::Open, None));
        assert_eq!(at(&s, 1999), (Lifecycle::Open, None));
        // Completed: resolved at the end of the window.
        assert_eq!(at(&s, 2000), (Lifecycle::Resolved, Some(TimestampMs(2000))));
        // Cancelled: resolved when the cancel was written, whatever the phase.
        let c = fold(
            &id,
            &[ev(1, 100, scheduled), ev(2, 150, IncidentChange::Cancelled)],
        );
        assert_eq!(c.cancelled_at, Some(TimestampMs(150)));
        assert_eq!(at(&c, 0), (Lifecycle::Resolved, Some(TimestampMs(150))));
        // The stored fold never changes with time.
        assert_eq!(s.lifecycle, Lifecycle::Open);
        // Other kinds keep their stored lifecycle.
        let auto_state = fold(&identity(2, IncidentKind::Auto, 1), &[]);
        assert_eq!(
            effective_lifecycle(&auto_state, IncidentKind::Auto, TimestampMs(i64::MAX)),
            (Lifecycle::Provisional, None)
        );
    }

    #[test]
    fn other_incidents_events_are_ignored() {
        let s = auto(&[ev_by(1, 2, 100, "system", IncidentChange::Confirmed)]);
        assert_eq!(s.lifecycle, Lifecycle::Provisional);
    }

    #[test]
    fn merged_event_is_deterministic_and_well_formed() {
        let id = identity(1, IncidentKind::Auto, 1000);
        let a = merged_event(&id, inc(2));
        assert_eq!(a, merged_event(&id, inc(2)));
        assert_ne!(a.event_id, merged_event(&id, inc(3)).event_id);
        assert_ne!(
            merged_event_id(inc(1), inc(2)),
            merged_event_id(inc(2), inc(1))
        );
        assert_eq!(a.event_id.as_uuid().get_version_num(), 8);
        assert_eq!(a.clock, RevisionClock(1001));
        assert_eq!(a.author.principal, PrincipalId::system());
        assert_eq!(a.author.node_id, node(7));
        assert_eq!(
            IncidentChange::parse(a.change.kind(), &a.change.value()).unwrap(),
            a.change
        );
    }

    #[test]
    fn canonical_picks_the_earliest_unresolved_auto_incident() {
        let pair = |n: u128, kind, opened, events: &[IncidentEvent]| {
            let id = identity(n, kind, opened);
            let state = fold(&id, events);
            (id, state)
        };
        assert_eq!(canonical(&[]), None);
        let resolved_early = pair(
            1,
            IncidentKind::Auto,
            10,
            &[ev_by(1, 1, 11, "system", resolved(ResolvedBy::Auto))],
        );
        let manual = pair(2, IncidentKind::Manual, 20, &[]);
        assert_eq!(canonical(&[resolved_early.clone(), manual.clone()]), None);
        let late = pair(4, IncidentKind::Auto, 50, &[]);
        let tie_hi = pair(6, IncidentKind::Auto, 30, &[]);
        let tie_lo = pair(5, IncidentKind::Auto, 30, &[]);
        let merged = {
            let id = identity(3, IncidentKind::Auto, 5);
            let s = fold(&id, &[merged_event(&id, inc(5))]);
            (id, s)
        };
        assert_eq!(
            canonical(&[resolved_early, manual, late, tie_hi, tie_lo, merged]),
            Some(inc(5))
        );
    }

    #[test]
    fn the_latest_message_is_that_of_the_newest_opened_update_or_scheduled_event() {
        let update = |message: &str| {
            IncidentChange::Update(Update {
                status: Progress::Identified,
                message: message.into(),
                impact: None,
                monitors: None,
            })
        };
        let opened = |message: Option<&str>| {
            IncidentChange::Opened(Opened {
                title: "Slow".into(),
                impact: Impact::Minor,
                monitors: vec![mon(1)],
                message: message.map(str::to_string),
            })
        };
        let scheduled = |message: Option<&str>| {
            IncidentChange::Scheduled(Scheduled {
                title: "Upgrade".into(),
                monitors: vec![mon(1)],
                starts_at_ms: 1000,
                ends_at_ms: 2000,
                message: message.map(str::to_string),
            })
        };
        assert_eq!(latest_message(&[]), None);
        assert_eq!(latest_message(&[ev(1, 100, opened(None))]), None);
        // Fold order is (clock, event id), whatever order the events come in.
        let events = [
            ev(3, 300, update("second")),
            ev(1, 100, opened(Some("first"))),
            ev(4, 300, resolved(ResolvedBy::User)),
            ev(2, 300, update("earlier id")),
            ev(5, 400, IncidentChange::Acknowledged),
        ];
        assert_eq!(latest_message(&events), Some("second"));
        // A resolve's note does not count.
        let noted = [
            ev(1, 100, opened(Some("first"))),
            ev(
                2,
                200,
                IncidentChange::Resolved(Resolution {
                    by: ResolvedBy::User,
                    message: Some("fixed".into()),
                }),
            ),
        ];
        assert_eq!(latest_message(&noted), Some("first"));
        // A new window replaces the message with its own, even none.
        let windows = [
            ev(1, 100, scheduled(Some("Postgres 18"))),
            ev(2, 200, scheduled(None)),
        ];
        assert_eq!(latest_message(&windows), None);
        assert_eq!(latest_message(&windows[..1]), Some("Postgres 18"));
    }
}
