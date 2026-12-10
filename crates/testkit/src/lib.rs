//! Test harness for running the pinned Corrosion binary natively (ADR-0012).
//!
//! Every node gets a short `/tmp/mu-*` directory (macOS limits Unix socket paths to 104
//! bytes and Corrosion always binds an admin socket), loopback-only addresses, a clean
//! environment (Corrosion reads unprefixed env vars as config overrides), its own process
//! group, and a pidfile under `target/testkit-pids/` so `cargo xtask` can reap orphans.

mod binary;
mod cluster;
mod eventually;
mod node;
mod passkey;
mod ports;
pub mod tls;

pub use binary::CorrosionBinary;
pub use cluster::CorrosionCluster;
pub use eventually::eventually;
pub use node::{CorrosionNode, NodeOptions, NodeTls, TlsPolicySettings};
pub use passkey::VirtualAuthenticator;

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum TestkitError {
    #[error("{0}")]
    BinaryNotFound(String),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrosion failed to start: {reason}\n--- agent log ---\n{log}")]
    Startup { reason: String, log: String },
    #[error("tls generation failed: {0}")]
    Tls(String),
}

/// The repository root (two levels above this crate).
pub fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .unwrap_or(manifest)
}
