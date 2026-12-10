//! The mesh runtime (ADR-0007, ADR-0014): this node's persistent identity, its registration
//! and heartbeats, the membership view built from peers' heartbeats, warm-up after a fresh
//! database, readiness, and the graceful-shutdown sequence.

mod identity;
mod readiness;
mod runtime;
mod warmup;

pub use identity::{
    ActorChange, MeshError, NodeIdentity, load_identity, load_or_create_identity, record_actor,
};
pub use readiness::{ReadinessInputs, compute_readiness};
pub use runtime::{MeshDeps, MeshHandle, MeshRuntime, MeshSettings, ProbeIntervals};
pub use warmup::{STABLE_STEPS_REQUIRED, WarmupInput, WarmupMachine};
