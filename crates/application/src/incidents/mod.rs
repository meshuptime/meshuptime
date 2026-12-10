//! Incidents: this node's view of the replicated incident rows (design Part A).

mod projection;
mod service;

pub use projection::{
    FULL_RELOAD_MS, IncidentDetail, IncidentFilter, IncidentListItem, IncidentOrder,
    IncidentPosition, IncidentProjection, IncidentSummary, IncidentTouched, LifecycleFilter,
    OVERLAP_MS,
};
pub use service::{IncidentCreated, IncidentService, NewIncident, NewMaintenance, NewUpdate};
