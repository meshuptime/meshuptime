//! Maintenance windows are written here and read as incidents of kind `maintenance`.

use meshuptime_application::NewMaintenance;
use meshuptime_domain::ids::MonitorId;
use serde::de::{Deserializer, Error};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// An RFC 3339 timestamp with a time zone (`2026-12-07T02:00:00Z`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[schema(value_type = String, format = DateTime, example = "2026-12-07T02:00:00Z")]
#[serde(transparent)]
pub struct Instant(i64);

impl Instant {
    /// Milliseconds since the epoch.
    pub fn millis(self) -> i64 {
        self.0
    }
}

impl<'de> Deserialize<'de> for Instant {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        if !text.contains(['T', 't']) {
            return Err(D::Error::custom("not an RFC 3339 timestamp"));
        }
        text.parse::<jiff::Timestamp>()
            .map(|t| Instant(t.as_millisecond()))
            .map_err(|_| D::Error::custom("not an RFC 3339 timestamp"))
    }
}

/// A maintenance window; `PUT` replaces every field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceWrite {
    /// 1–200 characters, no control characters.
    #[schema(min_length = 1, max_length = 200)]
    pub title: String,
    /// The monitors under maintenance: 1–20, distinct, all existing.
    #[schema(min_items = 1, max_items = 20)]
    pub monitors: Vec<Uuid>,
    /// Within one year from now.
    pub starts_at: Instant,
    /// After `starts_at`, at most 30 days later, and in the future.
    pub ends_at: Instant,
    /// 1–1500 characters; line breaks allowed.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 1500)]
    pub message: Option<String>,
}

impl From<MaintenanceWrite> for NewMaintenance {
    fn from(w: MaintenanceWrite) -> Self {
        NewMaintenance {
            title: w.title,
            monitors: w.monitors.into_iter().map(MonitorId::from_uuid).collect(),
            starts_at_ms: w.starts_at.0,
            ends_at_ms: w.ends_at.0,
            message: w.message,
        }
    }
}
