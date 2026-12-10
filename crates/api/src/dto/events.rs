//! Live events (`GET /api/v1/events`). The schemas document the `data` of each event kind as
//! the node's event hub sends it, so clients and SDKs can type events; every field is one the
//! REST read of the same topic already exposes.

use super::incidents::{EventKindDto, IncidentKindDto, LifecycleDto};
use super::node::LivenessDto;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct EventsQuery {
    /// Comma-separated: `health` (needs `monitors:read`), `incidents` (`incidents:read`),
    /// `mesh` (`mesh:read`), `status_pages` (`status_pages:read`), `announcements`
    /// (`announcements:read`). Default: every topic the caller may read.
    pub topics: Option<String>,
    /// The `id` of the last event received, for clients that cannot send `Last-Event-ID`
    /// (the header wins).
    pub last_event_id: Option<String>,
}

/// `monitor.health` (topic `health`): a monitor's name, state, reason, counted or failing
/// changed, or the monitor appeared. The summary of `GET /api/v1/monitors/{id}/health`,
/// without probes.
#[derive(Debug, ToSchema)]
pub struct HealthEvent {
    pub monitor_id: Uuid,
    pub name: String,
    /// `operational`, `degraded`, `down`, `unknown`, `maintenance` or `paused`.
    pub state: String,
    /// Why the state is `unknown`: `no_observations`, `stale`, `probe_errors`, `partitioned`,
    /// `revision_pending`, `insufficient_data` or `awaiting_first_ping`.
    pub reason: Option<String>,
    /// Fresh verdicts that counted, and how many of them were down.
    pub counted: u16,
    pub failing: u16,
    /// When this node computed the health (RFC 3339).
    pub at: String,
}

/// `monitor.removed` (topic `health`): the monitor is no longer watched (deleted).
#[derive(Debug, ToSchema)]
pub struct MonitorRemovedEvent {
    pub monitor_id: Uuid,
    /// When this node noticed (RFC 3339).
    pub at: String,
}

/// `health.reload` (topic `health`): one health evaluation changed more than 128 monitors (a
/// node joined or left, say), so they are not sent one by one; fetch the health list again
/// (`GET /api/v1/monitors/health`).
#[derive(Debug, ToSchema)]
pub struct HealthReloadEvent {}

/// `incident.changed` (topic `incidents`): the incident gained events (a note that leaves its
/// state as it was included). Read it with `GET /api/v1/incidents/{id}`.
#[derive(Debug, ToSchema)]
pub struct IncidentChangedEvent {
    pub incident_id: Uuid,
    pub kind: IncidentKindDto,
    /// The monitor of an automatic incident.
    pub monitor_id: Option<Uuid>,
    /// As the incident's `lifecycle` reads at the time of the event: a maintenance window that
    /// is cancelled is `resolved`. A window that ends by the clock emits no event, so a stream
    /// never says `resolved` for it; read its `phase` or `lifecycle` from the incident.
    pub lifecycle: LifecycleDto,
    /// The kinds of the events it gained, each once, in the order they apply (every kind of
    /// its history when the incident has just become readable on this node).
    pub new_event_kinds: Vec<EventKindDto>,
}

/// `incidents.reload` (topic `incidents`): this node missed incident changes; fetch the
/// incident list again.
#[derive(Debug, ToSchema)]
pub struct IncidentsReloadEvent {}

/// `mesh.member` (topic `mesh`): a peer's liveness changed, it appeared in this node's view
/// (`previous` is null) or it left the view (`liveness` is null).
#[derive(Debug, ToSchema)]
pub struct MeshMemberEvent {
    /// The peer's node id, as in `GET /api/v1/mesh`.
    pub id: Uuid,
    pub name: String,
    pub region: String,
    pub liveness: Option<LivenessDto>,
    pub previous: Option<LivenessDto>,
}

/// `mesh.local` (topic `mesh`): this node's own storage reads started or stopped failing
/// (`local_isolated` in `GET /api/v1/mesh`).
#[derive(Debug, ToSchema)]
pub struct MeshLocalEvent {
    pub isolated: bool,
}

/// `status_page.changed`: a document or meaningful public-state change (not uptime alone).
#[derive(Debug, ToSchema)]
pub struct StatusPageChangedEvent {
    pub id: Uuid,
    pub slug: String,
    pub public: bool,
    pub overall: super::status_pages::OverallStateDto,
    pub etag: Uuid,
    pub at: String,
}
#[derive(Debug, ToSchema)]
pub struct StatusPageRemovedEvent {
    pub id: Uuid,
    pub at: String,
}
#[derive(Debug, ToSchema)]
pub struct StatusPagesReloadEvent {}
/// `announcement.changed`: a new document version or a clock-driven transition.
#[derive(Debug, ToSchema)]
pub struct AnnouncementChangedEvent {
    pub id: Uuid,
    pub state: super::announcements::AnnouncementStateDto,
    pub severity: super::announcements::SeverityDto,
    pub at: String,
}
#[derive(Debug, ToSchema)]
pub struct AnnouncementRemovedEvent {
    pub id: Uuid,
    pub at: String,
}
#[derive(Debug, ToSchema)]
pub struct AnnouncementsReloadEvent {}
