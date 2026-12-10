use crate::{TestkitError, repo_root};
use std::path::{Path, PathBuf};

/// The pinned Corrosion binary (`cargo xtask corrosion fetch`).
#[derive(Clone, Debug)]
pub struct CorrosionBinary {
    path: PathBuf,
}

fn host_triple() -> &'static str {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        _ => "unsupported",
    }
}

impl CorrosionBinary {
    /// `MESHUPTIME_CORROSION_BIN`, else `target/corrosion/v1.0.0/<host triple>/corrosion`.
    pub fn locate() -> Result<Self, TestkitError> {
        let path = match std::env::var_os("MESHUPTIME_CORROSION_BIN") {
            Some(p) => PathBuf::from(p),
            None => repo_root()
                .join("target/corrosion/v1.0.0")
                .join(host_triple())
                .join("corrosion"),
        };
        if path.is_file() {
            Ok(CorrosionBinary { path })
        } else {
            Err(TestkitError::BinaryNotFound(format!(
                "pinned Corrosion binary not found at {}; run `cargo xtask corrosion fetch` (or set MESHUPTIME_CORROSION_BIN)",
                path.display()
            )))
        }
    }

    /// The post-quantum build (`cargo xtask corrosion build-patched`):
    /// `MESHUPTIME_CORROSION_PQ_BIN`, else `target/corrosion/v1.0.0-pq/<host triple>/corrosion`.
    pub fn locate_patched() -> Result<Self, TestkitError> {
        let path = match std::env::var_os("MESHUPTIME_CORROSION_PQ_BIN") {
            Some(p) => PathBuf::from(p),
            None => repo_root()
                .join("target/corrosion/v1.0.0-pq")
                .join(host_triple())
                .join("corrosion"),
        };
        if path.is_file() {
            Ok(CorrosionBinary { path })
        } else {
            Err(TestkitError::BinaryNotFound(format!(
                "post-quantum Corrosion build not found at {}; run `cargo xtask corrosion build-patched` (or set MESHUPTIME_CORROSION_PQ_BIN)",
                path.display()
            )))
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
