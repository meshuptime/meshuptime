//! Notification channels. A channel names the secrets it needs by reference (`url_ref`,
//! `secret_ref`); the secrets themselves stay in files on the nodes that deliver, so nothing
//! here can carry one.

use super::rfc3339;
use meshuptime_application::ChannelView;
use meshuptime_domain::ids::MonitorId;
use meshuptime_domain::notify::{ChannelSpec, ChannelTarget, MonitorSelector, NotifyOn};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Where a channel delivers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum ChannelTargetDto {
    /// A signed JSON POST.
    Webhook {
        /// `http` or `https` URL without credentials (at most 2000 characters). Not a
        /// secret: it is replicated and shown.
        #[schema(max_length = 2000)]
        url: String,
        /// Names the node-local secret that signs requests (HMAC-SHA256), when set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(pattern = "^[a-z0-9][a-z0-9_-]{0,63}$")]
        secret_ref: Option<String>,
    },
    /// Delivers to the Slack webhook that the node-local secret `url_ref` holds.
    Slack {
        #[schema(pattern = "^[a-z0-9][a-z0-9_-]{0,63}$")]
        url_ref: String,
    },
    /// Delivers to the Discord webhook that the node-local secret `url_ref` holds.
    Discord {
        #[schema(pattern = "^[a-z0-9][a-z0-9_-]{0,63}$")]
        url_ref: String,
    },
    /// Delivers by email through the SMTP settings of the delivering node.
    Email {
        /// 1–10 distinct addresses.
        #[schema(min_items = 1, max_items = 10)]
        to: Vec<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum AllMonitors {
    #[serde(rename = "all")]
    All,
}

/// Which monitors a channel hears about: the string `all`, or a list of monitor ids.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum MonitorSelectorDto {
    All(AllMonitors),
    /// 1–100 distinct monitors.
    Only(Vec<Uuid>),
}

/// What a channel can subscribe to (`test` notifications are always delivered).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelEventDto {
    Opened,
    Resolved,
    Reopened,
    Acknowledged,
    Updated,
    Maintenance,
    /// An announcement's first publication (when it has `notify`). Not a default, and the
    /// channel's `monitors` do not narrow it: announcements are about pages.
    Announcement,
}

impl From<ChannelEventDto> for NotifyOn {
    fn from(e: ChannelEventDto) -> Self {
        match e {
            ChannelEventDto::Opened => NotifyOn::Opened,
            ChannelEventDto::Resolved => NotifyOn::Resolved,
            ChannelEventDto::Reopened => NotifyOn::Reopened,
            ChannelEventDto::Acknowledged => NotifyOn::Acknowledged,
            ChannelEventDto::Updated => NotifyOn::Updated,
            ChannelEventDto::Maintenance => NotifyOn::Maintenance,
            ChannelEventDto::Announcement => NotifyOn::Announcement,
        }
    }
}

fn channel_event(on: NotifyOn) -> Option<ChannelEventDto> {
    Some(match on {
        NotifyOn::Opened => ChannelEventDto::Opened,
        NotifyOn::Resolved => ChannelEventDto::Resolved,
        NotifyOn::Reopened => ChannelEventDto::Reopened,
        NotifyOn::Acknowledged => ChannelEventDto::Acknowledged,
        NotifyOn::Updated => ChannelEventDto::Updated,
        NotifyOn::Maintenance => ChannelEventDto::Maintenance,
        NotifyOn::Announcement => ChannelEventDto::Announcement,
        NotifyOn::Test => return None,
    })
}

fn default_enabled() -> bool {
    true
}

fn default_events() -> Vec<ChannelEventDto> {
    meshuptime_domain::notify::default_events()
        .into_iter()
        .filter_map(channel_event)
        .collect()
}

