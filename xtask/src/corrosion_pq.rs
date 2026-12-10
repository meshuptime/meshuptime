//! The post-quantum Corrosion build: the pinned v1.0.0 source with the patches in
//! `patches/corrosion/v1.0.0/` applied (see docs/architecture/pq-transport.md).
//!
//! Upstream v1.0.0 compiles rustls with only the ring provider, which implements neither
//! ML-KEM nor ML-DSA, and offers no way to restrict gossip key exchange or signature schemes.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::corrosion::{PINNED_VERSION, verify_sha256};

/// GitHub's archive of tag v1.0.0 (commit 11edb1e2ff7d9a947fdf50671ef28854b7305ee0).
pub const SOURCE_URL: &str =
    "https://github.com/superfly/corrosion/archive/refs/tags/v1.0.0.tar.gz";
pub const SOURCE_SHA256: &str = "16a9acb1e5743db2a4cc59e99ce8ff44bac1c141d526f0a7c00c01f3183d7960";
/// The directory the archive unpacks to.
const SOURCE_DIR: &str = "corrosion-1.0.0";
pub const BUILD_LABEL: &str = "v1.0.0-pq";
/// Bumped when the build steps change, so an earlier build is never reused.
const RECIPE: u32 = 2;

pub fn binary_path(repo_root: &Path, triple: &str) -> PathBuf {
    repo_root
        .join("target/corrosion")
        .join(BUILD_LABEL)
        .join(triple)
        .join("corrosion")
}

/// The patches, applied in file-name order.
pub fn patches(repo_root: &Path) -> Result<Vec<PathBuf>> {
    let dir = repo_root.join("patches/corrosion").join(PINNED_VERSION);
    let mut patches: Vec<PathBuf> = fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "patch"))
        .collect();
    patches.sort();
    if patches.is_empty() {
        bail!("no patches in {}", dir.display());
    }
    Ok(patches)
}

/// Identifies a build: the source checksum and every patch's name and contents.
pub fn fingerprint(patches: &[(String, Vec<u8>)]) -> String {
    let mut hash = Sha256::new();
    hash.update(RECIPE.to_be_bytes());
    hash.update(SOURCE_SHA256.as_bytes());
    for (name, contents) in patches {
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update((contents.len() as u64).to_be_bytes());
        hash.update(contents);
    }
    hex::encode(hash.finalize())
}

/// `channel = "1.89"` from a rust-toolchain.toml.
pub fn toolchain_channel(toml: &str) -> Option<String> {
    toml.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "channel").then(|| value.trim().trim_matches('"').to_string())
    })
}

/// Applies `patches` to the source tree at `src`, verifying each one took effect.
///
/// `src` becomes its own git repository first: inside another repository's work tree (as
/// `target/` is in this one), `git apply` resolves paths against that repository's root, skips
/// them as outside the current directory, and still exits 0.
pub fn apply_patches(src: &Path, patches: &[PathBuf]) -> Result<()> {
    let git = |args: &[&str], patch: Option<&Path>| {
        let mut command = Command::new("git");
        command
            .args(args)
            .current_dir(src)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        if let Some(patch) = patch {
            command.arg(patch);
        }
        command
    };
    run(&mut git(&["init", "-q"], None), "git init")?;
    for patch in patches {
        let name = patch.display();
        let text = fs::read_to_string(patch).with_context(|| format!("reading {name}"))?;
        let targets = patch_targets(&text);
        if targets.is_empty() {
            bail!("{name} changes no files");
        }
        let before: Vec<Option<Vec<u8>>> =
            targets.iter().map(|t| fs::read(src.join(t)).ok()).collect();
        run(
            &mut git(&["apply", "--check"], Some(patch)),
            &format!("git apply --check {name}"),
        )?;
        run(
            &mut git(&["apply"], Some(patch)),
            &format!("git apply {name}"),
        )?;
        // Independent of git: every file the patch names must have changed.
        for (target, before) in targets.iter().zip(before) {
            if fs::read(src.join(target)).ok() == before {
                bail!("{name} did not change {target}");
            }
        }
    }
    Ok(())
}

