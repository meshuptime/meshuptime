//! Pinned Corrosion release binaries: lookup, download, checksum verification.
//!
//! The pin is by SHA-256, never by version string: the v1.0.0 binary reports
//! itself as `0.2.0-beta.0` (see docs/architecture/corrosion-assessment.md).

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PINNED_VERSION: &str = "v1.0.0";

#[derive(Debug)]
pub struct Asset {
    pub triple: &'static str,
    pub sha256: &'static str,
}

const ASSETS: &[Asset] = &[
    Asset {
        triple: "x86_64-unknown-linux-gnu",
        sha256: "3504d7d1b4b53737457fc40f2353a400cf4df0c1217ec318924d7ee310876194",
    },
    Asset {
        triple: "aarch64-unknown-linux-gnu",
        sha256: "b00b5c6996dee89c36e51e1d4196602bb7e12bbb25abc9b68390e062bdd13be3",
    },
    Asset {
        triple: "aarch64-apple-darwin",
        sha256: "de7ae37dcdec196d3b77ca9fa1fe7f542ad558ee8bdc48ef3f5ce5dddd689c47",
    },
];

pub fn asset_for(triple: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|a| a.triple == triple)
}

pub fn download_url(asset: &Asset) -> String {
    format!(
        "https://github.com/superfly/corrosion/releases/download/{PINNED_VERSION}/corrosion-{}.tar.gz",
        asset.triple
    )
}

pub fn binary_path(repo_root: &Path, triple: &str) -> PathBuf {
    repo_root
        .join("target")
        .join("corrosion")
        .join(PINNED_VERSION)
        .join(triple)
        .join("corrosion")
}

/// The target triple of the machine running xtask (compile-time).
pub fn host_triple() -> &'static str {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        _ => "unsupported",
    }
}

pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<()> {
    let actual = hex::encode(Sha256::digest(bytes));
    if actual != expected_hex {
        bail!("checksum mismatch: expected sha256 {expected_hex}, got {actual}");
    }
    Ok(())
}

/// Download, verify, and unpack the pinned binary for `triple`; returns its path.
/// Idempotent: a binary whose stored marker matches the pinned checksum is reused.
pub fn fetch(repo_root: &Path, triple: &str) -> Result<PathBuf> {
    let asset = asset_for(triple).with_context(|| {
        format!("no pinned Corrosion {PINNED_VERSION} asset for target {triple}")
    })?;
    let bin = binary_path(repo_root, triple);
    let dir = bin
        .parent()
        .context("binary path has no parent directory")?
        .to_path_buf();
    let marker = dir.join(".sha256");
    if bin.exists() && fs::read_to_string(&marker).ok().as_deref() == Some(asset.sha256) {
        return Ok(bin);
    }
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let archive = dir.join("corrosion.tar.gz.part");
    let url = download_url(asset);
    let status = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-o"])
        .arg(&archive)
        .arg(&url)
        .status()
        .context("running curl (is it installed?)")?;
    if !status.success() {
        let _ = fs::remove_file(&archive);
        bail!("download failed ({status}): {url}");
    }
    let bytes = fs::read(&archive).with_context(|| format!("reading {}", archive.display()))?;
    if let Err(e) = verify_sha256(&bytes, asset.sha256) {
        let _ = fs::remove_file(&archive);
        return Err(e.context(format!("verifying {url}")));
    }
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&dir)
        .status()
        .context("running tar")?;
    fs::remove_file(&archive).ok();
    if !status.success() {
        bail!("extracting {url} failed ({status})");
    }
    if !bin.exists() {
        bail!("archive did not contain a `corrosion` binary");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    }
    fs::write(&marker, asset.sha256)?;
    Ok(bin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn asset_lookup_rejects_unsupported_triple() {
        assert!(asset_for("aarch64-apple-darwin").is_some());
        assert!(asset_for("x86_64-unknown-linux-gnu").is_some());
        assert!(asset_for("aarch64-unknown-linux-gnu").is_some());
        assert!(asset_for("x86_64-pc-windows-msvc").is_none());
    }

    #[test]
    fn verify_sha256_accepts_matching_and_rejects_mismatch() {
        // sha256("abc"), a published test vector (FIPS 180-2 appendix B.1).
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_sha256(b"abc", abc).is_ok());
        let err = verify_sha256(b"abd", abc).unwrap_err().to_string();
        assert!(
            err.contains(abc),
            "error must name the expected hash: {err}"
        );
        assert!(
            err.contains("a52d159f262b2c6ddb724a61840befc36eb30c88877a4030b65cbe86298449c9"),
            "error must name the actual hash: {err}"
        );
    }

    #[test]
    fn binary_path_is_versioned() {
        assert_eq!(
            binary_path(Path::new("/r"), "aarch64-apple-darwin"),
            Path::new("/r/target/corrosion/v1.0.0/aarch64-apple-darwin/corrosion")
        );
    }

    #[test]
    fn download_url_points_at_pinned_release() {
        let a = asset_for("aarch64-unknown-linux-gnu").unwrap();
        assert_eq!(
            download_url(a),
            "https://github.com/superfly/corrosion/releases/download/v1.0.0/corrosion-aarch64-unknown-linux-gnu.tar.gz"
        );
    }
}
