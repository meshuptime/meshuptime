//! Live events (design Part B §B2): the per-node hub and the sources that feed it.

mod hub;
mod sources;

pub use hub::{
    EVENT_CLIENT_QUEUE, EVENT_RING_CAPACITY, Event, EventHub, EventId, Item, Subscription, Topic,
};
pub use sources::{HEALTH_RELOAD_ABOVE, MESH_POLL, health_source, incident_source, mesh_source};