/// A channel's configuration, as written by clients (POST and PUT replace it entirely).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelWrite {
    /// 1–100 characters, no control characters.
    #[schema(min_length = 1, max_length = 100)]
    pub name: String,
    /// A disabled channel receives nothing but test notifications.
    #[serde(default = "default_enabled")]
    #[schema(default = true)]
    pub enabled: bool,
    pub target: ChannelTargetDto,
    pub monitors: MonitorSelectorDto,
    /// What the channel hears about: distinct, at least one. Default: opened, resolved,
    /// reopened, maintenance.
    #[serde(default = "default_events")]
    #[schema(min_items = 1)]
    pub events: Vec<ChannelEventDto>,
}

impl From<ChannelWrite> for ChannelSpec {
    fn from(w: ChannelWrite) -> Self {
        ChannelSpec {
            name: w.name,
            enabled: w.enabled,
            target: match w.target {
                ChannelTargetDto::Webhook { url, secret_ref } => {
                    ChannelTarget::Webhook { url, secret_ref }
                }
                ChannelTargetDto::Slack { url_ref } => ChannelTarget::Slack { url_ref },
                ChannelTargetDto::Discord { url_ref } => ChannelTarget::Discord { url_ref },
                ChannelTargetDto::Email { to } => ChannelTarget::Email { to },
            },
            monitors: match w.monitors {
                MonitorSelectorDto::All(_) => MonitorSelector::All,
                MonitorSelectorDto::Only(ids) => {
                    MonitorSelector::Only(ids.into_iter().map(MonitorId::from_uuid).collect())
                }
            },
            events: w.events.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<&ChannelSpec> for ChannelWrite {
    fn from(s: &ChannelSpec) -> Self {
        ChannelWrite {
            name: s.name.clone(),
            enabled: s.enabled,
            target: match &s.target {
                ChannelTarget::Webhook { url, secret_ref } => ChannelTargetDto::Webhook {
                    url: url.clone(),
                    secret_ref: secret_ref.clone(),
                },
                ChannelTarget::Slack { url_ref } => ChannelTargetDto::Slack {
                    url_ref: url_ref.clone(),
                },
                ChannelTarget::Discord { url_ref } => ChannelTargetDto::Discord {
                    url_ref: url_ref.clone(),
                },
                ChannelTarget::Email { to } => ChannelTargetDto::Email { to: to.clone() },
            },
            monitors: match &s.monitors {
                MonitorSelector::All => MonitorSelectorDto::All(AllMonitors::All),
                MonitorSelector::Only(ids) => {
                    MonitorSelectorDto::Only(ids.iter().map(MonitorId::as_uuid).collect())
                }
            },
            events: s.events.iter().copied().filter_map(channel_event).collect(),
        }
    }
}

/// A channel as this node currently sees it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct ChannelResponse {
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub target: ChannelTargetDto,
    pub monitors: MonitorSelectorDto,
    pub events: Vec<ChannelEventDto>,
    /// Identifies the current version: send it (as the quoted `ETag` header shows it, or
    /// bare) in `If-Match` to replace or delete safely.
    pub etag: Uuid,
    pub created_at: String,
    pub updated_at: String,
    /// Nodes that can deliver this channel (they hold the secrets it names, or have SMTP
    /// for email), as last published. A listed node can still skip it when its own record
    /// is stale; an empty list means no node can deliver it right now.
    pub deliverable_by: Vec<Uuid>,
}

impl From<&ChannelView> for ChannelResponse {
    fn from(v: &ChannelView) -> Self {
        let config = ChannelWrite::from(&v.spec);
        ChannelResponse {
            id: v.id.as_uuid(),
            name: config.name,
            enabled: config.enabled,
            target: config.target,
            monitors: config.monitors,
            events: config.events,
            etag: v.etag.as_uuid(),
            created_at: rfc3339(v.created_at),
            updated_at: rfc3339(v.updated_at),
            deliverable_by: v.deliverable_by.iter().map(|n| n.as_uuid()).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct ChannelPage {
    pub items: Vec<ChannelResponse>,
    /// Pass as `cursor` to get the next page; absent on the last page.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListChannelsQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

/// A test notification that was queued.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct NotificationQueued {
    /// Find it in `GET /api/v1/notifications`.
    pub notification_id: String,
}