/// The files a unified diff writes (`+++ b/<path>` lines).
pub fn patch_targets(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter_map(|line| line.strip_prefix("+++ b/"))
        .map(|path| path.trim_end().to_string())
        .collect()
}

fn run(command: &mut Command, what: &str) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} failed ({status})");
    }
    Ok(())
}

/// Downloads and verifies the source, applies the patches, builds the `corrosion` binary with
/// the toolchain Corrosion pins, and installs it. Reuses an installed build with the same
/// fingerprint.
pub fn build_patched(repo_root: &Path, triple: &str) -> Result<PathBuf> {
    let cross = triple != crate::corrosion::host_triple();
    let gnu = match triple {
        "aarch64-unknown-linux-gnu" => "aarch64-linux-gnu",
        "x86_64-unknown-linux-gnu" => "x86_64-linux-gnu",
        _ if !cross => "",
        _ => bail!("unsupported Corrosion cross target {triple}"),
    };
    if cross && !cfg!(target_os = "linux") {
        bail!("the image cross-build requires a Linux host and {gnu}-gcc");
    }
    let patch_files = patches(repo_root)?;
    let mut contents = Vec::new();
    for path in &patch_files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        contents.push((
            name,
            fs::read(path).with_context(|| format!("reading {}", path.display()))?,
        ));
    }
    let fingerprint = fingerprint(&contents);
    let bin = binary_path(repo_root, triple);
    let marker = bin.with_file_name(".fingerprint");
    if bin.exists() && fs::read_to_string(&marker).ok().as_deref() == Some(fingerprint.as_str()) {
        return Ok(bin);
    }

    // The unpacked, patched source is this tool's own scratch output.
    let work = repo_root
        .join("target/corrosion")
        .join(format!("src-{BUILD_LABEL}"));
    if work.exists() {
        fs::remove_dir_all(&work).with_context(|| format!("clearing {}", work.display()))?;
    }
    fs::create_dir_all(&work)?;
    let archive = work.join("source.tar.gz");
    run(
        Command::new("curl")
            .args(["-fsSL", "--retry", "3", "-o"])
            .arg(&archive)
            .arg(SOURCE_URL),
        "curl",
    )?;
    let bytes = fs::read(&archive)?;
    verify_sha256(&bytes, SOURCE_SHA256).with_context(|| format!("verifying {SOURCE_URL}"))?;
    run(
        Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&work),
        "tar",
    )?;
    let src = work.join(SOURCE_DIR);
    apply_patches(&src, &patch_files)?;

    let toolchain_file = src.join("rust-toolchain.toml");
    let channel = toolchain_channel(&fs::read_to_string(&toolchain_file)?)
        .with_context(|| format!("no channel in {}", toolchain_file.display()))?;
    // A clean environment: nothing from the outer cargo invocation (RUSTUP_TOOLCHAIN, CARGO_*,
    // RUSTFLAGS) may leak into Corrosion's build.
    let clean = |command: &mut Command| {
        command.env_clear();
        for key in [
            "PATH",
            "HOME",
            "USER",
            "TMPDIR",
            "LANG",
            "CARGO_HOME",
            "RUSTUP_HOME",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    };
    let mut install = Command::new("rustup");
    clean(&mut install);
    run(
        // No self-update: a build must not change rustup, and the check fails when rustup does
        // not live under CARGO_HOME (CI keeps CARGO_HOME in the project for caching).
        install.args([
            "toolchain",
            "install",
            &channel,
            "--profile",
            "minimal",
            "--no-self-update",
        ]),
        "rustup toolchain install",
    )?;
    let target_dir = repo_root.join("target/corrosion-build");
    let release = if cross {
        target_dir.join(triple)
    } else {
        target_dir.clone()
    }
    .join("release");
    let mut build = Command::new("rustup");
    clean(&mut build);
    if cross {
        let mut target_add = Command::new("rustup");
        clean(&mut target_add);
        run(
            target_add.args(["target", "add", "--toolchain", &channel, triple]),
            "installing the Corrosion target",
        )?;
        let suffix = triple.replace('-', "_");
        build
            .env(format!("CC_{suffix}"), format!("{gnu}-gcc"))
            .env(format!("CXX_{suffix}"), format!("{gnu}-g++"))
            .env(format!("AR_{suffix}"), format!("{gnu}-ar"))
            .env(
                format!("CARGO_TARGET_{}_LINKER", suffix.to_ascii_uppercase()),
                format!("{gnu}-gcc"),
            );
    }
    run(
        build
            .args([
                "run",
                &channel,
                "cargo",
                "build",
                "--release",
                "--locked",
                "-p",
                "corrosion",
            ])
            .arg("--target-dir")
            .arg(&target_dir)
            .args(cross.then_some(["--target", triple]).into_iter().flatten())
            .current_dir(&src),
        "cargo build (Corrosion)",
    )?;

    let dir = bin.parent().context("binary path has no parent")?;
    fs::create_dir_all(dir)?;
    fs::copy(release.join("corrosion"), &bin)
        .with_context(|| format!("installing {}", bin.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    }
    fs::write(&marker, &fingerprint)?;
    Ok(bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_changes_with_any_patch_byte() {
        let base = fingerprint(&[("0001.patch".into(), b"+a".to_vec())]);
        assert_eq!(base, fingerprint(&[("0001.patch".into(), b"+a".to_vec())]));
        assert_ne!(base, fingerprint(&[("0001.patch".into(), b"+b".to_vec())]));
        assert_ne!(base, fingerprint(&[("0002.patch".into(), b"+a".to_vec())]));
        assert_ne!(
            base,
            fingerprint(&[
                ("0001.patch".into(), b"+a".to_vec()),
                ("0002.patch".into(), Vec::new())
            ])
        );
    }

    /// The source tree sits inside this repository's work tree, as `target/corrosion/src-*`
    /// does: the patch must still land in it.
    #[test]
    fn patches_apply_inside_another_repository() {
        let outer = std::env::temp_dir().join(format!("xtask-apply-{}", std::process::id()));
        let src = outer.join("target/src");
        fs::create_dir_all(&src).unwrap();
        run(
            Command::new("git").args(["init", "-q"]).current_dir(&outer),
            "git init (outer)",
        )
        .unwrap();
        fs::write(src.join("file.txt"), "before\n").unwrap();
        let patch = outer.join("change.patch");
        fs::write(
            &patch,
            // A git-format diff, like the real patch: git resolves these paths against the
            // enclosing repository's root, not the current directory.
            "diff --git a/file.txt b/file.txt\n--- a/file.txt\n+++ b/file.txt\n@@ -1 +1 @@\n-before\n+after\n",
        )
        .unwrap();
        let result = apply_patches(&src, std::slice::from_ref(&patch));
        let contents = fs::read_to_string(src.join("file.txt")).unwrap();
        fs::remove_dir_all(&outer).unwrap();
        result.unwrap();
        assert_eq!(contents, "after\n");
    }

    #[test]
    fn lists_the_files_a_patch_writes() {
        let patch = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-1\n+2\n--- a/y/z.rs\n+++ b/y/z.rs\n";
        assert_eq!(patch_targets(patch), ["x", "y/z.rs"]);
    }

    #[test]
    fn reads_the_toolchain_channel() {
        assert_eq!(
            toolchain_channel("[toolchain]\nchannel = \"1.89\"\ncomponents = [\"rustfmt\"]\n"),
            Some("1.89".into())
        );
        assert_eq!(toolchain_channel("[toolchain]\n"), None);
    }

    #[test]
    fn patched_binary_has_its_own_path() {
        assert_eq!(
            binary_path(Path::new("/r"), "aarch64-apple-darwin"),
            Path::new("/r/target/corrosion/v1.0.0-pq/aarch64-apple-darwin/corrosion")
        );
    }

    #[test]
    fn the_repository_has_the_gossip_patches_in_order() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let names: Vec<_> = patches(root)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "0001-gossip-tls-post-quantum-policy.patch",
                "0002-gossip-tls-crl.patch",
                "0003-rotate-stale-peer-flow.patch",
            ]
        );
    }
}
