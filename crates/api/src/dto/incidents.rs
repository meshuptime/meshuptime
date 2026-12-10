//! Incidents as the API shows them: automatic, manual and maintenance, with their events.

use super::notifications::ListOrderDto;
use super::rfc3339;
use crate::ApiError;
use meshuptime_application::{
    IncidentFilter, IncidentOrder, IncidentSummary, LifecycleFilter, NewIncident, NewUpdate,
};
use meshuptime_domain::ids::MonitorId;
use meshuptime_domain::incident::{
    Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, IncidentState,
    Lifecycle, MaintenancePhase, Progress, ResolvedBy, effective_lifecycle, latest_message,
    maintenance_phase,
};
use meshuptime_domain::time::TimestampMs;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IncidentKindDto {
    /// Opened by the monitor's owning node when it saw an outage.
    Auto,
    /// Opened by a person.
    Manual,
    /// A scheduled maintenance window.
    Maintenance,
}

impl From<IncidentKindDto> for IncidentKind {
    fn from(k: IncidentKindDto) -> Self {
        match k {
            IncidentKindDto::Auto => IncidentKind::Auto,
            IncidentKindDto::Manual => IncidentKind::Manual,
            IncidentKindDto::Maintenance => IncidentKind::Maintenance,
        }
    }
}

