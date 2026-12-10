//! `cargo xtask openapi [--check]`: regenerate or verify the committed OpenAPI document.

use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

pub const ARTIFACT: &str = "openapi/openapi.json";

/// The document exactly as `meshuptime openapi` prints it.
fn generate(root: &Path) -> Result<String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["run", "--quiet", "-p", "meshuptime-server", "--", "openapi"])
        .current_dir(root)
        .output()
        .context("running `meshuptime openapi`")?;
    if !out.status.success() {
        bail!(
            "`meshuptime openapi` failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    String::from_utf8(out.stdout).context("the OpenAPI document is not UTF-8")
}

pub fn write(root: &Path) -> Result<()> {
    let json = generate(root)?;
    let path = root.join(ARTIFACT);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, &json).with_context(|| format!("writing {}", path.display()))?;
    println!("wrote {ARTIFACT} ({} bytes)", json.len());
    Ok(())
}

/// Ok when the committed file matches a fresh generation; otherwise a short summary of the
/// first difference and an error.
pub fn check(root: &Path) -> Result<()> {
    let fresh = generate(root)?;
    let committed = std::fs::read_to_string(root.join(ARTIFACT)).unwrap_or_default();
    if fresh == committed {
        println!("{ARTIFACT} is up to date");
        return Ok(());
    }
    let (old, new): (Vec<&str>, Vec<&str>) = (committed.lines().collect(), fresh.lines().collect());
    let first = old
        .iter()
        .zip(&new)
        .position(|(a, b)| a != b)
        .unwrap_or(old.len().min(new.len()));
    eprintln!(
        "{ARTIFACT} is stale ({} committed lines, {} generated); first difference at line {}:",
        old.len(),
        new.len(),
        first + 1
    );
    eprintln!("- {}", old.get(first).copied().unwrap_or("<end of file>"));
    eprintln!("+ {}", new.get(first).copied().unwrap_or("<end of file>"));
    bail!("run `cargo xtask openapi` and review the API change")
}
