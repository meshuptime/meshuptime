//! Logging and metrics setup shared by the meshuptime binaries (ADR-0011).

mod metrics_init;
pub mod names;
mod tracing_init;

pub use metrics_init::*;
pub use tracing_init::*;

#[derive(Debug, thiserror::Error)]
pub enum ObsError {
    #[error("invalid log filter: {0}")]
    InvalidFilter(String),
    #[error(
        "could not configure the OTLP trace exporter; check the collector endpoint and protocol"
    )]
    TraceExporter,
    #[error("metrics recorder already installed: {0}")]
    RecorderInstalled(String),
}
