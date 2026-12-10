//! Uptime bars from the replicated incident history (design D11), so every node holding the
//! same rows computes the same bars for the same `as_of`.
//!
//! A monitor's downtime is the union of
//! - the confirmed episodes of its automatic incidents that were not merged: an episode
//!   starts at the detection or a reopen, counts when a confirmation falls inside it or when
//!   it is the reopen of an incident confirmed before, and ends at the resolution (or at
//!   `as_of` while open);
//! - the time its manual incidents (not merged) are open while their impact is major or
//!   critical and they name the monitor.
//!
//! The in-progress time of maintenance windows covering the monitor (not cancelled before
//! they start; cut short by a cancel) is removed from the downtime and from the observed
//! time alike. Every event is taken in fold order, `(clock, event id)`, at its clock, as the
//! fold does, whatever order the input is in.

use crate::ids::MonitorId;
use crate::incident::{
    Impact, IncidentChange, IncidentDetail, IncidentEvent, IncidentKind, Lifecycle,
};
use crate::time::TimestampMs;
use serde::{Serialize, Serializer};
use std::collections::BTreeMap;

pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// A day below this share (thousandths of a percent) is a major outage.
const MAJOR_BELOW: u32 = 99_000;

/// A share of the observed time in thousandths of a percent (`0..=100_000`), rounded down. The
/// JSON shows it as a percentage with at most three decimals (`99.998`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Percent(u32);

impl Percent {
    pub const fn from_milli(milli: u32) -> Percent {
        Percent(milli)
    }

    /// Thousandths of a percent.
    pub const fn milli(self) -> u32 {
        self.0
    }

    /// `up` of `observed` milliseconds, computed in integer parts per million and rounded
    /// down to three decimals of a percent; `None` when nothing was observed.
    pub fn of(up: i64, observed: i64) -> Option<Percent> {
        if observed <= 0 {
            return None;
        }
        let up = up.clamp(0, observed);
        let ppm = i128::from(up) * 1_000_000 / i128::from(observed);
        Some(Percent(u32::try_from(ppm / 10).unwrap_or(100_000)))
    }
}

impl Serialize for Percent {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(f64::from(self.0) / 1000.0)
    }
}

/// How a day's bar looks (design D11), checked in this order: the monitor did not exist yet;
/// below 99 %; any downtime; an incident touched the day without downtime; only maintenance;
/// otherwise operational.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DayLevel {
    NoData,
    Operational,
    Degraded,
    Maintenance,
    PartialOutage,
    MajorOutage,
}

/// One UTC day of a component's bar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UptimeDay {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// `None` (`null`) when nothing was observed: before the monitor, or all maintenance.
    pub percent: Option<Percent>,
    /// Downtime that day, outside maintenance, in whole seconds (rounded down).
    pub downtime_secs: u64,
    pub level: DayLevel,
}

/// A component's uptime over the page's days, oldest first, ending today (the day of `as_of`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UptimeSummary {
    /// Over the whole window, computed the same way as a day's.
    pub percent: Option<Percent>,
    pub days: Vec<UptimeDay>,
}

/// `[start, end)` in milliseconds.
type Span = (i64, i64);

