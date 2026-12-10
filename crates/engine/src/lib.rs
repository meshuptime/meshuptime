//! The monitoring engine (spec §13–§15): which monitors this node checks (assignment), when
//! (scheduling under bounded concurrency), what it concludes per monitor (verdicts with
//! hysteresis), and publishing those verdicts for the rest of the mesh.

pub mod assign;
pub mod pipeline;
pub mod probes;
pub mod runner;
pub mod scheduler;
pub mod verdict;