impl From<IncidentKind> for IncidentKindDto {
    fn from(k: IncidentKind) -> Self {
        match k {
            IncidentKind::Auto => IncidentKindDto::Auto,
            IncidentKind::Manual => IncidentKindDto::Manual,
            IncidentKind::Maintenance => IncidentKindDto::Maintenance,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImpactDto {
    Minor,
    Major,
    Critical,
}

impl From<ImpactDto> for Impact {
    fn from(i: ImpactDto) -> Self {
        match i {
            ImpactDto::Minor => Impact::Minor,
            ImpactDto::Major => Impact::Major,
            ImpactDto::Critical => Impact::Critical,
        }
    }
}

impl From<Impact> for ImpactDto {
    fn from(i: Impact) -> Self {
        match i {
            Impact::Minor => ImpactDto::Minor,
            Impact::Major => ImpactDto::Major,
            Impact::Critical => ImpactDto::Critical,
        }
    }
}

/// Where the people handling an incident say it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProgressDto {
    Investigating,
    Identified,
    Monitoring,
}

impl From<ProgressDto> for Progress {
    fn from(p: ProgressDto) -> Self {
        match p {
            ProgressDto::Investigating => Progress::Investigating,
            ProgressDto::Identified => Progress::Identified,
            ProgressDto::Monitoring => Progress::Monitoring,
        }
    }
}

impl From<Progress> for ProgressDto {
    fn from(p: Progress) -> Self {
        match p {
            Progress::Investigating => ProgressDto::Investigating,
            Progress::Identified => ProgressDto::Identified,
            Progress::Monitoring => ProgressDto::Monitoring,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleDto {
    /// Detected but not yet confirmed (automatic incidents only; no notifications yet).
    Provisional,
    Open,
    Resolved,
    /// A duplicate of another incident (see `merged_into`).
    Merged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedByDto {
    Auto,
    User,
}

impl From<ResolvedBy> for ResolvedByDto {
    fn from(r: ResolvedBy) -> Self {
        match r {
            ResolvedBy::Auto => ResolvedByDto::Auto,
            ResolvedBy::User => ResolvedByDto::User,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PhaseDto {
    Scheduled,
    InProgress,
    Completed,
    Cancelled,
}

impl From<MaintenancePhase> for PhaseDto {
    fn from(p: MaintenancePhase) -> Self {
        match p {
            MaintenancePhase::Scheduled => PhaseDto::Scheduled,
            MaintenancePhase::InProgress => PhaseDto::InProgress,
            MaintenancePhase::Completed => PhaseDto::Completed,
            MaintenancePhase::Cancelled => PhaseDto::Cancelled,
        }
    }
}

impl PhaseDto {
    /// The phases of a comma-separated `phase` filter.
    fn parse_list(list: &str) -> Result<Vec<MaintenancePhase>, ApiError> {
        list.split(',')
            .map(|p| match p {
                "scheduled" => Ok(MaintenancePhase::Scheduled),
                "in_progress" => Ok(MaintenancePhase::InProgress),
                "completed" => Ok(MaintenancePhase::Completed),
                "cancelled" => Ok(MaintenancePhase::Cancelled),
                other => Err(ApiError::InvalidRequest(format!(
                    "unknown phase `{other}`; use scheduled, in_progress, completed or cancelled, comma-separated"
                ))),
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct Acknowledgement {
    /// The principal that acknowledged.
    pub by: String,
    /// When (the event's ordering clock, within a few milliseconds of the acknowledgement).
    pub at: String,
}

/// A maintenance window.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct WindowDto {
    pub starts_at: String,
    pub ends_at: String,
}

/// An incident as this node currently sees it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct IncidentResponse {
    pub id: Uuid,
    pub kind: IncidentKindDto,
    /// The monitor an automatic incident watches.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_id: Option<Uuid>,
    /// Absent for automatic incidents: show the monitor's name instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub impact: Option<ImpactDto>,
    /// For a maintenance window, as of now: `resolved` once its phase is `completed` or
    /// `cancelled`, `open` before.
    pub lifecycle: LifecycleDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<ProgressDto>,
    /// The monitors the incident concerns (an automatic incident's one monitor included).
    pub monitors: Vec<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acknowledged: Option<Acknowledgement>,
    /// When the incident was first created.
    pub opened_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<String>,
    /// For a maintenance window that is over: the end of its window, or when it was cancelled (the cancel's
    /// ordering clock, within a few milliseconds of its event's `at`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<ResolvedByDto>,
    /// Maintenance only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowDto>,
    /// Maintenance only: where the window stands now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<PhaseDto>,
    /// The incident this one was merged into. A merged duplicate keeps what it went through on
    /// its own (`confirmed_at`, `acknowledged`, `resolved_at`…): it may have been announced
    /// before the merge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<Uuid>,
    /// The latest word: the message of the newest `opened`, `update` or `scheduled` event (in
    /// the order of `events`). A new maintenance window replaces it with its own, or none; the
    /// note of a resolve or a reopen is not one. Absent when that event has no message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl IncidentResponse {
    pub fn new(
        identity: &IncidentIdentity,
        state: &IncidentState,
        message: Option<&str>,
        now: TimestampMs,
    ) -> Self {
        let monitors: Vec<Uuid> = match identity.monitor_id {
            Some(m) if state.monitors.is_empty() => vec![m.as_uuid()],
            _ => state.monitors.iter().map(MonitorId::as_uuid).collect(),
        };
        let maintenance = identity.kind == IncidentKind::Maintenance;
        let (lifecycle, resolved_at) = effective_lifecycle(state, identity.kind, now);
        IncidentResponse {
            id: identity.incident_id.as_uuid(),
            kind: identity.kind.into(),
            monitor_id: identity.monitor_id.map(|m| m.as_uuid()),
            title: (!state.title.is_empty()).then(|| state.title.clone()),
            impact: state.impact.map(Into::into),
            lifecycle: match lifecycle {
                Lifecycle::Provisional => LifecycleDto::Provisional,
                Lifecycle::Open => LifecycleDto::Open,
                Lifecycle::Resolved => LifecycleDto::Resolved,
                Lifecycle::Merged { .. } => LifecycleDto::Merged,
            },
            progress: state.progress.map(Into::into),
            monitors,
            acknowledged: state
                .acknowledged
                .as_ref()
                .map(|(by, clock)| Acknowledgement {
                    by: by.as_str().to_string(),
                    at: rfc3339(TimestampMs(clock.0)),
                }),
            opened_at: rfc3339(identity.opened_at),
            detected_at: state.detected_at.map(rfc3339),
            confirmed_at: state.confirmed_at.map(rfc3339),
            resolved_at: resolved_at.map(rfc3339),
            resolved_by: state.resolved_by.map(Into::into),
            window: state.window.map(|w| WindowDto {
                starts_at: rfc3339(w.starts_at),
                ends_at: rfc3339(w.ends_at),
            }),
            phase: if maintenance {
                maintenance_phase(state, now).map(Into::into)
            } else {
                None
            },
            merged_into: match state.lifecycle {
                Lifecycle::Merged { into } => Some(into.as_uuid()),
                _ => None,
            },
            message: message.map(str::to_string),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventKindDto {
    /// The owning node saw the monitor go down (automatic incidents).
    Detected,
    Confirmed,
    Opened,
    Update,
    Acknowledged,
    Resolved,
    Reopened,
    Merged,
    Scheduled,
    Cancelled,
}

/// One entry of an incident's history. Which of the optional fields are present depends on
/// `kind`; probe messages never appear.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct IncidentEventResponse {
    pub id: Uuid,
    pub kind: EventKindDto,
    /// When the event was written.
    pub at: String,
    pub author_principal: String,
    pub author_node_id: Uuid,
    /// `opened`, `scheduled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `opened`, `update`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub impact: Option<ImpactDto>,
    /// `opened`, `update`, `scheduled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitors: Option<Vec<Uuid>>,
    /// `opened`, `update`, `resolved`, `reopened`, `scheduled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// `update`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<ProgressDto>,
    /// `detected`: the health state the owner saw (`down`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// `detected`: why (`rule_met`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `resolved`, `reopened`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<ResolvedByDto>,
    /// `merged`: the incident this one became part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub into: Option<Uuid>,
    /// `scheduled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<String>,
    /// `scheduled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<String>,
}

fn uuids(ids: &[MonitorId]) -> Vec<Uuid> {
    ids.iter().map(MonitorId::as_uuid).collect()
}

impl From<&IncidentEvent> for IncidentEventResponse {
    fn from(e: &IncidentEvent) -> Self {
        let mut r = IncidentEventResponse {
            id: e.event_id.as_uuid(),
            kind: EventKindDto::Detected,
            at: rfc3339(e.created_at),
            author_principal: e.author.principal.as_str().to_string(),
            author_node_id: e.author.node_id.as_uuid(),
            title: None,
            impact: None,
            monitors: None,
            message: None,
            progress: None,
            state: None,
            reason: None,
            by: None,
            into: None,
            starts_at: None,
            ends_at: None,
        };
        match &e.change {
            IncidentChange::Detected(d) => {
                r.kind = EventKindDto::Detected;
                r.state = Some(d.state.clone());
                r.reason = Some(d.reason.clone());
            }
            IncidentChange::Confirmed => r.kind = EventKindDto::Confirmed,
            IncidentChange::Opened(o) => {
                r.kind = EventKindDto::Opened;
                r.title = Some(o.title.clone());
                r.impact = Some(o.impact.into());
                r.monitors = Some(uuids(&o.monitors));
                r.message = o.message.clone();
            }
            IncidentChange::Update(u) => {
                r.kind = EventKindDto::Update;
                r.progress = Some(u.status.into());
                r.message = Some(u.message.clone());
                r.impact = u.impact.map(Into::into);
                r.monitors = u.monitors.as_deref().map(uuids);
            }
            IncidentChange::Acknowledged => r.kind = EventKindDto::Acknowledged,
            IncidentChange::Resolved(x) => {
                r.kind = EventKindDto::Resolved;
                r.by = Some(x.by.into());
                r.message = x.message.clone();
            }
            IncidentChange::Reopened(x) => {
                r.kind = EventKindDto::Reopened;
                r.by = Some(x.by.into());
                r.message = x.message.clone();
            }
            IncidentChange::Merged(m) => {
                r.kind = EventKindDto::Merged;
                r.into = Some(m.into.as_uuid());
            }
            IncidentChange::Scheduled(s) => {
                r.kind = EventKindDto::Scheduled;
                r.title = Some(s.title.clone());
                r.monitors = Some(uuids(&s.monitors));
                r.message = s.message.clone();
                r.starts_at = Some(rfc3339(TimestampMs(s.starts_at_ms)));
                r.ends_at = Some(rfc3339(TimestampMs(s.ends_at_ms)));
            }
            IncidentChange::Cancelled => r.kind = EventKindDto::Cancelled,
        }
        r
    }
}

/// An incident with its events, oldest first.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct IncidentDetailResponse {
    #[serde(flatten)]
    pub incident: IncidentResponse,
    pub events: Vec<IncidentEventResponse>,
}

impl IncidentDetailResponse {
    pub fn new(detail: &meshuptime_application::IncidentDetail, now: TimestampMs) -> Self {
        IncidentDetailResponse {
            incident: IncidentResponse::new(
                &detail.identity,
                &detail.state,
                latest_message(&detail.events),
                now,
            ),
            events: detail.events.iter().map(Into::into).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct IncidentPage {
    pub items: Vec<IncidentResponse>,
    /// Pass as `cursor` to get the next page; absent on the last page.
    pub next_cursor: Option<String>,
}

/// A manual incident.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IncidentOpen {
    /// 1–200 characters, no control characters.
    #[schema(min_length = 1, max_length = 200)]
    pub title: String,
    pub impact: ImpactDto,
    /// The affected monitors: 1–20, distinct, all existing.
    #[schema(min_items = 1, max_items = 20)]
    pub monitors: Vec<Uuid>,
    /// 1–1500 characters; line breaks allowed.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 1500)]
    pub message: Option<String>,
}

impl From<IncidentOpen> for NewIncident {
    fn from(o: IncidentOpen) -> Self {
        NewIncident {
            title: o.title,
            impact: o.impact.into(),
            monitors: o.monitors.into_iter().map(MonitorId::from_uuid).collect(),
            message: o.message,
        }
    }
}

/// A status update on an incident.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IncidentUpdateWrite {
    pub progress: ProgressDto,
    /// 1–1500 characters; line breaks allowed.
    #[schema(min_length = 1, max_length = 1500)]
    pub message: String,
    /// A new impact, when it changed.
    #[serde(default)]
    pub impact: Option<ImpactDto>,
    /// A new set of affected monitors (replaces the old one), when it changed.
    #[serde(default)]
    #[schema(min_items = 1, max_items = 20)]
    pub monitors: Option<Vec<Uuid>>,
}

impl From<IncidentUpdateWrite> for NewUpdate {
    fn from(u: IncidentUpdateWrite) -> Self {
        NewUpdate {
            status: u.progress.into(),
            message: u.message,
            impact: u.impact.map(Into::into),
            monitors: u
                .monitors
                .map(|m| m.into_iter().map(MonitorId::from_uuid).collect()),
        }
    }
}

/// The optional note of a resolution or a reopening.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IncidentNote {
    /// 1–1500 characters; line breaks allowed.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 1500)]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IncidentStateQuery {
    /// Provisional and open.
    #[default]
    Open,
    Resolved,
    All,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListIncidentsQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page, listed in the same `order`.
    pub cursor: Option<String>,
    /// `oldest` first (default) or `newest` first, by opening time then id.
    pub order: Option<ListOrderDto>,
    /// `open` (default; provisional and open), `resolved` or `all`. A maintenance window that
    /// has ended or was cancelled is resolved, as its `lifecycle` says.
    pub state: Option<IncidentStateQuery>,
    /// Maintenance windows in these phases now (comma-separated: `scheduled`, `in_progress`,
    /// `completed`, `cancelled`). Incidents that are not maintenance windows never match. Without
    /// `state`, a `phase` filter looks at every lifecycle (`state=all`).
    pub phase: Option<String>,
    pub kind: Option<IncidentKindDto>,
    /// Incidents of, or naming, this monitor.
    pub monitor: Option<Uuid>,
    /// Include incidents merged into another (default false).
    pub include_merged: Option<bool>,
}

impl From<ListOrderDto> for IncidentOrder {
    fn from(o: ListOrderDto) -> Self {
        match o {
            ListOrderDto::Oldest => IncidentOrder::Oldest,
            ListOrderDto::Newest => IncidentOrder::Newest,
        }
    }
}

impl ListIncidentsQuery {
    pub fn order(&self) -> IncidentOrder {
        self.order.unwrap_or_default().into()
    }

    /// The filter these parameters ask for; an unknown phase is a bad request.
    pub fn filter(&self) -> Result<IncidentFilter, ApiError> {
        Ok(IncidentFilter {
            lifecycle: match self.state.unwrap_or(if self.phase.is_some() {
                IncidentStateQuery::All
            } else {
                IncidentStateQuery::Open
            }) {
                IncidentStateQuery::Open => LifecycleFilter::Open,
                IncidentStateQuery::Resolved => LifecycleFilter::Resolved,
                IncidentStateQuery::All => LifecycleFilter::All,
            },
            kind: self.kind.map(Into::into),
            monitor: self.monitor.map(MonitorId::from_uuid),
            include_merged: self.include_merged.unwrap_or(false),
            phases: self
                .phase
                .as_deref()
                .map(PhaseDto::parse_list)
                .transpose()?
                .unwrap_or_default(),
            order: self.order(),
        })
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct IncidentSummaryQuery {
    /// Count only incidents of, or naming, this monitor.
    pub monitor: Option<Uuid>,
}

/// Open incidents by impact. Incidents without an impact (automatic ones no update gave one,
/// and maintenance windows) count as `none`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ImpactCounts {
    pub critical: u32,
    pub major: u32,
    pub minor: u32,
    pub none: u32,
}

/// Open incidents by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct KindCounts {
    pub auto: u32,
    pub manual: u32,
    /// Maintenance windows not yet over (scheduled or in progress).
    pub maintenance: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct OpenIncidentCounts {
    /// Incidents the default listing (`state=open`, merged left out) would return.
    pub total: u32,
    pub by_impact: ImpactCounts,
    pub by_kind: KindCounts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct MaintenanceCounts {
    /// Windows that have not started.
    pub scheduled: u32,
    /// Windows under way.
    pub in_progress: u32,
}

/// Counts for an incident header, computed on this node as of now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct IncidentSummaryResponse {
    pub open: OpenIncidentCounts,
    pub maintenance: MaintenanceCounts,
}

impl From<IncidentSummary> for IncidentSummaryResponse {
    fn from(s: IncidentSummary) -> Self {
        IncidentSummaryResponse {
            open: OpenIncidentCounts {
                total: s.open,
                by_impact: ImpactCounts {
                    critical: s.critical,
                    major: s.major,
                    minor: s.minor,
                    none: s.none,
                },
                by_kind: KindCounts {
                    auto: s.auto,
                    manual: s.manual,
                    maintenance: s.maintenance,
                },
            },
            maintenance: MaintenanceCounts {
                scheduled: s.scheduled,
                in_progress: s.in_progress,
            },
        }
    }
}
