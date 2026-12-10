//! Notifications: what was sent (or is being sent) to a channel, and how delivery went.

use super::rfc3339;
use meshuptime_application::{
    NotificationFilter, NotificationOrder, NotificationState, NotificationView,
};
use meshuptime_domain::notify::NotifyOn;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// What happened, as a channel hears it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotifyOnDto {
    Opened,
    Resolved,
    Reopened,
    Acknowledged,
    Updated,
    Maintenance,
    /// An announcement's first publication (channels opt in).
    Announcement,
    /// A test notification (never subscribed to).
    Test,
}

impl From<NotifyOn> for NotifyOnDto {
    fn from(o: NotifyOn) -> Self {
        match o {
            NotifyOn::Opened => NotifyOnDto::Opened,
            NotifyOn::Resolved => NotifyOnDto::Resolved,
            NotifyOn::Reopened => NotifyOnDto::Reopened,
            NotifyOn::Acknowledged => NotifyOnDto::Acknowledged,
            NotifyOn::Updated => NotifyOnDto::Updated,
            NotifyOn::Maintenance => NotifyOnDto::Maintenance,
            NotifyOn::Announcement => NotifyOnDto::Announcement,
            NotifyOn::Test => NotifyOnDto::Test,
        }
    }
}

impl From<NotifyOnDto> for NotifyOn {
    fn from(o: NotifyOnDto) -> Self {
        match o {
            NotifyOnDto::Opened => NotifyOn::Opened,
            NotifyOnDto::Resolved => NotifyOn::Resolved,
            NotifyOnDto::Reopened => NotifyOn::Reopened,
            NotifyOnDto::Acknowledged => NotifyOn::Acknowledged,
            NotifyOnDto::Updated => NotifyOn::Updated,
            NotifyOnDto::Maintenance => NotifyOn::Maintenance,
            NotifyOnDto::Announcement => NotifyOn::Announcement,
            NotifyOnDto::Test => NotifyOn::Test,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotificationStateDto {
    /// Waiting for its first attempt or a retry (see `next_attempt_at`).
    Pending,
    Delivered,
    /// The provider refused it permanently.
    Failed,
    /// Out of attempts.
    Dead,
    /// Not sent: the channel was cooling down after a recent notification.
    Suppressed,
}

impl From<NotificationState> for NotificationStateDto {
    fn from(s: NotificationState) -> Self {
        match s {
            NotificationState::Pending => NotificationStateDto::Pending,
            NotificationState::Delivered => NotificationStateDto::Delivered,
            NotificationState::Failed => NotificationStateDto::Failed,
            NotificationState::Dead => NotificationStateDto::Dead,
            NotificationState::Suppressed => NotificationStateDto::Suppressed,
        }
    }
}

impl From<NotificationStateDto> for NotificationState {
    fn from(s: NotificationStateDto) -> Self {
        match s {
            NotificationStateDto::Pending => NotificationState::Pending,
            NotificationStateDto::Delivered => NotificationState::Delivered,
            NotificationStateDto::Failed => NotificationState::Failed,
            NotificationStateDto::Dead => NotificationState::Dead,
            NotificationStateDto::Suppressed => NotificationState::Suppressed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct NotificationResponse {
    /// 32 lowercase hexadecimal characters.
    pub id: String,
    pub channel_id: Uuid,
    pub on: NotifyOnDto,
    /// The incident an incident's notification is about; absent for a test notification and
    /// an announcement's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incident_id: Option<Uuid>,
    /// The announcement an announcement's notification (`on: announcement`) is about; absent
    /// for every other notification.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub announcement_id: Option<Uuid>,
    pub created_at: String,
    pub state: NotificationStateDto,
    /// Delivery attempts recorded so far, requeues included.
    pub attempts: u32,
    /// What the latest attempt reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_detail: Option<String>,
    /// When a pending notification is next due: the time of the response for one not tried
    /// since it was created or requeued (it goes out at its owner's next pass), else when its
    /// retry's backoff ends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<String>,
}

impl From<&NotificationView> for NotificationResponse {
    fn from(v: &NotificationView) -> Self {
        NotificationResponse {
            id: v.id.to_string(),
            channel_id: v.channel_id.as_uuid(),
            on: v.on.into(),
            incident_id: v.incident_id.map(|i| i.as_uuid()),
            announcement_id: v.announcement_id.map(|a| a.as_uuid()),
            created_at: rfc3339(v.created_at),
            state: v.state.into(),
            attempts: u32::try_from(v.attempts).unwrap_or(u32::MAX),
            last_detail: v.last_detail.clone(),
            next_attempt_at: v.next_attempt_at.map(rfc3339),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct NotificationPage {
    pub items: Vec<NotificationResponse>,
    /// Pass as `cursor` to get the next page; absent on the last page.
    pub next_cursor: Option<String>,
}

/// Which end of a listing comes first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListOrderDto {
    #[default]
    Oldest,
    Newest,
}

impl From<ListOrderDto> for NotificationOrder {
    fn from(o: ListOrderDto) -> Self {
        match o {
            ListOrderDto::Oldest => NotificationOrder::Oldest,
            ListOrderDto::Newest => NotificationOrder::Newest,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListNotificationsQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page, listed in the same `order`.
    pub cursor: Option<String>,
    /// `oldest` first (default) or `newest` first, by creation time then id.
    pub order: Option<ListOrderDto>,
    pub state: Option<NotificationStateDto>,
    /// Only notifications for this channel.
    pub channel: Option<Uuid>,
    /// Only notifications of this event (`test` for test sends, `announcement` for
    /// announcements).
    pub on: Option<NotifyOnDto>,
    /// Only the notifications of this announcement's publication.
    pub announcement: Option<Uuid>,
}

impl From<&ListNotificationsQuery> for NotificationFilter {
    fn from(q: &ListNotificationsQuery) -> Self {
        NotificationFilter {
            state: q.state.map(Into::into),
            channel: q
                .channel
                .map(meshuptime_domain::ids::ConfigDocId::from_uuid),
            on: q.on.map(Into::into),
            announcement: q
                .announcement
                .map(meshuptime_domain::ids::ConfigDocId::from_uuid),
        }
    }
}
