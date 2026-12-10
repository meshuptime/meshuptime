//! Node-local monitoring history (ADR-0003): every observation this node made, hourly
//! rollups for uptime, and retention. Nothing here is replicated: when a node is lost, its
//! history goes with it.

pub mod store;

pub use store::{Inserted, Retention, TelemetryError, TelemetryStore, Uptime};
