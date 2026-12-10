//! Application services (spec §5): the use cases behind the API, written against the storage
//! traits and small ports (clock, id generation, the mesh view) so they test without I/O.

mod auth;
mod channels;
mod compaction;
mod config_docs;
mod errors;
mod events;
mod idempotency;
mod incidents;
mod locks;
mod mesh_admin;
mod monitoring;
mod monitors;
mod nodes;
mod notifications;
mod ports;
mod schedule;
mod status_pages;
mod watcher;

pub use auth::{
    AUTH_COMPACTION_BUDGET, AuditContext, AuditLabels, AuthCompactionReport, AuthCompactor,
    AuthCore, AuthDeps, AuthService, AuthSettings, AuthVia, CEREMONY_CAPACITY, CEREMONY_TTL,
    CeremonyStart, EnrollmentIssued, EnrollmentStart, NewToken, NewUser, PasskeyView, Principal,
    SessionIssued, SetupOutcome, SetupService, TokenKind, TokenPrincipal, TokenView, UserCreated,
    UserPatch, UserPrincipal, UserService, UserView, parse_token_cursor, spawn_auth_compaction,
};
pub use channels::{load_channel_events, load_live_channels};
pub use compaction::{COMPACTION_BUDGET, spawn_compaction};
pub use config_docs::{ConfigDocs, DocCreated, DocSpec, LiveDoc};
pub use errors::{AppError, ConflictItem};
pub use events::{
    EVENT_CLIENT_QUEUE, EVENT_RING_CAPACITY, Event, EventHub, EventId, HEALTH_RELOAD_ABOVE, Item,
    MESH_POLL, Subscription, Topic, health_source, incident_source, mesh_source,
};
pub use idempotency::{
    CONFIG_DOC_EVENT_ID_NAMESPACE, CONFIG_DOC_ID_NAMESPACE, INCIDENT_EVENT_ID_NAMESPACE,
    INCIDENT_ID_NAMESPACE, MONITOR_ID_NAMESPACE, RequestContext, TEST_REQUEST_ID_NAMESPACE,
    USER_ID_NAMESPACE, keyed_config_doc_event_id, keyed_config_doc_id, keyed_incident_event_id,
    keyed_incident_id, keyed_monitor_id, keyed_test_request_id, keyed_user_id, op_id,
};
pub use incidents::{
    FULL_RELOAD_MS, IncidentCreated, IncidentDetail, IncidentFilter, IncidentListItem,
    IncidentOrder, IncidentPosition, IncidentProjection, IncidentService, IncidentSummary,
    IncidentTouched, LifecycleFilter, NewIncident, NewMaintenance, NewUpdate, OVERLAP_MS,
};
pub use locks::KeyedLocks;
pub use mesh_admin::{
    IssuedPackage, MAX_PACKAGE_TTL, MemberView, MembershipView, MeshAdmin, MeshAdminError,
    MeshAdminService, ReachablePeer,
};
pub use monitoring::{
    HEARTBEAT_TOKEN_PREFIX, LivenessSource, MaintenanceSource, MonitorHealthView, MonitorSummary,
    MonitoringService, liveness_from_mesh, no_maintenance,
};
pub use monitors::{MonitorFilter, MonitorService, MonitorView};
pub use nodes::{NodeDetail, NodeService};
pub use notifications::{
    ChannelCreated, ChannelService, ChannelView, NotificationFilter, NotificationOrder,
    NotificationPosition, NotificationService, NotificationState, NotificationView, TestQueued,
};
pub use ports::{
    CandidateSource, Clock, IdGenerator, MeshViewProvider, ReadinessProvider, SystemClock,
    UuidV7Ids,
};
pub use schedule::{NodeRef, ScheduleView, Window};
pub use status_pages::{
    AnnouncementCreated, AnnouncementFilter, AnnouncementOrder, AnnouncementPosition,
    AnnouncementProblem, AnnouncementProblemCode, AnnouncementService, AnnouncementView,
    AnnouncementsSummary, BOARD_COALESCE, BOARD_TICK, BoardStats, CATALOG_POLL, CATALOG_RELOAD_MS,
    CREATED_RETRY_MS, CatalogPages, OverallCounts, PageComponentView, PageLabel, PageProblem,
    PageProblemCode, PageRenderer, PageSectionView, PageSize, PageSnapshot, PageUrls,
    PreviewConflict, PreviewLinks, RenderFailed, SortOrder, StatusBoard, StatusCatalog,
    StatusPageCreated, StatusPageFilter, StatusPageKey, StatusPagePosition, StatusPagePreview,
    StatusPageService, StatusPageSort, StatusPageView, StatusPagesSummary, ThemeAsset,
};
pub use watcher::{HealthSnapshot, HealthWatcher, WatchedHealth};
