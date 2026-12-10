use futures::future::BoxFuture;
use meshuptime_domain::ids::{
    AttemptId, ConfigDocEventId, ConfigDocId, IncidentEventId, IncidentId, MonitorId, RevisionId,
};
use meshuptime_domain::mesh::{MeshView, ReadinessSnapshot};
use meshuptime_domain::monitor::placement::CandidateView;
use meshuptime_domain::time::TimestampMs;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Wall-clock time. Revision clocks and ages come from here; tests use a fixed clock.
pub trait Clock: Send + Sync {
    fn now(&self) -> TimestampMs;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> TimestampMs {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        TimestampMs(i64::try_from(ms).unwrap_or(i64::MAX))
    }
}

/// Fresh identifiers. Generated before the first write attempt, so retries resend the same row.
pub trait IdGenerator: Send + Sync {
    fn revision_id(&self) -> RevisionId;
    fn monitor_id(&self) -> MonitorId;
    fn incident_id(&self) -> IncidentId {
        IncidentId::from_uuid(Uuid::now_v7())
    }
    fn incident_event_id(&self) -> IncidentEventId {
        IncidentEventId::from_uuid(Uuid::now_v7())
    }
    fn config_doc_id(&self) -> ConfigDocId {
        ConfigDocId::from_uuid(Uuid::now_v7())
    }
    fn config_doc_event_id(&self) -> ConfigDocEventId {
        ConfigDocEventId::from_uuid(Uuid::now_v7())
    }
    fn attempt_id(&self) -> AttemptId {
        AttemptId::from_uuid(Uuid::now_v7())
    }
}

/// UUIDv7: time-ordered with 74 random bits.
pub struct UuidV7Ids;

impl IdGenerator for UuidV7Ids {
    fn revision_id(&self) -> RevisionId {
        RevisionId::from_uuid(Uuid::now_v7())
    }

    fn monitor_id(&self) -> MonitorId {
        MonitorId::from_uuid(Uuid::now_v7())
    }
}

/// This node's readiness (implemented by the mesh runtime): the admin listener's `/readyz` and
/// the public listener's `/_readyz` answer from it.
pub trait ReadinessProvider: Send + Sync {
    fn readiness(&self) -> ReadinessSnapshot;
}

/// This node's current view of the mesh (implemented by the mesh runtime).
pub trait MeshViewProvider: Send + Sync {
    fn mesh_view(&self) -> MeshView;
}

/// The nodes that may run checks, as this node sees them (implemented by the server; the
/// monitoring engine reads the same view).
pub trait CandidateSource: Send + Sync {
    fn candidates(&self) -> BoxFuture<'_, Result<CandidateView, String>>;
}
