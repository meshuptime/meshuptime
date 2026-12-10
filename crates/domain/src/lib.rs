//! Pure domain model for meshuptime: identifiers, time, monitor revisions, nodes, liveness.
//! No I/O and no dependency on HTTP or storage transports (spec §5).

pub mod auth;
pub mod config_doc;
pub mod ids;
pub mod incident;
pub mod liveness;
pub mod membership;
pub mod mesh;
pub mod monitor;
pub mod node;
pub mod notify;
pub mod rendezvous;
pub mod status;
pub mod time;
