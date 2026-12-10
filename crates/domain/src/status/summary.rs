//! The public summary of a status page (design D10–D12): exactly what leaves the node as
//! `summary.json`, and what the page's HTML, feeds and live events are rendered from.
//!
//! It carries display names and the text an operator published (manual incident titles and
//! messages, maintenance titles and messages, announcements), and nothing else: no monitor ids
//! or names, targets, probe messages, node ids, authors, acknowledgements, `detected` or
//! `confirmed` events, other pages' component names, whether the page is a draft or
//! conflicted, or any node-local time. Every list is in a total order and bounded, so two
//! nodes with the same rows, the same health and the same `now` produce the same bytes.

use super::uptime::{DAY_MS, UptimeIndex, UptimeSummary};
use super::{AnnouncementSpec, Severity, StatusPageSpec, component_id};
use crate::ids::{ConfigDocId, IncidentId, MonitorId};
use crate::incident::{
    Impact, IncidentChange, IncidentDetail, IncidentEvent, IncidentKind, Lifecycle,
    MaintenancePhase, Progress, effective_lifecycle, maintenance_phase,
};
use crate::monitor::HealthState;
use crate::time::TimestampMs;
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Open incidents a summary lists.
pub const MAX_ACTIVE_INCIDENTS: usize = 50;
/// Incidents resolved within [`RECENT_INCIDENTS_MS`] a summary lists.
pub const MAX_RECENT_INCIDENTS: usize = 25;
pub const RECENT_INCIDENTS_MS: i64 = 14 * DAY_MS;
/// Updates listed per incident or maintenance window, newest first.
pub const MAX_SUMMARY_UPDATES: usize = 20;
pub const MAX_ACTIVE_MAINTENANCE: usize = 20;
/// Windows starting within [`UPCOMING_MAINTENANCE_MS`] a summary lists.
pub const MAX_UPCOMING_MAINTENANCE: usize = 20;
pub const UPCOMING_MAINTENANCE_MS: i64 = 7 * DAY_MS;
pub const MAX_SHOWN_ANNOUNCEMENTS: usize = 10;

/// RFC 3339 in UTC with three fractional digits (`2026-12-07T14:03:00.000Z`).
pub(super) fn rfc3339<S: Serializer>(t: &TimestampMs, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&t.to_rfc3339())
}

/// A shared uptime summary, serialized as the summary itself.
fn shared<S: Serializer>(u: &Option<Arc<UptimeSummary>>, s: S) -> Result<S::Ok, S::Error> {
    match u {
        Some(u) => s.serialize_some(&**u),
        None => s.serialize_none(),
    }
}

pub(super) fn rfc3339_opt<S: Serializer>(t: &Option<TimestampMs>, s: S) -> Result<S::Ok, S::Error> {
    match t {
        Some(t) => s.serialize_str(&t.to_rfc3339()),
        None => s.serialize_none(),
    }
}

/// A component's state (design D10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentState {
    Operational,
    Degraded,
    Outage,
    Maintenance,
    Unknown,
}

impl ComponentState {
    /// "Worst" order: outage, degraded, maintenance, operational; unknown below them all, so
    /// it wins only when nothing is known.
    const fn rank(self) -> u8 {
        match self {
            ComponentState::Unknown => 0,
            ComponentState::Operational => 1,
            ComponentState::Maintenance => 2,
            ComponentState::Degraded => 3,
            ComponentState::Outage => 4,
        }
    }

    fn worst(self, other: ComponentState) -> ComponentState {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

/// The page's state as a whole (design D10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OverallState {
    Operational,
    Degraded,
    PartialOutage,
    MajorOutage,
    Maintenance,
    Unknown,
}

/// Where a listed incident stands; an automatic incident without an update is
/// `investigating`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicIncidentStatus {
    Investigating,
    Identified,
    Monitoring,
    Resolved,
}

/// What one listed update was: the progress an `opened` or `update` event set, or the
/// event's own kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicUpdateStatus {
    Investigating,
    Identified,
    Monitoring,
    Resolved,
    Reopened,
    Scheduled,
    Cancelled,
}

