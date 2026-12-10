//! `cargo xtask test unit|integration`.

use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

fn cargo() -> Command {
    Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
}

/// Packages that declare an `integration` feature (their live tests need the binary).
pub fn integration_packages(root: &Path) -> Result<Vec<String>> {
    let out = cargo()
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .output()
        .context("running cargo metadata")?;
    if !out.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let mut names: Vec<String> = meta["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["features"].get("integration").is_some())
        .filter_map(|p| p["name"].as_str().map(str::to_string))
        .collect();
    names.sort();
    Ok(names)
}

/// Kill Corrosion processes left behind by crashed test runs.
pub fn reap_orphans(root: &Path) -> Result<usize> {
    let dir = root.join("target/testkit-pids");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(0);
    };
    let mut reaped = 0;
    for entry in entries.flatten() {
        let pid = entry.file_name().to_string_lossy().to_string();
        let comm = Command::new("ps")
            .args(["-p", &pid, "-o", "comm="])
            .output()?;
        if String::from_utf8_lossy(&comm.stdout).contains("corrosion") {
            let _ = Command::new("kill").args(["-9", &pid]).status();
            reaped += 1;
        }
        let _ = std::fs::remove_file(entry.path());
    }
    Ok(reaped)
}

pub fn run_unit(root: &Path) -> Result<()> {
    let status = cargo()
        .args(["test", "--workspace"])
        .current_dir(root)
        .status()?;
    if !status.success() {
        bail!("unit tests failed");
    }
    Ok(())
}

pub fn run_integration(root: &Path, corrosion_bin: &Path) -> Result<()> {
    let reaped = reap_orphans(root)?;
    if reaped > 0 {
        eprintln!("reaped {reaped} orphaned corrosion process(es)");
    }
    let packages = integration_packages(root)?;
    if packages.is_empty() {
        bail!("no package declares an `integration` feature");
    }
    let features = packages
        .iter()
        .map(|p| format!("{p}/integration"))
        .collect::<Vec<_>>()
        .join(",");
    let mut cmd = cargo();
    cmd.args(["test"])
        .current_dir(root)
        .env("MESHUPTIME_CORROSION_BIN", corrosion_bin);
    for p in &packages {
        cmd.args(["-p", p]);
    }
    cmd.args(["--features", &features]);
    let status = cmd.status()?;
    let reaped = reap_orphans(root)?;
    if reaped > 0 {
        eprintln!("warning: {reaped} corrosion process(es) outlived the tests and were reaped");
    }
    if !status.success() {
        bail!("integration tests failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_packages_with_an_integration_feature() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let names = integration_packages(root).unwrap();
        assert!(
            names.contains(&"meshuptime-testkit".to_string()),
            "{names:?}"
        );
        assert!(!names.contains(&"xtask".to_string()));
    }
}