/// Sorted, disjoint, non-empty spans covering what `spans` covers.
fn union(mut spans: Vec<Span>) -> Vec<Span> {
    spans.retain(|(a, b)| a < b);
    spans.sort_unstable();
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// `spans` minus `minus`, both unions.
fn subtract(spans: &[Span], minus: &[Span]) -> Vec<Span> {
    let mut out = Vec::new();
    for &(a, b) in spans {
        let mut from = a;
        for &(c, d) in minus {
            if d <= from || c >= b {
                continue;
            }
            if c > from {
                out.push((from, c));
            }
            from = from.max(d);
        }
        if from < b {
            out.push((from, b));
        }
    }
    out
}

/// How much of `range` a union covers.
fn overlap(spans: &[Span], range: Span) -> i64 {
    spans
        .iter()
        .map(|&(a, b)| (b.min(range.1) - a.max(range.0)).max(0))
        .sum()
}

fn merged(d: &IncidentDetail) -> bool {
    matches!(d.state.lifecycle, Lifecycle::Merged { .. })
}

/// The incident's own events in fold order.
fn in_fold_order(d: &IncidentDetail) -> Vec<&IncidentEvent> {
    let mut events: Vec<&IncidentEvent> = d
        .events
        .iter()
        .filter(|e| e.incident_id == d.identity.incident_id)
        .collect();
    events.sort_by_key(|e| (e.clock, e.event_id));
    events
}

/// An automatic incident's counted episodes, cut at `as_of`. The walk follows the fold: a
/// confirmation applies while provisional, a resolution while open or provisional, a reopen
/// while resolved, and a reopen is provisional only when the incident never confirmed.
fn auto_episodes(d: &IncidentDetail, as_of: i64) -> Vec<Span> {
    let mut out = Vec::new();
    let (mut open, mut counted, mut confirmed) = (true, false, false);
    let mut start = d.identity.opened_at.0;
    let mut seen_detected = false;
    for e in in_fold_order(d) {
        let at = e.clock.0;
        match &e.change {
            IncidentChange::Detected(_) if !seen_detected => {
                seen_detected = true;
                if open {
                    start = at;
                }
            }
            IncidentChange::Confirmed if open && !confirmed => {
                confirmed = true;
                counted = true;
            }
            IncidentChange::Resolved(_) if open => {
                if counted {
                    out.push((start, at));
                }
                (open, counted) = (false, false);
            }
            IncidentChange::Reopened(_) if !open => {
                (open, counted, start) = (true, confirmed, at);
            }
            IncidentChange::Merged(_) => {
                if open && counted {
                    out.push((start, at));
                }
                (open, counted) = (false, false);
                break;
            }
            _ => {}
        }
    }
    if open && counted {
        out.push((start, as_of));
    }
    out.into_iter()
        .map(|(a, b)| (a, b.min(as_of)))
        .filter(|(a, b)| a < b)
        .collect()
}

/// A stretch of a manual incident's open time, with the impact and monitors in force.
struct Segment {
    span: Span,
    impact: Option<Impact>,
    monitors: Vec<MonitorId>,
}

/// A manual incident's open time, cut where its impact or monitors change, and at `as_of`.
fn manual_segments(d: &IncidentDetail, as_of: i64) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut open = true;
    let mut start = d.identity.opened_at.0;
    let mut impact: Option<Impact> = None;
    let mut monitors: Vec<MonitorId> = Vec::new();
    let close = |out: &mut Vec<Segment>,
                 open: bool,
                 start: i64,
                 at: i64,
                 impact,
                 monitors: &Vec<MonitorId>| {
        let end = at.min(as_of);
        if open && start < end {
            out.push(Segment {
                span: (start, end),
                impact,
                monitors: monitors.clone(),
            });
        }
    };
    for e in in_fold_order(d) {
        let at = e.clock.0;
        match &e.change {
            IncidentChange::Opened(o) => {
                close(&mut out, open, start, at, impact, &monitors);
                impact = Some(o.impact);
                monitors.clone_from(&o.monitors);
                start = at;
            }
            IncidentChange::Update(u) => {
                close(&mut out, open, start, at, impact, &monitors);
                if let Some(i) = u.impact {
                    impact = Some(i);
                }
                if let Some(m) = &u.monitors {
                    monitors.clone_from(m);
                }
                start = at;
            }
            IncidentChange::Resolved(_) if open => {
                close(&mut out, open, start, at, impact, &monitors);
                open = false;
            }
            IncidentChange::Reopened(_) if !open => {
                open = true;
                start = at;
            }
            IncidentChange::Merged(_) => {
                close(&mut out, open, start, at, impact, &monitors);
                open = false;
                break;
            }
            _ => {}
        }
    }
    close(&mut out, open, start, as_of, impact, &monitors);
    out
}

/// A maintenance window's in-progress time: its window, ended early by a cancel; nothing when
/// it was cancelled before it started.
fn maintenance_span(d: &IncidentDetail) -> Option<Span> {
    let w = d.state.window?;
    let end = match (d.state.cancelled, d.state.cancelled_at) {
        (false, _) => w.ends_at.0,
        (true, Some(c)) => c.0.min(w.ends_at.0),
        (true, None) => return None,
    };
    (w.starts_at.0 < end).then_some((w.starts_at.0, end))
}