/// A listed maintenance window's phase: only these two are listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicPhase {
    Scheduled,
    InProgress,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicPage {
    pub slug: String,
    pub title: String,
    /// `None` when empty.
    pub description: Option<String>,
    pub home_url: Option<String>,
    pub uptime_days: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicComponent {
    /// The public component id ([`component_id`]).
    pub id: String,
    /// The display name.
    pub name: String,
    pub state: ComponentState,
    /// Absent when the page shows no uptime (`uptime_days = 0`). Shared: a caller that keeps
    /// the bars between computations hands the same value to every summary.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "shared")]
    pub uptime: Option<Arc<UptimeSummary>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicSection {
    pub name: String,
    /// The worst of its components; `unknown` only when all are.
    pub state: ComponentState,
    pub components: Vec<PublicComponent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicUpdate {
    #[serde(serialize_with = "rfc3339")]
    pub at: TimestampMs,
    pub status: PublicUpdateStatus,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicIncident {
    pub id: IncidentId,
    /// The operator's, or `"{display name} outage"` for an automatic incident.
    pub title: String,
    pub impact: Option<Impact>,
    pub status: PublicIncidentStatus,
    #[serde(serialize_with = "rfc3339")]
    pub started_at: TimestampMs,
    #[serde(serialize_with = "rfc3339_opt")]
    pub resolved_at: Option<TimestampMs>,
    /// Display names of this page's components it affects, in page order.
    pub components: Vec<String>,
    pub updates: Vec<PublicUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicIncidents {
    /// Open, newest first.
    pub active: Vec<PublicIncident>,
    /// Resolved within 14 days, the most recently resolved first.
    pub recent: Vec<PublicIncident>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicMaintenance {
    pub id: IncidentId,
    pub title: String,
    pub phase: PublicPhase,
    #[serde(serialize_with = "rfc3339")]
    pub starts_at: TimestampMs,
    #[serde(serialize_with = "rfc3339")]
    pub ends_at: TimestampMs,
    pub components: Vec<String>,
    pub updates: Vec<PublicUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicMaintenanceWindows {
    /// In progress, by start.
    pub active: Vec<PublicMaintenance>,
    /// Starting within 7 days, soonest first.
    pub upcoming: Vec<PublicMaintenance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicAnnouncement {
    pub id: ConfigDocId,
    pub title: String,
    pub body: String,
    pub severity: Severity,
    #[serde(serialize_with = "rfc3339_opt")]
    pub starts_at: Option<TimestampMs>,
    #[serde(serialize_with = "rfc3339_opt")]
    pub ends_at: Option<TimestampMs>,
    #[serde(serialize_with = "rfc3339")]
    pub updated_at: TimestampMs,
}

/// A status page's public summary: exactly the public JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicSummary {
    pub page: PublicPage,
    pub overall: OverallState,
    /// 16 hex digits of the SHA-256 of this summary's JSON without the uptime blocks and
    /// without this field: it changes when what the page says changes, not when its bars move.
    pub status_etag: String,
    pub sections: Vec<PublicSection>,
    pub incidents: PublicIncidents,
    pub maintenance: PublicMaintenanceWindows,
    /// Active and scoped to the page: critical first, then the latest start.
    pub announcements: Vec<PublicAnnouncement>,
}

/// The fields `status_etag` is the digest of, in the summary's order.
#[derive(Serialize)]
struct StatusDigest<'a> {
    page: &'a PublicPage,
    overall: OverallState,
    sections: &'a [PublicSection],
    incidents: &'a PublicIncidents,
    maintenance: &'a PublicMaintenanceWindows,
    announcements: &'a [PublicAnnouncement],
}

/// An announcement as a page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnouncementDoc {
    pub id: ConfigDocId,
    pub created_at: TimestampMs,
    /// When its current version was written.
    pub updated_at: TimestampMs,
    pub spec: AnnouncementSpec,
}

/// Everything a page's summary is computed from.
pub struct SummaryInput<'a> {
    /// The page's id (the nil id for an unsaved draft): component ids and announcement scopes.
    pub page_id: ConfigDocId,
    pub spec: &'a StatusPageSpec,
    /// Each monitor's health now; a monitor missing here is `unknown`.
    pub health: &'a BTreeMap<MonitorId, HealthState>,
    /// The incidents and maintenance windows that may concern the page, in any order.
    pub incidents: &'a [IncidentDetail],
    /// Live announcements, in any order.
    pub announcements: &'a [AnnouncementDoc],
    /// Each monitor's creation; a monitor missing here has no uptime data.
    pub monitor_created: &'a BTreeMap<MonitorId, TimestampMs>,
    pub now: TimestampMs,
    /// The end of the uptime bars: `now`, floored to the minute.
    pub as_of_minute: TimestampMs,
}

/// How many components are in each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComponentCounts {
    pub operational: u32,
    pub degraded: u32,
    pub outage: u32,
    pub maintenance: u32,
    pub unknown: u32,
}

/// What the admin API shows of a page's computed state (design §5, `live`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPageLive {
    pub overall: OverallState,
    pub components: ComponentCounts,
    /// What the page lists (each list is bounded).
    pub active_incidents: u32,
    pub active_maintenance: u32,
    pub upcoming_maintenance: u32,
    pub active_announcements: u32,
    /// The weak ETag `summary.json` is served with.
    pub summary_etag: String,
    pub status_etag: String,
}

/// 16 hex digits of the SHA-256 of `bytes`.
pub(crate) fn digest(bytes: &[u8]) -> String {
    hex::encode(&Sha256::digest(bytes)[..8])
}

/// The weak ETag of a summary's JSON bytes: `W/"<16 hex of SHA-256(json)>"`.
pub fn summary_etag(json: &[u8]) -> String {
    format!("W/\"{}\"", digest(json))
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl PublicSummary {
    /// The admin `live` block of this summary, served with `summary_etag`.
    pub fn live(&self, summary_etag: &str) -> StatusPageLive {
        let mut components = ComponentCounts::default();
        for c in self.sections.iter().flat_map(|s| &s.components) {
            let n = match c.state {
                ComponentState::Operational => &mut components.operational,
                ComponentState::Degraded => &mut components.degraded,
                ComponentState::Outage => &mut components.outage,
                ComponentState::Maintenance => &mut components.maintenance,
                ComponentState::Unknown => &mut components.unknown,
            };
            *n += 1;
        }
        StatusPageLive {
            overall: self.overall,
            components,
            active_incidents: count(self.incidents.active.len()),
            active_maintenance: count(self.maintenance.active.len()),
            upcoming_maintenance: count(self.maintenance.upcoming.len()),
            active_announcements: count(self.announcements.len()),
            summary_etag: summary_etag.to_string(),
            status_etag: self.status_etag.clone(),
        }
    }
}

/// A component's state from its monitor's health (`None`: the monitor is missing or not
/// evaluated), raised by the impact of an open manual incident on it: minor makes it at least
/// `degraded`, major or critical `outage`.
pub fn component_state(health: Option<HealthState>, impact: Option<Impact>) -> ComponentState {
    let base = match health {
        Some(HealthState::Operational) => ComponentState::Operational,
        Some(HealthState::Degraded) => ComponentState::Degraded,
        Some(HealthState::Down) => ComponentState::Outage,
        Some(HealthState::Maintenance) => ComponentState::Maintenance,
        Some(HealthState::Unknown | HealthState::Paused) | None => ComponentState::Unknown,
    };
    base.worst(match impact {
        Some(Impact::Minor) => ComponentState::Degraded,
        Some(Impact::Major | Impact::Critical) => ComponentState::Outage,
        None => ComponentState::Unknown,
    })
}

/// A section's state: the worst of its components, `unknown` only when all are.
pub fn section_state(states: impl IntoIterator<Item = ComponentState>) -> ComponentState {
    states
        .into_iter()
        .fold(ComponentState::Unknown, ComponentState::worst)
}

/// The page's state over the components that are not `unknown` (design D10).
pub fn overall_state(states: impl IntoIterator<Item = ComponentState>) -> OverallState {
    let known: Vec<ComponentState> = states
        .into_iter()
        .filter(|s| *s != ComponentState::Unknown)
        .collect();
    let any = |s: ComponentState| known.contains(&s);
    if known.is_empty() {
        OverallState::Unknown
    } else if known.iter().all(|s| *s == ComponentState::Outage) {
        OverallState::MajorOutage
    } else if any(ComponentState::Outage) {
        OverallState::PartialOutage
    } else if any(ComponentState::Degraded) {
        OverallState::Degraded
    } else if any(ComponentState::Maintenance) {
        OverallState::Maintenance
    } else {
        OverallState::Operational
    }
}

pub(super) fn merged(d: &IncidentDetail) -> bool {
    matches!(d.state.lifecycle, Lifecycle::Merged { .. })
}

/// The page's components: each monitor with its display name, in page order.
pub(super) struct Shown<'a> {
    order: Vec<(MonitorId, &'a str)>,
}

impl<'a> Shown<'a> {
    pub(super) fn of(spec: &'a StatusPageSpec) -> Shown<'a> {
        Shown {
            order: spec
                .components()
                .map(|(_, _, c)| (c.monitor_id, c.name.as_str()))
                .collect(),
        }
    }

    /// Display names of the given monitors that this page shows, in page order.
    pub(super) fn names(&self, monitors: &[MonitorId]) -> Vec<String> {
        self.order
            .iter()
            .filter(|(m, _)| monitors.contains(m))
            .map(|(_, n)| (*n).to_string())
            .collect()
    }

    /// True when this page shows one of `monitors`.
    pub(super) fn shows_any(&self, monitors: &[MonitorId]) -> bool {
        self.order.iter().any(|(m, _)| monitors.contains(m))
    }

    fn name(&self, monitor: MonitorId) -> Option<&str> {
        self.order
            .iter()
            .find(|(m, _)| *m == monitor)
            .map(|(_, n)| *n)
    }
}

/// The monitors an incident concerns now: an automatic incident's own, the others' latest.
pub(super) fn monitors_of(d: &IncidentDetail) -> Vec<MonitorId> {
    match (d.identity.kind, d.identity.monitor_id) {
        (IncidentKind::Auto, Some(m)) => vec![m],
        (IncidentKind::Auto, None) => Vec::new(),
        _ => d.state.monitors.clone(),
    }
}

fn progress_status(p: Progress) -> PublicUpdateStatus {
    match p {
        Progress::Investigating => PublicUpdateStatus::Investigating,
        Progress::Identified => PublicUpdateStatus::Identified,
        Progress::Monitoring => PublicUpdateStatus::Monitoring,
    }
}

/// One listed update per `opened`, `update`, `resolved`, `reopened`, `scheduled` or
/// `cancelled` event (those the incident's kind has), newest first, at most
/// [`MAX_SUMMARY_UPDATES`]. Authors, acknowledgements, detections and confirmations are
/// never listed.
fn updates(d: &IncidentDetail) -> Vec<PublicUpdate> {
    public_updates(d).take(MAX_SUMMARY_UPDATES).collect()
}

/// Every public update of an incident (see [`updates`]), newest first: what its summary, its
/// feed item and its own page list.
pub(super) fn public_updates(d: &IncidentDetail) -> impl Iterator<Item = PublicUpdate> + '_ {
    let kind = d.identity.kind;
    let mut events: Vec<&IncidentEvent> = d
        .events
        .iter()
        .filter(|e| e.incident_id == d.identity.incident_id)
        .collect();
    events.sort_by_key(|e| Reverse((e.clock, e.event_id)));
    events.into_iter().filter_map(move |e| {
        let (status, message) = match &e.change {
            IncidentChange::Opened(o) if kind == IncidentKind::Manual => {
                (PublicUpdateStatus::Investigating, o.message.clone())
            }
            IncidentChange::Update(u) => (progress_status(u.status), Some(u.message.clone())),
            IncidentChange::Resolved(r) => (PublicUpdateStatus::Resolved, r.message.clone()),
            IncidentChange::Reopened(r) => (PublicUpdateStatus::Reopened, r.message.clone()),
            IncidentChange::Scheduled(s) if kind == IncidentKind::Maintenance => {
                (PublicUpdateStatus::Scheduled, s.message.clone())
            }
            IncidentChange::Cancelled if kind == IncidentKind::Maintenance => {
                (PublicUpdateStatus::Cancelled, None)
            }
            _ => return None,
        };
        Some(PublicUpdate {
            at: TimestampMs(e.clock.0),
            status,
            message,
        })
    })
}

/// A listed incident's title: the operator's, or `"{display name} outage"` for an automatic
/// incident (the name this page gives its monitor).
pub(super) fn incident_title(d: &IncidentDetail, shown: &Shown<'_>) -> String {
    match (d.identity.kind, d.identity.monitor_id) {
        (IncidentKind::Auto, Some(m)) => {
            format!("{} outage", shown.name(m).unwrap_or_default())
        }
        _ => d.state.title.clone(),
    }
}

/// A listed incident's status: resolved, or its latest progress (`investigating` without one).
pub(super) fn incident_status(d: &IncidentDetail, resolved: bool) -> PublicIncidentStatus {
    if resolved {
        PublicIncidentStatus::Resolved
    } else {
        match d.state.progress {
            Some(Progress::Identified) => PublicIncidentStatus::Identified,
            Some(Progress::Monitoring) => PublicIncidentStatus::Monitoring,
            Some(Progress::Investigating) | None => PublicIncidentStatus::Investigating,
        }
    }
}

/// The incidents a page lists: automatic (confirmed) and manual ones that are not merged and
/// affect at least one of its monitors; open ones, and those resolved within 14 days.
fn incidents(input: &SummaryInput<'_>, shown: &Shown<'_>) -> PublicIncidents {
    let now = input.now;
    let mut active = Vec::new();
    let mut recent = Vec::new();
    for d in input.incidents.iter().filter(|d| !merged(d)) {
        match d.identity.kind {
            IncidentKind::Auto if d.state.confirmed_at.is_some() => {}
            IncidentKind::Manual => {}
            _ => continue,
        }
        let components = shown.names(&monitors_of(d));
        if components.is_empty() {
            continue;
        }
        let (lifecycle, resolved_at) = effective_lifecycle(&d.state, d.identity.kind, now);
        let resolved = match lifecycle {
            Lifecycle::Provisional | Lifecycle::Open => false,
            Lifecycle::Resolved => true,
            Lifecycle::Merged { .. } => continue,
        };
        if resolved && !resolved_at.is_some_and(|r| r.0 >= now.0 - RECENT_INCIDENTS_MS) {
            continue;
        }
        let incident = PublicIncident {
            id: d.identity.incident_id,
            title: incident_title(d, shown),
            impact: d.state.impact,
            status: incident_status(d, resolved),
            started_at: d.identity.opened_at,
            resolved_at: if resolved { resolved_at } else { None },
            components,
            updates: updates(d),
        };
        if resolved {
            recent.push(incident);
        } else {
            active.push(incident);
        }
    }
    active.sort_by_key(|i| (Reverse(i.started_at), i.id));
    active.truncate(MAX_ACTIVE_INCIDENTS);
    recent.sort_by_key(|i| (Reverse(i.resolved_at), i.id));
    recent.truncate(MAX_RECENT_INCIDENTS);
    PublicIncidents { active, recent }
}

/// The maintenance windows a page lists: not merged, covering one of its monitors, in progress
/// or starting within 7 days.
fn maintenance(input: &SummaryInput<'_>, shown: &Shown<'_>) -> PublicMaintenanceWindows {
    let now = input.now;
    let mut active = Vec::new();
    let mut upcoming = Vec::new();
    for d in input
        .incidents
        .iter()
        .filter(|d| d.identity.kind == IncidentKind::Maintenance && !merged(d))
    {
        let Some(window) = d.state.window else {
            continue;
        };
        let phase = match maintenance_phase(&d.state, now) {
            Some(MaintenancePhase::InProgress) => PublicPhase::InProgress,
            Some(MaintenancePhase::Scheduled)
                if window.starts_at.0 <= now.0.saturating_add(UPCOMING_MAINTENANCE_MS) =>
            {
                PublicPhase::Scheduled
            }
            _ => continue,
        };
        let components = shown.names(&d.state.monitors);
        if components.is_empty() {
            continue;
        }
        let item = PublicMaintenance {
            id: d.identity.incident_id,
            title: d.state.title.clone(),
            phase,
            starts_at: window.starts_at,
            ends_at: window.ends_at,
            components,
            updates: updates(d),
        };
        match phase {
            PublicPhase::InProgress => active.push(item),
            PublicPhase::Scheduled => upcoming.push(item),
        }
    }
    active.sort_by_key(|m| (m.starts_at, m.id));
    active.truncate(MAX_ACTIVE_MAINTENANCE);
    upcoming.sort_by_key(|m| (m.starts_at, m.id));
    upcoming.truncate(MAX_UPCOMING_MAINTENANCE);
    PublicMaintenanceWindows { active, upcoming }
}

/// The announcements a page shows: active, scoped to it, in the order of
/// [`AnnouncementSpec::shown_key`], at most [`MAX_SHOWN_ANNOUNCEMENTS`].
fn announcements(input: &SummaryInput<'_>) -> Vec<PublicAnnouncement> {
    let mut shown: Vec<&AnnouncementDoc> = input
        .announcements
        .iter()
        .filter(|a| a.spec.shows_on(input.page_id, input.now))
        .collect();
    shown.sort_by_key(|a| a.spec.shown_key(a.created_at, a.id));
    shown
        .into_iter()
        .take(MAX_SHOWN_ANNOUNCEMENTS)
        .map(|a| PublicAnnouncement {
            id: a.id,
            title: a.spec.title.clone(),
            body: a.spec.body.clone(),
            severity: a.spec.severity,
            starts_at: a.spec.starts_at_ms.map(TimestampMs),
            ends_at: a.spec.ends_at_ms.map(TimestampMs),
            updated_at: a.updated_at,
        })
        .collect()
}

/// The page's summary, uptime bars included (design D10–D12).
pub fn summarize(input: &SummaryInput<'_>) -> PublicSummary {
    let index = UptimeIndex::new(input.incidents);
    let days = input.spec.uptime_days;
    summarize_with_uptime(input, |m| {
        Arc::new(index.component(
            m,
            days,
            input.monitor_created.get(&m).copied(),
            input.as_of_minute,
        ))
    })
}

/// The page's summary with each component's uptime from `uptime` (asked only when the page
/// shows uptime): what a caller that keeps the bars between computations uses.
pub fn summarize_with_uptime(
    input: &SummaryInput<'_>,
    mut uptime: impl FnMut(MonitorId) -> Arc<UptimeSummary>,
) -> PublicSummary {
    let spec = input.spec;
    let shown = Shown::of(spec);
    // Open, unmerged manual incidents raise the components they name.
    let mut raised: BTreeMap<MonitorId, Impact> = BTreeMap::new();
    for d in input
        .incidents
        .iter()
        .filter(|d| d.identity.kind == IncidentKind::Manual && d.state.lifecycle == Lifecycle::Open)
    {
        let Some(impact) = d.state.impact else {
            continue;
        };
        for m in &d.state.monitors {
            raised
                .entry(*m)
                .and_modify(|i| {
                    if component_state(None, Some(impact)).rank()
                        > component_state(None, Some(*i)).rank()
                    {
                        *i = impact;
                    }
                })
                .or_insert(impact);
        }
    }
    let mut sections: Vec<PublicSection> = spec
        .sections
        .iter()
        .map(|section| {
            let components: Vec<PublicComponent> = section
                .components
                .iter()
                .map(|c| PublicComponent {
                    id: component_id(input.page_id, c.monitor_id),
                    name: c.name.clone(),
                    state: component_state(
                        input.health.get(&c.monitor_id).copied(),
                        raised.get(&c.monitor_id).copied(),
                    ),
                    uptime: None,
                })
                .collect();
            PublicSection {
                name: section.name.clone(),
                state: section_state(components.iter().map(|c| c.state)),
                components,
            }
        })
        .collect();
    let overall = overall_state(
        sections
            .iter()
            .flat_map(|s| s.components.iter().map(|c| c.state)),
    );
    let page = PublicPage {
        slug: spec.slug.to_string(),
        title: spec.title.clone(),
        description: (!spec.description.is_empty()).then(|| spec.description.clone()),
        home_url: spec.home_url.clone(),
        uptime_days: spec.uptime_days,
    };
    let incidents = incidents(input, &shown);
    let maintenance = maintenance(input, &shown);
    let announcements = announcements(input);
    let status = StatusDigest {
        page: &page,
        overall,
        sections: &sections,
        incidents: &incidents,
        maintenance: &maintenance,
        announcements: &announcements,
    };
    let status_etag = digest(&serde_json::to_vec(&status).unwrap_or_default());
    if spec.uptime_days > 0 {
        for (section, spec_section) in sections.iter_mut().zip(&spec.sections) {
            for (c, spec_c) in section.components.iter_mut().zip(&spec_section.components) {
                c.uptime = Some(uptime(spec_c.monitor_id));
            }
        }
    }
    PublicSummary {
        page,
        overall,
        status_etag,
        sections,
        incidents,
        maintenance,
        announcements,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{ConfigDocId, MonitorId, NodeId};
    use crate::incident::{Impact, IncidentDetail, Progress};
    use crate::monitor::HealthState;
    use crate::status::fixtures::{
        DAY, HOUR, MINUTE, T0, auto, incident_id, maintenance, manual, monitor,
    };
    use crate::status::{
        AnnouncementSpec, Component, PageSelector, Section, Severity, StatusPageInput,
        StatusPageSpec, component_id,
    };
    use crate::time::TimestampMs;
    use proptest::prelude::*;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    const NOW: i64 = T0 + 12 * HOUR + 30_000;

    fn page_id(n: u128) -> ConfigDocId {
        ConfigDocId::from_uuid(Uuid::from_u128(0xFA6E_0000 + n))
    }

    fn spec(sections: &[(&str, &[(MonitorId, &str)])], uptime_days: u16) -> StatusPageSpec {
        StatusPageInput {
            slug: "status".into(),
            title: "Acme status".into(),
            description: "How Acme is doing".into(),
            home_url: Some("https://acme.example/".into()),
            public: true,
            uptime_days,
            domains: vec![],
            sections: sections
                .iter()
                .map(|(name, components)| Section {
                    name: (*name).into(),
                    components: components
                        .iter()
                        .map(|(m, n)| Component {
                            monitor_id: *m,
                            name: (*n).into(),
                        })
                        .collect(),
                })
                .collect(),
        }
        .into_spec()
        .unwrap()
    }

    /// Everything one page's summary is computed from.
    struct World {
        page: ConfigDocId,
        spec: StatusPageSpec,
        health: BTreeMap<MonitorId, HealthState>,
        incidents: Vec<IncidentDetail>,
        announcements: Vec<AnnouncementDoc>,
        created: BTreeMap<MonitorId, TimestampMs>,
        now: i64,
    }

    impl World {
        fn new(spec: StatusPageSpec) -> World {
            let created = spec
                .components()
                .map(|(_, _, c)| (c.monitor_id, TimestampMs(T0 - 100 * DAY)))
                .collect();
            World {
                page: page_id(1),
                spec,
                health: BTreeMap::new(),
                incidents: Vec::new(),
                announcements: Vec::new(),
                created,
                now: NOW,
            }
        }

        fn input(&self) -> SummaryInput<'_> {
            SummaryInput {
                page_id: self.page,
                spec: &self.spec,
                health: &self.health,
                incidents: &self.incidents,
                announcements: &self.announcements,
                monitor_created: &self.created,
                now: TimestampMs(self.now),
                as_of_minute: TimestampMs(self.now - self.now.rem_euclid(MINUTE)),
            }
        }

        fn summary(&self) -> PublicSummary {
            summarize(&self.input())
        }

        fn json(&self) -> String {
            serde_json::to_string(&self.summary()).unwrap()
        }
    }

    fn announcement(n: u128, severity: Severity, pages: PageSelector) -> AnnouncementDoc {
        AnnouncementDoc {
            id: ConfigDocId::from_uuid(Uuid::from_u128(0xA770_0000 + n)),
            created_at: TimestampMs(T0 - DAY + n as i64 * MINUTE),
            updated_at: TimestampMs(T0 + n as i64 * MINUTE),
            spec: AnnouncementSpec {
                title: format!("Notice {n}"),
                body: format!("Body of notice {n}"),
                severity,
                pages,
                published: true,
                starts_at_ms: None,
                ends_at_ms: None,
                notify: false,
            },
        }
    }

    #[test]
    fn component_state_mapping_table() {
        use ComponentState as C;
        for (health, state) in [
            (Some(HealthState::Operational), C::Operational),
            (Some(HealthState::Degraded), C::Degraded),
            (Some(HealthState::Down), C::Outage),
            (Some(HealthState::Maintenance), C::Maintenance),
            (Some(HealthState::Unknown), C::Unknown),
            (Some(HealthState::Paused), C::Unknown),
            (None, C::Unknown),
        ] {
            assert_eq!(component_state(health, None), state, "{health:?}");
        }
        // Through the summary: a monitor without health (deleted, or not evaluated) is
        // unknown, and so is a section of nothing else.
        let (a, b) = (monitor(1), monitor(2));
        let mut w = World::new(spec(&[("Core", &[(a, "API")]), ("Edge", &[(b, "CDN")])], 0));
        w.health.insert(a, HealthState::Down);
        let s = w.summary();
        assert_eq!(s.sections[0].components[0].state, C::Outage);
        assert_eq!(s.sections[1].components[0].state, C::Unknown);
        assert_eq!(s.sections[1].state, C::Unknown);
        assert_eq!(s.overall, OverallState::MajorOutage);
    }

    #[test]
    fn manual_impact_raises_component_state() {
        use ComponentState as C;
        for (health, impact, state) in [
            (HealthState::Operational, Impact::Minor, C::Degraded),
            (HealthState::Operational, Impact::Major, C::Outage),
            (HealthState::Operational, Impact::Critical, C::Outage),
            (HealthState::Maintenance, Impact::Minor, C::Degraded),
            (HealthState::Unknown, Impact::Minor, C::Degraded),
            (HealthState::Paused, Impact::Critical, C::Outage),
            (HealthState::Down, Impact::Minor, C::Outage),
            (HealthState::Degraded, Impact::Minor, C::Degraded),
        ] {
            assert_eq!(
                component_state(Some(health), Some(impact)),
                state,
                "{health:?} + {impact:?}"
            );
        }
        // Only open, unmerged manual incidents raise it, by their impact now.
        let (a, b, c, d) = (monitor(1), monitor(2), monitor(3), monitor(4));
        let mut w = World::new(spec(&[("S", &[(a, "A"), (b, "B"), (c, "C"), (d, "D")])], 0));
        for m in [a, b, c, d] {
            w.health.insert(m, HealthState::Operational);
        }
        w.incidents = vec![
            manual(1, T0, "Slow", Impact::Minor, &[a])
                .impact(T0 + HOUR, Impact::Critical)
                .detail(),
            manual(2, T0, "Done", Impact::Major, &[b])
                .resolved_saying(T0 + HOUR, "fixed")
                .detail(),
            manual(3, T0, "Twin", Impact::Major, &[c])
                .merged_into(incident_id(1))
                .detail(),
            manual(4, T0, "Minor", Impact::Minor, &[d]).detail(),
        ];
        let states: Vec<C> = w.summary().sections[0]
            .components
            .iter()
            .map(|c| c.state)
            .collect();
        assert_eq!(
            states,
            [C::Outage, C::Operational, C::Operational, C::Degraded]
        );
    }

    #[test]
    fn overall_state_table() {
        use ComponentState as C;
        use OverallState as O;
        for (states, overall) in [
            (vec![], O::Unknown),
            (vec![C::Unknown, C::Unknown], O::Unknown),
            (vec![C::Outage, C::Unknown], O::MajorOutage),
            (vec![C::Outage, C::Outage], O::MajorOutage),
            (vec![C::Outage, C::Operational], O::PartialOutage),
            (
                vec![C::Outage, C::Degraded, C::Maintenance],
                O::PartialOutage,
            ),
            (
                vec![C::Degraded, C::Maintenance, C::Operational],
                O::Degraded,
            ),
            (
                vec![C::Maintenance, C::Operational, C::Unknown],
                O::Maintenance,
            ),
            (vec![C::Operational, C::Unknown], O::Operational),
        ] {
            assert_eq!(overall_state(states.iter().copied()), overall, "{states:?}");
        }
        // A section is its worst component, `unknown` only when all are.
        assert_eq!(section_state([C::Unknown, C::Operational]), C::Operational);
        assert_eq!(
            section_state([C::Maintenance, C::Operational]),
            C::Maintenance
        );
        assert_eq!(section_state([C::Degraded, C::Maintenance]), C::Degraded);
        assert_eq!(section_state([C::Degraded, C::Outage]), C::Outage);
        assert_eq!(section_state([C::Unknown, C::Unknown]), C::Unknown);
    }

    #[test]
    fn only_confirmed_unmerged_incidents_on_the_page_are_shown() {
        let (a, b, elsewhere) = (monitor(1), monitor(2), monitor(3));
        let mut w = World::new(spec(&[("S", &[(a, "API"), (b, "Web")])], 0));
        w.incidents = vec![
            // Shown: confirmed, open.
            auto(1, a, T0 + HOUR).confirmed(T0 + HOUR + MINUTE).detail(),
            // Never confirmed: a blip, not shown.
            auto(2, a, T0 + 2 * HOUR).detail(),
            // Merged into the first.
            auto(3, a, T0 + 2 * HOUR)
                .confirmed(T0 + 2 * HOUR + MINUTE)
                .merged_into(incident_id(1))
                .detail(),
            // Another page's monitor.
            auto(4, elsewhere, T0 + HOUR)
                .confirmed(T0 + HOUR + MINUTE)
                .detail(),
            manual(
                5,
                T0 + 3 * HOUR,
                "Checkout errors",
                Impact::Minor,
                &[b, elsewhere],
            )
            .update(T0 + 4 * HOUR, Progress::Identified, "A bad deploy")
            .detail(),
            manual(6, T0 + 3 * HOUR, "Theirs", Impact::Major, &[elsewhere]).detail(),
            // Recent: resolved within 14 days; older ones are not shown.
            auto(7, b, T0 - 3 * DAY)
                .confirmed(T0 - 3 * DAY + MINUTE)
                .resolved(T0 - 3 * DAY + HOUR)
                .detail(),
            auto(8, b, T0 - 20 * DAY)
                .confirmed(T0 - 20 * DAY + MINUTE)
                .resolved(T0 - 20 * DAY + HOUR)
                .detail(),
            // Maintenance is listed apart.
            maintenance(9, T0 - DAY, "Upgrade", &[a], T0, T0 + DAY).detail(),
        ];
        let s = w.summary();
        let active: Vec<_> = s.incidents.active.iter().map(|i| i.id).collect();
        assert_eq!(active, [incident_id(5), incident_id(1)], "newest first");
        let recent: Vec<_> = s.incidents.recent.iter().map(|i| i.id).collect();
        assert_eq!(recent, [incident_id(7)]);

        let auto = &s.incidents.active[1];
        assert_eq!(auto.title, "API outage", "an automatic incident's title");
        assert_eq!(auto.impact, None);
        assert_eq!(auto.status, PublicIncidentStatus::Investigating);
        assert_eq!(auto.started_at, TimestampMs(T0 + HOUR));
        assert_eq!(auto.resolved_at, None);
        assert_eq!(auto.components, ["API"]);
        assert!(
            auto.updates.is_empty(),
            "detected and confirmed are never listed"
        );

        let man = &s.incidents.active[0];
        assert_eq!(man.title, "Checkout errors");
        assert_eq!(man.impact, Some(Impact::Minor));
        assert_eq!(man.status, PublicIncidentStatus::Identified);
        let updates: Vec<_> = man
            .updates
            .iter()
            .map(|u| (u.at, u.status, u.message.as_deref()))
            .collect();
        assert_eq!(
            updates,
            [
                (
                    TimestampMs(T0 + 4 * HOUR),
                    PublicUpdateStatus::Identified,
                    Some("A bad deploy")
                ),
                (
                    TimestampMs(T0 + 3 * HOUR),
                    PublicUpdateStatus::Investigating,
                    Some("Checkout errors opened")
                ),
            ]
        );
        let rec = &s.incidents.recent[0];
        assert_eq!(rec.status, PublicIncidentStatus::Resolved);
        assert_eq!(rec.resolved_at, Some(TimestampMs(T0 - 3 * DAY + HOUR)));
        assert_eq!(
            rec.updates.iter().map(|u| u.status).collect::<Vec<_>>(),
            [PublicUpdateStatus::Resolved]
        );
        // An open automatic incident raises nothing (states are health's); the open manual
        // one raises its component.
        let states: Vec<ComponentState> =
            s.sections[0].components.iter().map(|c| c.state).collect();
        assert_eq!(states, [ComponentState::Unknown, ComponentState::Degraded]);
    }

    #[test]
    fn incident_components_name_only_this_page() {
        let (a, b, c) = (monitor(1), monitor(2), monitor(3));
        let incidents = vec![
            manual(1, T0, "Network", Impact::Major, &[c, b, a]).detail(),
            maintenance(2, T0 - DAY, "Move", &[c, a], T0, T0 + HOUR * 13).detail(),
        ];
        // Two pages show different monitors, under their own names.
        let mut one = World::new(spec(&[("X", &[(a, "Alpha")]), ("Y", &[(b, "Beta")])], 0));
        one.incidents = incidents.clone();
        let mut two = World::new(spec(&[("Z", &[(c, "Gamma"), (a, "First")])], 0));
        two.page = page_id(2);
        two.incidents = incidents;
        let (s1, s2) = (one.summary(), two.summary());
        assert_eq!(
            s1.incidents.active[0].components,
            ["Alpha", "Beta"],
            "page order"
        );
        assert_eq!(s2.incidents.active[0].components, ["Gamma", "First"]);
        assert_eq!(s1.maintenance.active[0].components, ["Alpha"]);
        assert_eq!(s2.maintenance.active[0].components, ["Gamma", "First"]);
        let j1 = serde_json::to_string(&s1).unwrap();
        for other in ["Gamma", "First"] {
            assert!(!j1.contains(other), "{other} is another page's name: {j1}");
        }
        // Component ids are the page's own.
        assert_eq!(s1.sections[0].components[0].id, component_id(page_id(1), a));
        assert_eq!(s2.sections[0].components[1].id, component_id(page_id(2), a));
    }

    /// Design D12 and F15: every input that can carry a monitor id, a monitor name, a target, a
    /// probe message, a node id, an author or an acknowledgement carries one, and none of them
    /// is in the JSON; what is there is display names and the operator's published text.
    #[test]
    fn summary_leaks_nothing_but_display_names_and_published_text() {
        let (a, b) = (monitor(0x5EC1), monitor(0x5EC2));
        let node = NodeId::from_uuid(Uuid::from_u128(0x0DE5_EC12));
        let author = "user:secret-author";
        let acker = "user:secret-acker";
        let mut w = World::new(spec(
            &[("Shown section", &[(a, "Shown A"), (b, "Shown B")])],
            7,
        ));
        w.health.insert(a, HealthState::Down);
        w.health.insert(b, HealthState::Operational);
        w.incidents = vec![
            auto(1, a, T0 + HOUR)
                .created_by(node, author)
                .by(node, author)
                .detected_as(T0 + HOUR, "down", "secret_probe_reason")
                .confirmed(T0 + HOUR + MINUTE)
                .by(node, acker)
                .acknowledged(T0 + HOUR + 2 * MINUTE)
                .detail(),
            manual(2, T0 + HOUR, "Published title", Impact::Major, &[a, b])
                .created_by(node, author)
                .by(node, author)
                .update(T0 + 2 * HOUR, Progress::Monitoring, "Published message")
                .monitors(T0 + 3 * HOUR, &[b, a])
                .by(node, acker)
                .acknowledged(T0 + 3 * HOUR + MINUTE)
                .detail(),
            auto(3, b, T0 - DAY)
                .created_by(node, author)
                .detected_as(T0 - DAY, "degraded", "secret_probe_reason")
                .confirmed(T0 - DAY + MINUTE)
                .resolved(T0 - DAY + HOUR)
                .detail(),
            maintenance(
                4,
                T0 - DAY,
                "Published window",
                &[a, b],
                T0 + 11 * HOUR,
                T0 + 14 * HOUR,
            )
            .created_by(node, author)
            .detail(),
        ];
        w.announcements = vec![announcement(1, Severity::Info, PageSelector::All)];
        let json = w.json();
        // Positive control: the search finds what is published.
        for shown in [
            "Shown section",
            "Shown A",
            "Shown B",
            "Published title",
            "Published message",
            "Published window",
            "Notice 1",
            "Body of notice 1",
            "Acme status",
        ] {
            assert!(json.contains(shown), "{shown} missing: {json}");
        }
        let mut secret: Vec<String> = vec![
            "secret_probe_reason".into(),
            "secret-author".into(),
            "secret-acker".into(),
            "user:".into(),
            "system".into(),
            "rule_met".into(),
            // Event kinds that are never shown, and the fields that would carry them.
            "detected".into(),
            "confirmed".into(),
            "acknowledged".into(),
            "monitor_id".into(),
            "monitors".into(),
            "node".into(),
            "author".into(),
            "public".into(),
            "draft".into(),
            "conflict".into(),
        ];
        for id in [
            a.as_uuid(),
            b.as_uuid(),
            node.as_uuid(),
            Uuid::from_u128(0x7),
        ] {
            secret.push(id.to_string());
            secret.push(id.simple().to_string());
        }
        for s in &secret {
            assert!(!json.contains(s.as_str()), "{s} leaked: {json}");
        }
        // And the inputs did carry them: the test would see a leak.
        let inputs = format!("{:?}", w.incidents);
        for s in [
            "secret_probe_reason",
            "secret-author",
            "secret-acker",
            "Acknowledged",
        ] {
            assert!(inputs.contains(s), "the fixture lacks {s}");
        }
    }

    #[test]
    fn announcements_shown_by_scope_window_and_severity_order() {
        let a = monitor(1);
        let mut w = World::new(spec(&[("S", &[(a, "A")])], 0));
        let here = PageSelector::Only(vec![page_id(1), page_id(9)]);
        let mut scheduled = announcement(5, Severity::Critical, PageSelector::All);
        scheduled.spec.starts_at_ms = Some(NOW + MINUTE);
        let mut expired = announcement(6, Severity::Critical, PageSelector::All);
        expired.spec.ends_at_ms = Some(NOW);
        let mut draft = announcement(7, Severity::Critical, PageSelector::All);
        draft.spec.published = false;
        let mut started = announcement(8, Severity::Warning, PageSelector::All);
        started.spec.starts_at_ms = Some(T0 + HOUR);
        started.spec.ends_at_ms = Some(NOW + 1);
        w.announcements = vec![
            announcement(1, Severity::Info, PageSelector::All),
            announcement(2, Severity::Critical, here),
            announcement(3, Severity::Critical, PageSelector::Only(vec![page_id(9)])),
            announcement(4, Severity::Warning, PageSelector::All),
            scheduled,
            expired,
            draft,
            started,
        ];
        let s = w.summary();
        let titles: Vec<&str> = s.announcements.iter().map(|a| a.title.as_str()).collect();
        // Critical first; then the latest start (`starts_at`, else creation) first.
        assert_eq!(titles, ["Notice 2", "Notice 8", "Notice 4", "Notice 1"]);
        let started = &s.announcements[1];
        assert_eq!(started.starts_at, Some(TimestampMs(T0 + HOUR)));
        assert_eq!(started.ends_at, Some(TimestampMs(NOW + 1)));
        assert_eq!(started.updated_at, TimestampMs(T0 + 8 * MINUTE));
        assert_eq!(started.severity, Severity::Warning);
        assert_eq!(started.body, "Body of notice 8");
        // At most ten.
        w.announcements = (10..30)
            .map(|n| announcement(n, Severity::Info, PageSelector::All))
            .collect();
        let s = w.summary();
        assert_eq!(s.announcements.len(), MAX_SHOWN_ANNOUNCEMENTS);
        assert_eq!(s.announcements[0].title, "Notice 29", "the newest first");
    }

    #[test]
    fn maintenance_active_and_upcoming_within_seven_days() {
        let (a, other) = (monitor(1), monitor(2));
        let mut w = World::new(spec(&[("S", &[(a, "API")])], 0));
        w.health.insert(a, HealthState::Maintenance);
        w.incidents = vec![
            maintenance(1, T0 - DAY, "Now", &[a], T0 + 12 * HOUR, T0 + 13 * HOUR).detail(),
            maintenance(
                2,
                T0 - DAY,
                "Soon",
                &[a],
                NOW + 3 * DAY,
                NOW + 3 * DAY + HOUR,
            )
            .detail(),
            maintenance(
                3,
                T0 - DAY,
                "Edge",
                &[a],
                NOW + 7 * DAY,
                NOW + 7 * DAY + HOUR,
            )
            .detail(),
            maintenance(4, T0 - DAY, "Later", &[a], NOW + 7 * DAY + 1, NOW + 8 * DAY).detail(),
            maintenance(5, T0 - DAY, "Off", &[a], NOW + DAY, NOW + 2 * DAY)
                .cancelled(T0)
                .detail(),
            maintenance(6, T0 - DAY, "Done", &[a], T0, T0 + HOUR).detail(),
            maintenance(
                7,
                T0 - DAY,
                "Theirs",
                &[other],
                T0 + 12 * HOUR,
                T0 + 13 * HOUR,
            )
            .detail(),
            maintenance(8, T0 - DAY, "Moved", &[a], T0 + 20 * DAY, T0 + 21 * DAY)
                .rescheduled(T0 - HOUR, "Moved", &[a], NOW + DAY, NOW + DAY + HOUR)
                .detail(),
        ];
        let s = w.summary();
        let active: Vec<(&str, PublicPhase)> = s
            .maintenance
            .active
            .iter()
            .map(|m| (m.title.as_str(), m.phase))
            .collect();
        assert_eq!(active, [("Now", PublicPhase::InProgress)]);
        let upcoming: Vec<&str> = s
            .maintenance
            .upcoming
            .iter()
            .map(|m| m.title.as_str())
            .collect();
        assert_eq!(upcoming, ["Moved", "Soon", "Edge"], "soonest first");
        assert!(
            s.maintenance
                .upcoming
                .iter()
                .all(|m| m.phase == PublicPhase::Scheduled)
        );
        let now = &s.maintenance.active[0];
        assert_eq!(
            (now.starts_at, now.ends_at),
            (TimestampMs(T0 + 12 * HOUR), TimestampMs(T0 + 13 * HOUR))
        );
        assert_eq!(now.components, ["API"]);
        assert_eq!(
            now.updates.iter().map(|u| u.status).collect::<Vec<_>>(),
            [PublicUpdateStatus::Scheduled]
        );
        let moved = &s.maintenance.upcoming[0];
        assert_eq!(moved.updates.len(), 2, "each schedule is an update");
        assert_eq!(moved.updates[0].message, None, "newest first");
        assert_eq!(
            s.sections[0].components[0].state,
            ComponentState::Maintenance
        );
        assert_eq!(s.overall, OverallState::Maintenance);
    }

    #[test]
    fn status_etag_ignores_uptime() {
        let a = monitor(1);
        let mut w = World::new(spec(&[("S", &[(a, "API")])], 30));
        w.health.insert(a, HealthState::Operational);
        w.incidents = vec![
            auto(1, a, T0 - DAY)
                .confirmed(T0 - DAY + MINUTE)
                .resolved(T0 - DAY + HOUR)
                .detail(),
        ];
        let before = w.summary();
        // Another creation time changes the bars only.
        w.created.insert(a, TimestampMs(T0 - 2 * DAY));
        let after = w.summary();
        assert_ne!(
            before.sections[0].components[0].uptime,
            after.sections[0].components[0].uptime
        );
        assert_eq!(before.status_etag, after.status_etag);
        assert_ne!(
            serde_json::to_vec(&before).unwrap(),
            serde_json::to_vec(&after).unwrap()
        );
        // The digest is that of the summary's JSON without the uptime blocks and itself.
        let mut text = serde_json::to_string(&before).unwrap();
        let etag_field = format!("\"status_etag\":\"{}\",", before.status_etag);
        assert!(text.contains(&etag_field));
        text = text.replacen(&etag_field, "", 1);
        for c in before.sections.iter().flat_map(|s| &s.components) {
            let uptime = serde_json::to_string(&**c.uptime.as_ref().unwrap()).unwrap();
            let field = format!(",\"uptime\":{uptime}");
            assert!(text.contains(&field));
            text = text.replacen(&field, "", 1);
        }
        use sha2::{Digest, Sha256};
        assert_eq!(
            before.status_etag,
            hex::encode(&Sha256::digest(text.as_bytes())[..8])
        );
        // A change of state changes it.
        w.health.insert(a, HealthState::Degraded);
        assert_ne!(w.summary().status_etag, before.status_etag);
        // No uptime days, no uptime blocks.
        w.spec.uptime_days = 0;
        assert!(!w.json().contains("uptime\":{"));
    }

    #[test]
    fn bounds_limit_every_list() {
        let a = monitor(1);
        let mut w = World::new(spec(&[("S", &[(a, "API")])], 0));
        let mut incidents = Vec::new();
        for n in 0..60 {
            incidents.push(
                manual(n, T0 - DAY + n as i64 * MINUTE, "Open", Impact::Minor, &[a]).detail(),
            );
        }
        for n in 100..130 {
            incidents.push(
                manual(n, T0 - 2 * DAY, "Closed", Impact::Minor, &[a])
                    .resolved_saying(T0 - DAY + n as i64 * MINUTE, "ok")
                    .detail(),
            );
        }
        let mut chatty = manual(200, T0, "Chatty", Impact::Minor, &[a]);
        for n in 0..30 {
            chatty = chatty.update(T0 + n * MINUTE, Progress::Monitoring, &format!("note {n}"));
        }
        incidents.push(chatty.detail());
        for n in 300..325 {
            incidents.push(maintenance(n, T0 - DAY, "In progress", &[a], T0, T0 + DAY).detail());
            incidents.push(
                maintenance(
                    n + 100,
                    T0 - DAY,
                    "Upcoming",
                    &[a],
                    NOW + DAY,
                    NOW + 2 * DAY,
                )
                .detail(),
            );
        }
        w.incidents = incidents;
        let s = w.summary();
        assert_eq!(s.incidents.active.len(), MAX_ACTIVE_INCIDENTS);
        assert_eq!(s.incidents.recent.len(), MAX_RECENT_INCIDENTS);
        assert_eq!(s.maintenance.active.len(), MAX_ACTIVE_MAINTENANCE);
        assert_eq!(s.maintenance.upcoming.len(), MAX_UPCOMING_MAINTENANCE);
        let chatty = s
            .incidents
            .active
            .iter()
            .find(|i| i.title == "Chatty")
            .unwrap();
        assert_eq!(chatty.updates.len(), MAX_SUMMARY_UPDATES);
        assert_eq!(chatty.updates[0].message.as_deref(), Some("note 29"));
        // The most recently resolved first.
        assert_eq!(
            s.incidents.recent[0].resolved_at,
            Some(TimestampMs(T0 - DAY + 129 * MINUTE))
        );
    }

    #[test]
    fn the_live_block_counts_what_the_page_shows() {
        let (a, b, c) = (monitor(1), monitor(2), monitor(3));
        let mut w = World::new(spec(&[("S", &[(a, "A"), (b, "B"), (c, "C")])], 0));
        w.health.insert(a, HealthState::Operational);
        w.health.insert(b, HealthState::Down);
        w.incidents = vec![
            manual(1, T0, "Open", Impact::Minor, &[a]).detail(),
            maintenance(2, T0 - DAY, "Soon", &[a], NOW + DAY, NOW + DAY + HOUR).detail(),
        ];
        w.announcements = vec![announcement(1, Severity::Info, PageSelector::All)];
        let s = w.summary();
        let json = serde_json::to_vec(&s).unwrap();
        let etag = summary_etag(&json);
        assert!(etag.starts_with("W/\"") && etag.ends_with('"') && etag.len() == 20);
        let live = s.live(&etag);
        assert_eq!(live.overall, OverallState::PartialOutage);
        assert_eq!(
            live.components,
            ComponentCounts {
                operational: 0,
                degraded: 1,
                outage: 1,
                maintenance: 0,
                unknown: 1
            }
        );
        assert_eq!(
            (
                live.active_incidents,
                live.active_maintenance,
                live.upcoming_maintenance,
                live.active_announcements
            ),
            (1, 0, 1, 1)
        );
        assert_eq!(live.summary_etag, etag);
        assert_eq!(live.status_etag, s.status_etag);
    }

    /// A page and a history with something of every kind, from proptest's choices.
    fn world_from(spec_in: &[(u8, u32, u32, bool)], health: &[u8]) -> World {
        let ms: Vec<MonitorId> = (1..=4).map(monitor).collect();
        let mut w = World::new(spec(
            &[
                ("One", &[(ms[0], "A"), (ms[1], "B")]),
                ("Two", &[(ms[2], "C")]),
            ],
            14,
        ));
        for (m, h) in ms.iter().zip(health) {
            let state = [
                HealthState::Operational,
                HealthState::Degraded,
                HealthState::Down,
                HealthState::Maintenance,
                HealthState::Unknown,
                HealthState::Paused,
            ][usize::from(*h % 6)];
            w.health.insert(*m, state);
        }
        for (i, &(kind, start, len, flag)) in spec_in.iter().enumerate() {
            let n = i as u128 + 1;
            let m = ms[i % ms.len()];
            let at = T0 - 2 * DAY + i64::from(start) * MINUTE;
            let end = at + i64::from(len) * MINUTE + MINUTE;
            let d =
                match kind % 5 {
                    0 => {
                        let b = auto(n, m, at).confirmed(at + MINUTE / 2);
                        if flag { b.resolved(end) } else { b }.detail()
                    }
                    1 => auto(n, m, at).detail(),
                    2 => {
                        let b = manual(n, at, "M", Impact::Major, &[m, ms[(i + 1) % ms.len()]])
                            .update(at + MINUTE, Progress::Monitoring, "watching");
                        if flag {
                            b.resolved_saying(end, "ok")
                        } else {
                            b
                        }
                        .detail()
                    }
                    3 => maintenance(n, at - DAY, "W", &[m], at, end + 3 * DAY).detail(),
                    _ => {
                        w.announcements.push(announcement(
                            n,
                            if flag {
                                Severity::Critical
                            } else {
                                Severity::Info
                            },
                            PageSelector::All,
                        ));
                        continue;
                    }
                };
            w.incidents.push(d);
        }
        w
    }

    proptest! {
        #[test]
        fn summary_is_order_independent(
            spec_in in proptest::collection::vec((0u8..5, 0u32..4000, 0u32..600, any::<bool>()), 1..14),
            health in proptest::collection::vec(0u8..6, 4),
            keys in proptest::collection::vec(any::<u64>(), 14),
        ) {
            let w = world_from(&spec_in, &health);
            let expected = w.json();
            let mut shuffled = World::new(w.spec.clone());
            shuffled.health = w.health.clone();
            shuffled.created = w.created.clone();
            let mut incidents: Vec<(u64, IncidentDetail)> = w
                .incidents
                .iter()
                .cloned()
                .enumerate()
                .map(|(i, mut d)| {
                    d.events.reverse();
                    (keys[i % keys.len()], d)
                })
                .collect();
            incidents.sort_by_key(|(k, _)| *k);
            shuffled.incidents = incidents.into_iter().map(|(_, d)| d).collect();
            let mut announcements = w.announcements.clone();
            announcements.reverse();
            shuffled.announcements = announcements;
            prop_assert_eq!(expected, shuffled.json());
        }
    }
}
