//! `cargo xtask ci`: the checks CI's check and unit stages run, in the same order.

use anyhow::{Result, bail};
use std::path::Path;
use std::process::Command;
use std::time::Instant;

fn cargo() -> Command {
    Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
}

/// One CI step: a cargo invocation.
pub struct Step {
    pub name: &'static str,
    pub args: &'static [&'static str],
}

pub const STEPS: &[Step] = &[
    Step {
        name: "format",
        args: &["fmt", "--all", "--", "--check"],
    },
    Step {
        name: "clippy",
        args: &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
    },
    Step {
        name: "openapi contract",
        args: &["xtask", "openapi", "--check"],
    },
    Step {
        name: "licenses, advisories, bans, sources",
        args: &["deny", "check"],
    },
    Step {
        name: "unit tests",
        args: &["test", "--workspace", "--locked"],
    },
];

fn has_cargo_deny() -> bool {
    cargo()
        .args(["deny", "--version"])
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn run(root: &Path) -> Result<()> {
    if !has_cargo_deny() {
        bail!("cargo-deny is not installed: `cargo install --locked cargo-deny`");
    }
    let mut results = Vec::new();
    for step in STEPS {
        eprintln!("==> {}: cargo {}", step.name, step.args.join(" "));
        let started = Instant::now();
        let status = cargo().args(step.args).current_dir(root).status()?;
        results.push((step.name, status.success(), started.elapsed()));
        if !status.success() {
            break;
        }
    }
    eprintln!();
    for (name, ok, took) in &results {
        eprintln!(
            "{} {name} ({:.1}s)",
            if *ok { "ok  " } else { "FAIL" },
            took.as_secs_f64()
        );
    }
    if results.len() < STEPS.len() || results.iter().any(|(_, ok, _)| !ok) {
        bail!("ci failed");
    }
    Ok(())
}