/// The UTC date of `ms`, `YYYY-MM-DD`.
fn date_of(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.strftime("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| ms.to_string())
}

/// A component's uptime: `days` UTC days ending with the day of `as_of`. `incidents` are the
/// automatic and manual incidents, `maintenance` the maintenance windows; those that do not
/// concern `monitor` are ignored. `created_at` is the monitor's creation (`None` when it is not
/// known: every day is `no_data`); a day ending before it, and today when it is not before
/// `as_of`, are `no_data`.
pub fn component(
    monitor: MonitorId,
    days: u16,
    incidents: &[&IncidentDetail],
    maintenance: &[&IncidentDetail],
    created_at: Option<TimestampMs>,
    as_of: TimestampMs,
) -> UptimeSummary {
    let as_of = as_of.0;
    let mut down = Vec::new();
    let mut touched = Vec::new();
    for d in incidents.iter().filter(|d| !merged(d)) {
        match d.identity.kind {
            IncidentKind::Auto if d.identity.monitor_id == Some(monitor) => {
                let episodes = auto_episodes(d, as_of);
                touched.extend_from_slice(&episodes);
                down.extend(episodes);
            }
            IncidentKind::Manual => {
                for s in manual_segments(d, as_of) {
                    if s.monitors.contains(&monitor) {
                        touched.push(s.span);
                        if matches!(s.impact, Some(Impact::Major | Impact::Critical)) {
                            down.push(s.span);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let windows = union(
        maintenance
            .iter()
            .filter(|d| {
                d.identity.kind == IncidentKind::Maintenance
                    && !merged(d)
                    && d.state.monitors.contains(&monitor)
            })
            .filter_map(|d| maintenance_span(d))
            .collect(),
    );
    let down = subtract(&union(down), &windows);
    let touched = union(touched);
    let today = as_of.div_euclid(DAY_MS);
    let first = today - i64::from(days) + 1;
    let (mut observed_all, mut down_all) = (0i64, 0i64);
    let mut out = Vec::with_capacity(usize::from(days));
    for day in first..=today {
        let (start, end) = (day * DAY_MS, (day + 1) * DAY_MS);
        let date = date_of(start);
        // Not yet in existence: created after the day, or after `as_of` on today's.
        let Some(created) = created_at.map(|c| c.0).filter(|c| *c < end.min(as_of)) else {
            out.push(UptimeDay {
                date,
                percent: None,
                downtime_secs: 0,
                level: DayLevel::NoData,
            });
            continue;
        };
        let range = (start.max(created), end.min(as_of));
        let in_maintenance = overlap(&windows, range);
        let observed = (range.1 - range.0).max(0) - in_maintenance;
        let downtime = overlap(&down, range);
        let percent = Percent::of(observed - downtime, observed);
        let level = if percent.is_some_and(|p| p.0 < MAJOR_BELOW) {
            DayLevel::MajorOutage
        } else if downtime > 0 {
            DayLevel::PartialOutage
        } else if overlap(&touched, range) > 0 {
            DayLevel::Degraded
        } else if in_maintenance > 0 {
            DayLevel::Maintenance
        } else {
            DayLevel::Operational
        };
        observed_all += observed;
        down_all += downtime;
        out.push(UptimeDay {
            date,
            percent,
            downtime_secs: u64::try_from(downtime / 1000).unwrap_or(0),
            level,
        });
    }
    UptimeSummary {
        percent: Percent::of(observed_all - down_all, observed_all),
        days: out,
    }
}

/// What concerns one monitor: the automatic and manual incidents that name it (at any point
/// of their history), and the maintenance windows that cover it.
#[derive(Default)]
struct Concerning<'a> {
    incidents: Vec<&'a IncidentDetail>,
    maintenance: Vec<&'a IncidentDetail>,
}

/// Incidents indexed by the monitors they concern, so a page's components each scan only
/// their own. Merged incidents are left out.
pub struct UptimeIndex<'a> {
    by_monitor: BTreeMap<MonitorId, Concerning<'a>>,
}

impl<'a> UptimeIndex<'a> {
    pub fn new(incidents: &'a [IncidentDetail]) -> UptimeIndex<'a> {
        let mut by_monitor: BTreeMap<MonitorId, Concerning<'a>> = BTreeMap::new();
        for d in incidents.iter().filter(|d| !merged(d)) {
            match d.identity.kind {
                IncidentKind::Auto => {
                    if let Some(m) = d.identity.monitor_id {
                        by_monitor.entry(m).or_default().incidents.push(d);
                    }
                }
                IncidentKind::Manual => {
                    let mut named: Vec<MonitorId> = d.state.monitors.clone();
                    for e in &d.events {
                        match &e.change {
                            IncidentChange::Opened(o) => named.extend_from_slice(&o.monitors),
                            IncidentChange::Update(u) => {
                                named.extend(u.monitors.iter().flatten().copied());
                            }
                            _ => {}
                        }
                    }
                    named.sort_unstable();
                    named.dedup();
                    for m in named {
                        by_monitor.entry(m).or_default().incidents.push(d);
                    }
                }
                IncidentKind::Maintenance => {
                    for m in &d.state.monitors {
                        by_monitor.entry(*m).or_default().maintenance.push(d);
                    }
                }
            }
        }
        UptimeIndex { by_monitor }
    }

    /// [`component`] over the incidents that concern `monitor`.
    pub fn component(
        &self,
        monitor: MonitorId,
        days: u16,
        created_at: Option<TimestampMs>,
        as_of: TimestampMs,
    ) -> UptimeSummary {
        let none = Concerning::default();
        let c = self.by_monitor.get(&monitor).unwrap_or(&none);
        component(
            monitor,
            days,
            &c.incidents,
            &c.maintenance,
            created_at,
            as_of,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incident::{Impact, IncidentDetail};
    use crate::status::fixtures::{
        DAY, HOUR, MINUTE, T0, auto, incident_id, maintenance, manual, monitor,
    };
    use crate::time::TimestampMs;
    use proptest::prelude::*;

    fn run(
        m: crate::ids::MonitorId,
        days: u16,
        incidents: &[IncidentDetail],
        created: Option<i64>,
        as_of: i64,
    ) -> UptimeSummary {
        let index = UptimeIndex::new(incidents);
        index.component(m, days, created.map(TimestampMs), TimestampMs(as_of))
    }

    fn day(u: &UptimeSummary, i: usize) -> (Option<u32>, u64, DayLevel) {
        let d = &u.days[i];
        (d.percent.map(Percent::milli), d.downtime_secs, d.level)
    }

    #[test]
    fn confirmed_episodes_count_and_provisional_do_not() {
        let m = monitor(1);
        let incidents = [
            // Confirmed: the whole episode counts, from its detection.
            auto(1, m, T0 + HOUR)
                .confirmed(T0 + HOUR + MINUTE)
                .resolved(T0 + 2 * HOUR)
                .detail(),
            // Never confirmed: a blip.
            auto(2, m, T0 + 3 * HOUR)
                .resolved(T0 + 3 * HOUR + 30_000)
                .detail(),
            // A provisional episode, then a reopened one that is confirmed: only the second.
            auto(3, m, T0 + 4 * HOUR)
                .resolved(T0 + 4 * HOUR + 30_000)
                .reopened(T0 + 5 * HOUR)
                .confirmed(T0 + 5 * HOUR + MINUTE)
                .resolved(T0 + 6 * HOUR)
                .detail(),
            // Never confirmed, reopened and resolved again: still a blip.
            auto(6, m, T0 + 10 * HOUR)
                .resolved(T0 + 10 * HOUR + 30_000)
                .reopened(T0 + 10 * HOUR + MINUTE)
                .resolved(T0 + 10 * HOUR + 2 * MINUTE)
                .detail(),
            // Merged into another: its canonical incident carries the outage.
            auto(4, m, T0 + 7 * HOUR)
                .confirmed(T0 + 7 * HOUR + MINUTE)
                .merged_into(incident_id(1))
                .detail(),
            // Another monitor's outage.
            auto(5, monitor(2), T0 + 8 * HOUR)
                .confirmed(T0 + 8 * HOUR + MINUTE)
                .resolved(T0 + 9 * HOUR)
                .detail(),
        ];
        let u = run(m, 3, &incidents, Some(T0 - 10 * DAY), T0 + 12 * HOUR);
        assert_eq!(u.days.len(), 3);
        assert_eq!(
            u.days.iter().map(|d| d.date.as_str()).collect::<Vec<_>>(),
            ["2027-01-13", "2027-01-14", "2027-01-15"],
            "oldest first, ending today"
        );
        assert_eq!(day(&u, 0), (Some(100_000), 0, DayLevel::Operational));
        assert_eq!(day(&u, 1), (Some(100_000), 0, DayLevel::Operational));
        // Two hours down of twelve observed: 83.333 %.
        assert_eq!(day(&u, 2), (Some(83_333), 2 * 3600, DayLevel::MajorOutage));
        // The window: 2 h of 60 h.
        assert_eq!(u.percent.map(Percent::milli), Some(96_666));
    }

    #[test]
    fn reopened_episodes_and_outages_spanning_midnight() {
        let m = monitor(1);
        let incidents = [
            // From 23:50 yesterday to 01:00 today, then reopened (no new confirmation needed:
            // it was confirmed) for half an hour.
            auto(1, m, T0 - 10 * MINUTE)
                .confirmed(T0 - 9 * MINUTE)
                .resolved(T0 + HOUR)
                .reopened(T0 + 2 * HOUR)
                .resolved(T0 + 2 * HOUR + 30 * MINUTE)
                .detail(),
            // Still open: counts until `as_of`.
            auto(2, m, T0 + 10 * HOUR)
                .confirmed(T0 + 10 * HOUR + MINUTE)
                .detail(),
        ];
        let u = run(m, 2, &incidents, Some(T0 - 10 * DAY), T0 + 11 * HOUR);
        assert_eq!(u.days[0].downtime_secs, 600, "yesterday: 23:50 to midnight");
        assert_eq!(
            u.days[1].downtime_secs,
            3600 + 1800 + 3600,
            "today: to 01:00, the reopened half hour, and the open outage to as_of"
        );
        assert_eq!(u.days[0].level, DayLevel::PartialOutage);
        assert_eq!(u.days[1].level, DayLevel::MajorOutage);
    }

    #[test]
    fn manual_major_and_critical_count_and_minor_marks_degraded() {
        let (m, other) = (monitor(1), monitor(2));
        let d = |n: i64| T0 - n * DAY;
        let incidents = [
            manual(1, d(3) + HOUR, "Major", Impact::Major, &[m])
                .resolved_saying(d(3) + HOUR + 10 * MINUTE, "fixed")
                .detail(),
            manual(2, d(2) + HOUR, "Critical", Impact::Critical, &[m, other])
                .resolved_saying(d(2) + HOUR + 10 * MINUTE, "fixed")
                .detail(),
            manual(3, d(1) + HOUR, "Minor", Impact::Minor, &[m])
                .resolved_saying(d(1) + 5 * HOUR, "fixed")
                .detail(),
            // Minor, then major: only the time at major counts.
            manual(4, T0 + HOUR, "Escalated", Impact::Minor, &[m])
                .impact(T0 + 2 * HOUR, Impact::Major)
                .resolved_saying(T0 + 2 * HOUR + 5 * MINUTE, "fixed")
                .detail(),
            // About another monitor until it is moved onto this one.
            manual(5, T0 + 3 * HOUR, "Moved", Impact::Major, &[other])
                .monitors(T0 + 3 * HOUR + 50 * MINUTE, &[m])
                .resolved_saying(T0 + 4 * HOUR, "fixed")
                .detail(),
        ];
        let u = run(m, 4, &incidents, Some(T0 - 10 * DAY), T0 + 12 * HOUR);
        assert_eq!(day(&u, 0), (Some(99_305), 600, DayLevel::PartialOutage));
        assert_eq!(day(&u, 1), (Some(99_305), 600, DayLevel::PartialOutage));
        assert_eq!(day(&u, 2), (Some(100_000), 0, DayLevel::Degraded));
        assert_eq!(u.days[3].downtime_secs, 300 + 600);
        // The other monitor saw the critical one and the first 50 minutes of the moved one.
        let o = run(other, 4, &incidents, Some(T0 - 10 * DAY), T0 + 12 * HOUR);
        assert_eq!(o.days[1].downtime_secs, 600);
        assert_eq!(o.days[3].downtime_secs, 50 * 60);
    }

    #[test]
    fn maintenance_is_excluded_from_both_sides() {
        let (m, other) = (monitor(1), monitor(2));
        let d = |n: i64| T0 - n * DAY;
        let incidents = [
            // A whole day of maintenance: nothing observed.
            maintenance(1, d(4), "All day", &[m], d(3), d(2)).detail(),
            // Cancelled before it started: removes nothing. Cancelled while in progress:
            // ends at the cancel.
            maintenance(2, d(4), "Called off", &[m], d(2) + HOUR, d(2) + 2 * HOUR)
                .cancelled(d(2) + 30 * MINUTE)
                .detail(),
            maintenance(3, d(4), "Cut short", &[m], d(2) + 5 * HOUR, d(2) + 8 * HOUR)
                .cancelled(d(2) + 6 * HOUR)
                .detail(),
            // Two hours down, one of them inside a window.
            auto(4, m, d(1) + HOUR)
                .confirmed(d(1) + HOUR + MINUTE)
                .resolved(d(1) + 3 * HOUR)
                .detail(),
            maintenance(5, d(4), "Upgrade", &[m], d(1) + 2 * HOUR, d(1) + 4 * HOUR).detail(),
            // Only maintenance today; another monitor's window does not count.
            maintenance(6, d(4), "Patch", &[m], T0 + HOUR, T0 + 2 * HOUR).detail(),
            maintenance(7, d(4), "Theirs", &[other], T0 + 3 * HOUR, T0 + 4 * HOUR).detail(),
        ];
        let u = run(m, 4, &incidents, Some(T0 - 10 * DAY), T0 + 12 * HOUR);
        assert_eq!(
            day(&u, 0),
            (None, 0, DayLevel::Maintenance),
            "nothing observed"
        );
        assert_eq!(day(&u, 1), (Some(100_000), 0, DayLevel::Maintenance));
        // 21 h up of 22 h observed.
        assert_eq!(day(&u, 2), (Some(95_454), 3600, DayLevel::MajorOutage));
        assert_eq!(day(&u, 3), (Some(100_000), 0, DayLevel::Maintenance));
        // Observed: 0 + 23 h + 22 h + 11 h; down 1 h.
        assert_eq!(u.percent.map(Percent::milli), Some(98_214));
    }

    #[test]
    fn days_before_the_monitor_are_no_data() {
        let m = monitor(1);
        let incidents = [auto(1, m, T0 - 3 * DAY)
            .confirmed(T0 - 3 * DAY + MINUTE)
            .resolved(T0 - 3 * DAY + HOUR)
            .detail()];
        let u = run(m, 3, &incidents, Some(T0 - DAY + 6 * HOUR), T0 + 12 * HOUR);
        assert_eq!(day(&u, 0), (None, 0, DayLevel::NoData));
        assert_eq!(day(&u, 1), (Some(100_000), 0, DayLevel::Operational));
        assert_eq!(u.percent.map(Percent::milli), Some(100_000));
        // An unknown creation time (the lookup failed): no data at all.
        let u = run(m, 3, &incidents, None, T0 + 12 * HOUR);
        assert!(
            u.days
                .iter()
                .all(|d| d.level == DayLevel::NoData && d.percent.is_none())
        );
        assert_eq!(u.percent, None);
        // Created today, after an outage: the outage is before the monitor and the bar starts
        // at its creation.
        let u = run(m, 1, &incidents, Some(T0 + 6 * HOUR), T0 + 12 * HOUR);
        assert_eq!(day(&u, 0), (Some(100_000), 0, DayLevel::Operational));
        // Created today but after `as_of` (or exactly at it): it did not exist yet.
        for created in [T0 + 13 * HOUR, T0 + 12 * HOUR] {
            let u = run(m, 2, &incidents, Some(created), T0 + 12 * HOUR);
            assert_eq!(
                day(&u, 1),
                (None, 0, DayLevel::NoData),
                "created at {created}"
            );
            assert_eq!(day(&u, 0), (None, 0, DayLevel::NoData));
            assert_eq!(u.percent, None);
        }
    }

    #[test]
    fn percent_rounds_down_to_three_decimals() {
        let m = monitor(1);
        let outage = |secs: i64| {
            [auto(1, m, T0 - DAY)
                .confirmed(T0 - DAY)
                .resolved(T0 - DAY + secs * 1000)
                .detail()]
        };
        // 86 399 of 86 400 seconds: 99.99884 %, shown as 99.998, never rounded up.
        let u = run(m, 2, &outage(1), Some(T0 - 10 * DAY), T0);
        assert_eq!(day(&u, 0), (Some(99_998), 1, DayLevel::PartialOutage));
        assert_eq!(serde_json::to_string(&u.days[0].percent).unwrap(), "99.998");
        assert_eq!(
            serde_json::to_string(&Some(Percent::from_milli(100_000))).unwrap(),
            "100.0"
        );
        // Exactly 99 % is not below 99 %; one second more is.
        let u = run(m, 2, &outage(864), Some(T0 - 10 * DAY), T0);
        assert_eq!(day(&u, 0), (Some(99_000), 864, DayLevel::PartialOutage));
        let u = run(m, 2, &outage(865), Some(T0 - 10 * DAY), T0);
        assert_eq!(day(&u, 0), (Some(98_998), 865, DayLevel::MajorOutage));
        // Today, at midnight, nothing is observed yet.
        assert_eq!(day(&u, 1), (None, 0, DayLevel::Operational));
    }

    #[test]
    fn as_of_cuts_what_comes_after_it() {
        let m = monitor(1);
        let incidents = [auto(1, m, T0 + HOUR)
            .confirmed(T0 + HOUR + MINUTE)
            .resolved(T0 + 3 * HOUR)
            .detail()];
        let u = run(m, 1, &incidents, Some(T0 - DAY), T0 + 2 * HOUR);
        assert_eq!(day(&u, 0), (Some(50_000), 3600, DayLevel::MajorOutage));
    }

    /// Incidents of every kind over a few days, from proptest's choices.
    fn incidents_from(spec: &[(u8, u32, u32, bool, u8)]) -> Vec<IncidentDetail> {
        let (m, other) = (monitor(1), monitor(2));
        spec.iter()
            .enumerate()
            .map(|(i, &(kind, start, len, flag, impact))| {
                let n = i as u128 + 1;
                let at = T0 - 3 * DAY + i64::from(start) * MINUTE;
                let end = at + i64::from(len) * MINUTE + MINUTE;
                let impact =
                    [Impact::Minor, Impact::Major, Impact::Critical][usize::from(impact % 3)];
                match kind % 4 {
                    0 => {
                        let b = auto(n, m, at).confirmed(at + MINUTE / 2);
                        if flag {
                            b
                        } else {
                            b.resolved(end).reopened(end + HOUR)
                        }
                        .detail()
                    }
                    1 => auto(n, m, at).resolved(end).detail(),
                    2 => {
                        let b = manual(n, at, "M", impact, &[m, other]).resolved_saying(end, "ok");
                        if flag { b.reopened(end + HOUR) } else { b }.detail()
                    }
                    _ => {
                        let b = maintenance(n, at - DAY, "W", &[m], at, end);
                        if flag { b.cancelled(at + MINUTE) } else { b }.detail()
                    }
                }
            })
            .collect()
    }

    proptest! {
        #[test]
        fn uptime_is_order_independent(
            spec in proptest::collection::vec((0u8..4, 0u32..4000, 0u32..600, any::<bool>(), 0u8..3), 1..12),
            keys in proptest::collection::vec(any::<u64>(), 12),
            event_keys in proptest::collection::vec(any::<u64>(), 16),
        ) {
            let incidents = incidents_from(&spec);
            let mut shuffled = incidents.clone();
            let mut order: Vec<(u64, IncidentDetail)> =
                shuffled.drain(..).zip(keys.iter().copied()).map(|(d, k)| (k, d)).collect();
            order.sort_by_key(|(k, _)| *k);
            let shuffled: Vec<IncidentDetail> = order
                .into_iter()
                .map(|(_, mut d)| {
                    let mut events: Vec<(u64, _)> = d
                        .events
                        .drain(..)
                        .enumerate()
                        .map(|(i, e)| (event_keys[i % event_keys.len()].wrapping_add(i as u64), e))
                        .collect();
                    events.sort_by_key(|(k, _)| *k);
                    d.events = events.into_iter().map(|(_, e)| e).collect();
                    d
                })
                .collect();
            let as_of = T0 + 13 * HOUR;
            for m in [monitor(1), monitor(2)] {
                prop_assert_eq!(
                    run(m, 5, &incidents, Some(T0 - 10 * DAY), as_of),
                    run(m, 5, &shuffled, Some(T0 - 10 * DAY), as_of)
                );
            }
        }
    }
}
