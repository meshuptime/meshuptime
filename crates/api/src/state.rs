use crate::auth::{SESSION_COOKIE_DEV, SESSION_COOKIE_SECURE};
use crate::{AuthLimiters, EventStreams, HttpSettings, ReadinessProvider};
use axum::extract::FromRef;
use ipnet::IpNet;
use meshuptime_application::{
    AnnouncementService, AuthService, ChannelService, Clock, EventHub, IncidentService,
    MeshAdminService, MeshViewProvider, MonitorService, MonitoringService, NodeService,
    NotificationService, PageRenderer, SetupService, StatusPageService, UserService,
};
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::time::TimestampMs;
use std::sync::Arc;
use std::time::Duration;

/// Static facts about this process, reported by `/api/v1/system`.
#[derive(Clone, Debug)]
pub struct SystemInfo {
    pub cluster_id: Option<uuid::Uuid>,
    pub app_version: String,
    pub git_sha: String,
    pub schema_version: u32,
    /// The pinned Corrosion release.
    pub corrosion_pin: String,
    pub started_at: TimestampMs,
    pub node_name: String,
    pub region: String,
    /// `standalone` or `mesh`.
    pub mesh_mode: String,
}

/// HTTP-side auth settings (config `auth.session`, `http.trusted_proxies`).
#[derive(Clone, Debug)]
pub struct AuthHttpSettings {
    /// `Secure` + `__Host-` session cookie; off only for plain-HTTP development.
    pub cookie_secure: bool,
    pub session_ttl: Duration,
    /// Proxies whose `X-Forwarded-For` is honoured for the client address.
    pub trusted_proxies: Vec<IpNet>,
}

impl AuthHttpSettings {
    pub fn cookie_name(&self) -> &'static str {
        if self.cookie_secure {
            SESSION_COOKIE_SECURE
        } else {
            SESSION_COOKIE_DEV
        }
    }
}

/// Everything the product API needs.
#[derive(Clone)]
pub struct AppState {
    pub monitors: Arc<MonitorService>,
    /// Incidents and maintenance windows, read from the projection.
    pub incidents: Arc<IncidentService>,
    pub channels: Arc<ChannelService>,
    pub notifications: Arc<NotificationService>,
    /// Status page configuration (`/api/v1/status-pages`).
    pub status_pages: Arc<StatusPageService>,
    /// This node's status page theme: the HTML preview and its assets (design D23).
    pub renderer: Arc<dyn PageRenderer>,
    /// Announcements (`/api/v1/announcements`).
    pub announcements: Arc<AnnouncementService>,
    /// Where maintenance windows stand "now".
    pub clock: Arc<dyn Clock>,
    /// Health, this node's history, and heartbeats.
    pub monitoring: Arc<MonitoringService>,
    pub nodes: Arc<NodeService>,
    pub mesh: Arc<dyn MeshViewProvider>,
    /// Admitting and revoking nodes; answers `mesh-not-managed` unless this node manages its
    /// mesh (orchestration).
    pub mesh_admin: Arc<MeshAdminService>,
    pub readiness: Arc<dyn ReadinessProvider>,
    pub system: Arc<SystemInfo>,
    pub auth: Arc<AuthService>,
    pub users: Arc<UserService>,
    /// First-run setup with the bootstrap token (`POST /api/v1/setup`).
    pub setup: Arc<SetupService>,
    pub auth_http: Arc<AuthHttpSettings>,
    pub limiters: Arc<AuthLimiters>,
    /// This node's live events (`GET /api/v1/events`).
    pub events: Arc<EventHub>,
    /// The open event streams: their limits, timings and slots; closed at shutdown.
    pub streams: Arc<EventStreams>,
    pub node_id: NodeId,
    pub settings: HttpSettings,
    pub docs_enabled: bool,
}

impl FromRef<AppState> for Arc<dyn ReadinessProvider> {
    fn from_ref(s: &AppState) -> Self {
        s.readiness.clone()
    }
}
