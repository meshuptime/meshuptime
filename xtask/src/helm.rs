//! `cargo xtask helm …`: the Helm chart in `deploy/helm/meshuptime`.
//!
//! - `tools`: download and SHA-256-verify the pinned helm, kubeconform and k3d into
//!   `target/tools/<name>-<version>/`.
//! - `lint`: `helm lint --strict` with every values set in `tests/values/`.
//! - `test [--update]`: golden renders, invalid values, kubeconform, determinism (of renders and
//!   of the packaged archive), what a route and the web pods' policies may reach, and the
//!   server's own config validation of every rendered node config.
//! - `package`: the chart as a byte-reproducible archive, with the release's image digests
//!   written into a staged copy of its values.yaml.

use crate::corrosion::verify_sha256;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

/// The chart, relative to the repository root.
pub const CHART_DIR: &str = "deploy/helm/meshuptime";
/// The chart's name (Chart.yaml), which `helm package` names the archive after.
const CHART_NAME: &str = "meshuptime";
/// Release name and namespace of every test render (the fullname is then `meshuptime`).
const RELEASE: &str = "meshuptime";
const NAMESPACE: &str = "meshuptime";
/// The Kubernetes version renders are made for and kubeconform validates against.
pub const KUBE_VERSION: &str = "1.35.0";
/// The values set rendered twice to prove renders are byte-identical.
const DETERMINISM_SET: &str = "default";

/// How a release asset holds its binary.
#[derive(Debug)]
pub enum Packaging {
    /// A gzipped tarball with the binary at this member path (`{platform}` is substituted).
    TarGz(&'static str),
    /// The asset is the binary itself.
    Binary,
}

#[derive(Debug)]
pub struct Asset {
    /// `<os>-<arch>` as the release names it (`darwin-arm64`, `linux-amd64`, …).
    pub platform: &'static str,
    /// SHA-256 of the downloaded asset, from the release's published checksums.
    pub sha256: &'static str,
}

#[derive(Debug)]
pub struct Tool {
    pub name: &'static str,
    pub version: &'static str,
    /// Download URL; `{version}` and `{platform}` are substituted.
    url: &'static str,
    packaging: Packaging,
    assets: &'static [Asset],
}

// Digests: https://get.helm.sh/helm-v4.3.0-<platform>.tar.gz.sha256sum (one file per platform).
pub const HELM: Tool = Tool {
    name: "helm",
    version: "v4.3.0",
    url: "https://get.helm.sh/helm-{version}-{platform}.tar.gz",
    packaging: Packaging::TarGz("{platform}/helm"),
    assets: &[
        Asset {
            platform: "darwin-amd64",
            sha256: "347a784877e0e20eac865e8d1c36a80f6bb0861d6f29abd34defb6570ef95d92",
        },
        Asset {
            platform: "darwin-arm64",
            sha256: "d3870437e1e95b67f8edbde964156c84a26503f560821d40c542441658934fba",
        },
        Asset {
            platform: "linux-amd64",
            sha256: "86584a54def73570558f66f5111cc53dfed56689637ae32c1201205d494f54fb",
        },
        Asset {
            platform: "linux-arm64",
            sha256: "31c5794dd55c66a51e6b7d2e2ac7a114ae8b1de41ff1d9ba51748ac973b06a08",
        },
    ],
};

// Digests: https://github.com/yannh/kubeconform/releases/download/v0.8.0/CHECKSUMS
pub const KUBECONFORM: Tool = Tool {
    name: "kubeconform",
    version: "v0.8.0",
    url: "https://github.com/yannh/kubeconform/releases/download/{version}/kubeconform-{platform}.tar.gz",
    packaging: Packaging::TarGz("kubeconform"),
    assets: &[
        Asset {
            platform: "darwin-amd64",
            sha256: "71dbc87ac9f24099a62b93570e65aa06312ba6ac8aea63b7f86e9d999edf5a92",
        },
        Asset {
            platform: "darwin-arm64",
            sha256: "f84f4dfbebf4a6b0b230385fa065a39ea35e02608c2b50d025dcf64775a69d67",
        },
        Asset {
            platform: "linux-amd64",
            sha256: "9bc2bffbf71f261128533edaf912153948b7ff238f9a531ae6d34466ec287883",
        },
        Asset {
            platform: "linux-arm64",
            sha256: "1f53fc8e81258197a35e8603054162a5af1de8c5af13746c71ab680d9534ed87",
        },
    ],
};

// Digests: https://github.com/k3d-io/k3d/releases/download/v5.9.0/checksums.txt
pub const K3D: Tool = Tool {
    name: "k3d",
    version: "v5.9.0",
    url: "https://github.com/k3d-io/k3d/releases/download/{version}/k3d-{platform}",
    packaging: Packaging::Binary,
    assets: &[
        Asset {
            platform: "darwin-amd64",
            sha256: "b4aabc37534f95b9c764e7823f2df923f50d57600837aa60a06266cce47db732",
        },
        Asset {
            platform: "darwin-arm64",
            sha256: "fe106541d5d0a3f18debcd4d432a16f8c0ce3e6ddc06f8fbb6f696a122313e00",
        },
        Asset {
            platform: "linux-amd64",
            sha256: "06d8f25bc3a971c4eb29e0ff08429b180402db0f4dec838c9eac427e296800a0",
        },
        Asset {
            platform: "linux-arm64",
            sha256: "03cde5cf23e6e8e67de5a039ecf26e5b85aca82fba3e5d13dadf904cd218a250",
        },
    ],
};

pub const TOOLS: [&Tool; 3] = [&HELM, &KUBECONFORM, &K3D];

/// The release platform of the machine running xtask (compile-time).
pub fn host_platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-amd64",
        ("linux", "x86_64") => "linux-amd64",
        ("linux", "aarch64") => "linux-arm64",
        _ => "unsupported",
    }
}

impl Tool {
    pub fn asset(&self, platform: &str) -> Option<&'static Asset> {
        self.assets.iter().find(|a| a.platform == platform)
    }

    pub fn download_url(&self, platform: &str) -> String {
        self.url
            .replace("{version}", self.version)
            .replace("{platform}", platform)
    }

    pub fn binary_path(&self, repo_root: &Path) -> PathBuf {
        repo_root
            .join("target")
            .join("tools")
            .join(format!("{}-{}", self.name, self.version))
            .join(self.name)
    }

    /// Download, verify and unpack the pinned binary for this host; returns its path.
    /// Idempotent: a binary whose stored marker matches the pinned checksum is reused.
    pub fn fetch(&self, repo_root: &Path) -> Result<PathBuf> {
        let platform = host_platform();
        let asset = self.asset(platform).with_context(|| {
            format!(
                "no pinned {} {} asset for platform {platform}",
                self.name, self.version
            )
        })?;
        let bin = self.binary_path(repo_root);
        let dir = bin
            .parent()
            .context("binary path has no parent directory")?
            .to_path_buf();
        let marker = dir.join(".sha256");
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        // Tools, lint and e2e may start together on a cold checkout. Protect both the shared
        // download and extraction until the checksum marker and executable are in place.
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(".install.lock"))?;
        lock.lock().context("locking the tool installation")?;
        if bin.exists() && fs::read_to_string(&marker).ok().as_deref() == Some(asset.sha256) {
            return Ok(bin);
        }
        let part = dir.join(format!("{}.download.part", self.name));
        let url = self.download_url(platform);
        let status = Command::new("curl")
            .args(["-fsSL", "--retry", "3", "-o"])
            .arg(&part)
            .arg(&url)
            .status()
            .context("running curl (is it installed?)")?;
        if !status.success() {
            let _ = fs::remove_file(&part);
            bail!("download failed ({status}): {url}");
        }
        let bytes = fs::read(&part).with_context(|| format!("reading {}", part.display()))?;
        if let Err(e) = verify_sha256(&bytes, asset.sha256) {
            let _ = fs::remove_file(&part);
            return Err(e.context(format!("verifying {url}")));
        }
        match self.packaging {
            Packaging::Binary => {
                fs::rename(&part, &bin).with_context(|| format!("moving {}", part.display()))?;
            }
            Packaging::TarGz(member) => {
                let member = member.replace("{platform}", platform);
                let status = Command::new("tar")
                    .arg("-xzf")
                    .arg(&part)
                    .arg("-C")
                    .arg(&dir)
                    .arg(&member)
                    .status()
                    .context("running tar")?;
                fs::remove_file(&part).ok();
                if !status.success() {
                    bail!("extracting {member} from {url} failed ({status})");
                }
                let extracted = dir.join(&member);
                if extracted != bin {
                    fs::rename(&extracted, &bin)
                        .with_context(|| format!("moving {}", extracted.display()))?;
                    // The member's own folder (helm's `<platform>/`), now empty.
                    if let Some(sub) = Path::new(&member).parent()
                        && !sub.as_os_str().is_empty()
                    {
                        fs::remove_dir(dir.join(sub)).ok();
                    }
                }
            }
        }
        if !bin.exists() {
            bail!("{url} did not contain a `{}` binary", self.name);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
        }
        fs::write(&marker, asset.sha256)?;
        Ok(bin)
    }
}

/// `cargo xtask helm tools`.
pub fn tools(root: &Path) -> Result<()> {
    for tool in TOOLS {
        let bin = tool.fetch(root)?;
        println!("{} {} ready at {}", tool.name, tool.version, bin.display());
    }
    Ok(())
}

/// `None` when the two texts are equal; otherwise where they first differ (1-based line).
pub fn golden_diff(expected: &str, actual: &str) -> Option<String> {
    if expected == actual {
        return None;
    }
    let show =
        |line: Option<&str>| line.map_or_else(|| "end of file".to_string(), |l| format!("{l:?}"));
    let (mut e, mut a) = (expected.lines(), actual.lines());
    let mut n = 0;
    loop {
        n += 1;
        match (e.next(), a.next()) {
            (Some(x), Some(y)) if x == y => {}
            (None, None) => {
                return Some(format!(
                    "line {n}: the texts differ only in line endings or the final newline"
                ));
            }
            (x, y) => return Some(format!("line {n}: expected {}, got {}", show(x), show(y))),
        }
    }
}

/// What a render of an invalid values file must fail with: its first line, `# expect: <text>`.
pub fn invalid_expectation(contents: &str) -> Option<&str> {
    let text = contents
        .lines()
        .next()?
        .trim()
        .strip_prefix('#')?
        .trim_start()
        .strip_prefix("expect:")?
        .trim();
    (!text.is_empty()).then_some(text)
}

/// Ports only the mesh itself may reach: gossip, peer, enrollment and metrics.
const MESH_ONLY_PORTS: [&str; 4] = ["8787", "8790", "8791", "9464"];
/// The names of those ports on the mesh pods.
const MESH_ONLY_PORT_NAMES: [&str; 4] = ["gossip", "peer", "enroll", "metrics"];

/// The backends of every HTTPRoute and Ingress in a render that name a mesh-only port, by number
/// or by name. A gateway must reach the API (and the web component), never the mesh's own ports.
pub fn mesh_port_exposures(render: &str) -> Vec<String> {
    let mut found = Vec::new();
    for doc in render.split("\n---\n") {
        let Some(kind) = doc
            .lines()
            .find_map(|l| l.strip_prefix("kind: "))
            .map(str::trim)
            .filter(|k| matches!(*k, "HTTPRoute" | "Ingress"))
        else {
            continue;
        };
        let mut after_port_key = false;
        for line in doc.lines() {
            let entry = line.trim().trim_start_matches("- ");
            // HTTPRoute backendRefs: `port: N`; Ingress backends: `port:` then `number: N` or
            // `name: <port>`. A `name:` elsewhere (metadata, the Service) is not a port.
            let value = entry
                .strip_prefix("port: ")
                .or_else(|| entry.strip_prefix("number: "))
                .or_else(|| {
                    after_port_key
                        .then(|| entry.strip_prefix("name: "))
                        .flatten()
                })
                .map(|v| v.trim().trim_matches('"'));
            after_port_key = entry == "port:";
            if let Some(value) = value
                && (MESH_ONLY_PORTS.contains(&value) || MESH_ONLY_PORT_NAMES.contains(&value))
            {
                found.push(format!("{kind} routes to mesh-only port {value}"));
            }
        }
    }
    found
}

/// The only ports the web pods' network policies may name: the members' API and cluster DNS.
const WEB_POLICY_PORTS: [&str; 2] = ["8080", "53"];

/// A network policy of the web pods in a render: its kind, its name, and its `spec:` lines.
struct WebPolicy<'a> {
    kind: &'a str,
    name: &'a str,
    spec: Vec<&'a str>,
}

/// The NetworkPolicies and CiliumNetworkPolicies labelled `app.kubernetes.io/component: web`.
fn web_policies(render: &str) -> Vec<WebPolicy<'_>> {
    let mut policies = Vec::new();
    for doc in render.split("\n---\n") {
        let lines: Vec<&str> = doc.lines().collect();
        let Some(kind) = lines
            .iter()
            .find_map(|l| l.strip_prefix("kind: "))
            .map(str::trim)
            .filter(|k| matches!(*k, "NetworkPolicy" | "CiliumNetworkPolicy"))
        else {
            continue;
        };
        // The metadata only: a mesh policy names the web pods in its spec, as a peer.
        let spec = lines
            .iter()
            .position(|l| *l == "spec:")
            .unwrap_or(lines.len());
        let metadata = &lines[..spec];
        if !metadata
            .iter()
            .any(|l| l.trim() == "app.kubernetes.io/component: web")
        {
            continue;
        }
        let name = metadata
            .iter()
            .find_map(|l| l.strip_prefix("  name: "))
            .map_or("?", str::trim);
        policies.push(WebPolicy {
            kind,
            name,
            spec: lines[spec..].to_vec(),
        });
    }
    policies
}

/// What lets the web pods reach more than the members' API and DNS in a render: a policy port
/// other than 8080 and 53, egress left unrestricted, or an egress rule without ports (which
/// allows every port). The console must never reach the mesh's own ports (8787, 8790, 8791, 9464,
/// 8788).
pub fn web_policy_violations(render: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut note = |text: String| {
        if !found.contains(&text) {
            found.push(text);
        }
    };
    for WebPolicy { kind, name, spec } in web_policies(render) {
        for line in &spec {
            let entry = line.trim().trim_start_matches("- ");
            if let Some(port) = entry
                .strip_prefix("port: ")
                .map(|v| v.trim().trim_matches('"'))
                && !WEB_POLICY_PORTS.contains(&port)
            {
                note(format!("{kind} {name} opens port {port} to the web pods"));
            }
        }
        let restricted = if kind == "NetworkPolicy" {
            spec.iter().any(|l| l.trim() == "- Egress")
        } else {
            spec.contains(&"  egress:")
        };
        if !restricted {
            note(format!(
                "{kind} {name} does not restrict the web pods' egress"
            ));
            continue;
        }
        let Some(start) = spec.iter().position(|l| *l == "  egress:") else {
            continue;
        };
        // Each rule (`    - ` under `  egress:`) must name its ports.
        let mut rules: Vec<bool> = Vec::new();
        for line in spec[start + 1..]
            .iter()
            .take_while(|l| l.is_empty() || l.starts_with("   "))
        {
            if line.trim_start().starts_with('#') {
                continue;
            }
            if line.starts_with("    - ") {
                rules.push(false);
            }
            let entry = line.trim().trim_start_matches("- ");
            if let Some(has_ports) = rules.last_mut()
                && (entry.starts_with("ports:") || entry.starts_with("toPorts:"))
            {
                *has_ports = true;
            }
        }
        if rules.iter().any(|has_ports| !has_ports) {
            note(format!(
                "{kind} {name} has an egress rule without ports for the web pods"
            ));
        }
    }
    found
}

/// The `*.yaml` files of a directory, sorted by name, as (stem, path).
fn yaml_files(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "yaml")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            files.push((stem.to_string(), path));
        }
    }
    files.sort();
    if files.is_empty() {
        bail!("no *.yaml files in {}", dir.display());
    }
    Ok(files)
}

/// A helm invocation that cannot see the user's Helm settings. It still reads the kubeconfig, so
/// callers that reach a cluster must name its context (`--kube-context`).
pub fn helm_cluster_command(helm: &Path, root: &Path) -> Command {
    let home = helm_home(root);
    let mut cmd = Command::new(helm);
    cmd.current_dir(root)
        .env("HELM_CACHE_HOME", home.join("cache"))
        .env("HELM_CONFIG_HOME", home.join("config"))
        .env("HELM_DATA_HOME", home.join("data"))
        .env_remove("HELM_KUBECONTEXT")
        .env_remove("HELM_NAMESPACE");
    cmd
}

fn helm_home(root: &Path) -> PathBuf {
    root.join("target").join("tools").join("helm-home")
}

/// A helm invocation that cannot see the user's Helm settings or kube context.
fn helm_command(helm: &Path, root: &Path) -> Command {
    let mut cmd = helm_cluster_command(helm, root);
    cmd.env("KUBECONFIG", helm_home(root).join("no-kubeconfig"));
    cmd
}

/// `helm template` with these values files layered in order.
fn render(helm: &Path, root: &Path, values: &[&Path]) -> Result<Output> {
    render_with(helm, root, values, &[])
}

/// `helm template` with these values files layered in order, then these `--set`s.
fn render_with(helm: &Path, root: &Path, values: &[&Path], sets: &[&str]) -> Result<Output> {
    let mut cmd = helm_command(helm, root);
    cmd.args(["template", RELEASE, CHART_DIR]).args([
        "--namespace",
        NAMESPACE,
        "--kube-version",
        KUBE_VERSION,
    ]);
    for v in values {
        cmd.arg("--values").arg(v);
    }
    for s in sets {
        cmd.args(["--set", s]);
    }
    cmd.output().context("running helm template")
}

/// The StatefulSet's `checksum/config` pod annotation in a render: what rolls the members.
pub fn config_checksum(render: &str) -> Option<&str> {
    render
        .lines()
        .find_map(|l| l.trim().strip_prefix("checksum/config: "))
        .map(str::trim)
}

/// The `checksum/config` of a render of `values` with `sets`.
fn rendered_checksum(helm: &Path, root: &Path, values: &Path, sets: &[&str]) -> Result<String> {
    let out = render_with(helm, root, &[values], sets)?;
    if !out.status.success() {
        bail!("helm template {sets:?} failed:\n{}", stderr(&out));
    }
    let text = String::from_utf8(out.stdout).context("the render is not UTF-8")?;
    config_checksum(&text)
        .map(str::to_string)
        .context("the render has no checksum/config annotation")
}

/// What rolls the members (`checksum/config`) and what does not. A member's address is part of
/// its config: with a LoadBalancer each, moving any member's address must roll the members, or
/// a running member would keep advertising the old one. Scaling (into spare addresses) must not.
fn rolling_check(helm: &Path, root: &Path, tests: &Path) -> Result<()> {
    let lb = tests.join("values").join("loadBalancer.yaml");
    let base = rendered_checksum(helm, root, &lb, &[])?;
    let moved = rendered_checksum(
        helm,
        root,
        &lb,
        &["mesh.exposure.loadBalancer.ips={192.0.2.10,192.0.2.21,192.0.2.12,192.0.2.13}"],
    )?;
    if moved == base {
        bail!("loadBalancer: moving ips[1] leaves checksum/config as it is, so no member rolls");
    }
    let spare = rendered_checksum(helm, root, &lb, &["mesh.replicas=4"])?;
    if spare != base {
        bail!(
            "loadBalancer: scaling into a spare address changes checksum/config (rolls every member)"
        );
    }
    let default = tests.join("values").join(format!("{DETERMINISM_SET}.yaml"));
    let base = rendered_checksum(helm, root, &default, &[])?;
    let scaled = rendered_checksum(helm, root, &default, &["mesh.replicas=4"])?;
    if scaled != base {
        bail!("clusterIP: scaling changes checksum/config (rolls every member)");
    }
    Ok(())
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_string()
}

/// `cargo xtask helm lint`.
pub fn lint(root: &Path) -> Result<()> {
    let helm = HELM.fetch(root)?;
    let chart = root.join(CHART_DIR);
    let mut failed = Vec::new();
    for (set, path) in yaml_files(&chart.join("tests").join("values"))? {
        let out = helm_command(&helm, root)
            .args(["lint", "--strict", CHART_DIR])
            .args(["--namespace", NAMESPACE, "--kube-version", KUBE_VERSION])
            .arg("--values")
            .arg(&path)
            .output()
            .context("running helm lint")?;
        if out.status.success() {
            println!("ok    lint {set}");
        } else {
            println!(
                "FAIL  lint {set}\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                stderr(&out)
            );
            failed.push(set);
        }
    }
    if !failed.is_empty() {
        bail!("helm lint failed for: {}", failed.join(", "));
    }
    Ok(())
}

/// `cargo xtask helm test [--update]`.
pub fn test(root: &Path, update: bool) -> Result<()> {
    let helm = HELM.fetch(root)?;
    let kubeconform = KUBECONFORM.fetch(root)?;
    let chart = root.join(CHART_DIR);
    let tests = chart.join("tests");
    let renders = root.join("target").join("helm").join("renders");
    if renders.exists() {
        fs::remove_dir_all(&renders).with_context(|| format!("clearing {}", renders.display()))?;
    }
    fs::create_dir_all(&renders)?;
    let mut failures: Vec<String> = Vec::new();
    let mut check = |name: String, result: Result<()>| match result {
        Ok(()) => println!("ok    {name}"),
        Err(e) => {
            println!("FAIL  {name}: {e:#}");
            failures.push(name);
        }
    };

    let sets = yaml_files(&tests.join("values"))?;
    for (golden, _) in yaml_files(&tests.join("golden"))? {
        if !sets.iter().any(|(name, _)| name == &golden) {
            check(
                format!("golden {golden} has a values file"),
                Err(anyhow::anyhow!(
                    "no matching tests/values/{golden}.yaml; review the obsolete golden"
                )),
            );
        }
    }
    for (set, values) in &sets {
        let result = (|| {
            let out = render(&helm, root, &[values])?;
            if !out.status.success() {
                bail!("helm template failed:\n{}", stderr(&out));
            }
            let text = String::from_utf8(out.stdout).context("the render is not UTF-8")?;
            fs::write(renders.join(format!("{set}.yaml")), &text)?;
            let golden = tests.join("golden").join(format!("{set}.yaml"));
            if update {
                fs::write(&golden, &text)
                    .with_context(|| format!("writing {}", golden.display()))?;
                return Ok(());
            }
            let expected = fs::read_to_string(&golden)
                .with_context(|| format!("reading {}", golden.display()))?;
            match golden_diff(&expected, &text) {
                None => Ok(()),
                Some(diff) => bail!(
                    "differs from {}: {diff} (run `cargo xtask helm test --update` and review the diff)",
                    golden.strip_prefix(root).unwrap_or(&golden).display()
                ),
            }
        })();
        let verb = if update { "updated" } else { "matches" };
        check(format!("golden {set} ({verb})"), result);
    }

    let default_values = tests.join("values").join(format!("{DETERMINISM_SET}.yaml"));
    check(
        format!("render {DETERMINISM_SET} twice is byte-identical"),
        (|| {
            let first = render(&helm, root, &[&default_values])?;
            let second = render(&helm, root, &[&default_values])?;
            if !first.status.success() || !second.status.success() {
                bail!("helm template failed:\n{}", stderr(&first));
            }
            match golden_diff(
                &String::from_utf8_lossy(&first.stdout),
                &String::from_utf8_lossy(&second.stdout),
            ) {
                None => Ok(()),
                Some(diff) => bail!("two renders differ: {diff}"),
            }
        })(),
    );

    check(
        "package twice (files written at different times) is byte-identical".to_string(),
        package_reproducibility_check(&helm, root),
    );

    for (name, path) in yaml_files(&tests.join("invalid"))? {
        let result = (|| {
            let contents = fs::read_to_string(&path)?;
            let expected = invalid_expectation(&contents)
                .context("the first line must be `# expect: <text the error contains>`")?;
            // Each invalid file is one change to the default set, so it fails for one reason.
            let out = render(&helm, root, &[&default_values, &path])?;
            if out.status.success() {
                bail!("rendered, but should have failed with {expected:?}");
            }
            let err = stderr(&out);
            if !err.contains(expected) {
                bail!("failed, but the error does not contain {expected:?}:\n{err}");
            }
            Ok(())
        })();
        check(format!("invalid {name} is rejected"), result);
    }

    check(
        "no route exposes a mesh port".to_string(),
        (|| {
            let mut found = Vec::new();
            for (set, path) in yaml_files(&renders)? {
                for exposure in mesh_port_exposures(&fs::read_to_string(&path)?) {
                    found.push(format!("{set}: {exposure}"));
                }
            }
            if found.is_empty() {
                Ok(())
            } else {
                bail!("{}", found.join("; "))
            }
        })(),
    );

    check(
        "the web pods reach only the members' API and DNS".to_string(),
        (|| {
            let mut found = Vec::new();
            let mut policies = BTreeSet::new();
            for (set, path) in yaml_files(&renders)? {
                let text = fs::read_to_string(&path)?;
                for policy in web_policies(&text) {
                    policies.insert(policy.kind.to_string());
                }
                for violation in web_policy_violations(&text) {
                    found.push(format!("{set}: {violation}"));
                }
            }
            // Both flavours are rendered somewhere, or this checks nothing.
            for kind in ["NetworkPolicy", "CiliumNetworkPolicy"] {
                if !policies.contains(kind) {
                    found.push(format!("no value set renders a web {kind}"));
                }
            }
            if found.is_empty() {
                Ok(())
            } else {
                bail!("{}", found.join("; "))
            }
        })(),
    );

    check(
        format!("kubeconform -strict (Kubernetes {KUBE_VERSION})"),
        (|| {
            let cache = root.join("target").join("tools").join("kubeconform-cache");
            fs::create_dir_all(&cache)?;
            let local = tests
                .join("schemas")
                .join("{{ .Group }}/{{ .ResourceKind }}_{{ .ResourceAPIVersion }}.json");
            let files: Vec<PathBuf> = yaml_files(&renders)?.into_iter().map(|(_, p)| p).collect();
            let out = Command::new(&kubeconform)
                .args(["-strict", "-summary", "-kubernetes-version", KUBE_VERSION])
                .arg("-cache")
                .arg(&cache)
                .args(["-schema-location", "default", "-schema-location"])
                .arg(&local)
                .args(&files)
                .output()
                .context("running kubeconform")?;
            let report = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            if !out.status.success() {
                bail!("{}", report.trim());
            }
            println!("      {}", report.trim());
            Ok(())
        })(),
    );

    check(
        "a moved member address rolls the members; scaling does not".to_string(),
        rolling_check(&helm, root, &tests),
    );

    check(
        "every rendered node config loads under the server's validation".to_string(),
        server_config_check(root, &renders),
    );

    check(
        "the README's values table matches values.schema.json".to_string(),
        readme_check(root),
    );

    if !failures.is_empty() {
        bail!(
            "{} helm check(s) failed: {}",
            failures.len(),
            failures.join("; ")
        );
    }
    Ok(())
}

/// Runs `crates/config/tests/helm_rendered.rs` over the fresh renders: each node config in the
/// ConfigMap goes through `Config::load_with`, the loader `meshuptime serve` uses.
fn server_config_check(root: &Path, renders: &Path) -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args([
            "test",
            "--quiet",
            "-p",
            "meshuptime-config",
            "--test",
            "helm_rendered",
        ])
        .env("MESHUPTIME_HELM_RENDERS", renders)
        .current_dir(root)
        .output()
        .context("running cargo test -p meshuptime-config --test helm_rendered")?;
    if !out.status.success() {
        bail!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

/// The images `cargo xtask helm package --digest <image>=<digest>` pins, and the values key each
/// digest is written to.
pub const DIGEST_KEYS: [(&str, &[&str]); 2] = [
    ("node", &["image", "digest"]),
    ("web", &["web", "image", "digest"]),
];

/// `--digest <image>=sha256:<64 hex>`: the values key it is written to, and the digest.
pub fn parse_digest(arg: &str) -> Result<(&'static [&'static str], &str)> {
    let (image, digest) = arg
        .split_once('=')
        .with_context(|| format!("--digest {arg:?}: expected <image>=sha256:<hex>"))?;
    let key = DIGEST_KEYS
        .iter()
        .find(|(name, _)| *name == image)
        .map(|(_, key)| *key)
        .with_context(|| format!("--digest {arg:?}: unknown image {image:?} (node or web)"))?;
    let valid = digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    if !valid {
        bail!("--digest {arg:?}: the digest must be sha256:<64 lowercase hex digits>");
    }
    Ok((key, digest))
}

/// A SemVer 2 version with no leading `v` (`1.2.3`, `1.2.3-rc.1`): the chart's version, which is
/// also its tag in the OCI registry.
pub fn is_chart_version(version: &str) -> bool {
    // An OCI image tag cannot contain SemVer build metadata (`+`). The CI
    // chart rule accepts precisely this release subset, including prereleases.
    let (core, pre) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let number = |p: &str| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && (p == "0" || !p.starts_with('0'))
    };
    let identifiers = |s: &str| {
        s.split('.').all(|p| {
            number(p)
                || (p.bytes().any(|b| !b.is_ascii_digit())
                    && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        })
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| number(p)) && pre.is_none_or(identifiers)
}

/// `yaml` with the scalar at `key` (a path of block-mapping keys) set to `value`, quoted. The key
/// must be there exactly once; every other line, comments included, is kept as it is.
pub fn stamp_value(yaml: &str, key: &[&str], value: &str) -> Result<String> {
    let lines: Vec<&str> = yaml.split_inclusive('\n').collect();
    // The mapping keys (and `-` for sequence items) enclosing the current line, with their indent.
    let mut path: Vec<(usize, &str)> = Vec::new();
    // Inside a block scalar (`|`, `>`) opened at this indent: its lines are text, not keys.
    let mut block_scalar: Option<usize> = None;
    let mut found: Vec<(usize, usize, &str)> = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let text = line.trim_end_matches(['\n', '\r']);
        let content = text.trim_start_matches(' ');
        let indent = text.len() - content.len();
        if let Some(opened) = block_scalar {
            if content.is_empty() || indent > opened {
                continue;
            }
            block_scalar = None;
        }
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        while path.last().is_some_and(|(i, _)| *i >= indent) {
            path.pop();
        }
        if content == "-" || content.starts_with("- ") {
            path.push((indent, "-"));
            continue;
        }
        let Some((name, rest)) = content.split_once(':') else {
            continue;
        };
        if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
            continue;
        }
        let rest = rest.trim();
        path.push((indent, name));
        if rest.starts_with(['|', '>']) {
            block_scalar = Some(indent);
        }
        if path.iter().map(|(_, k)| *k).eq(key.iter().copied()) {
            if rest.is_empty() || block_scalar.is_some() {
                bail!("{} is not a plain scalar", key.join("."));
            }
            found.push((n, indent, name));
        }
    }
    let (n, indent, name) = match found.as_slice() {
        [one] => *one,
        [] => bail!("no {} key", key.join(".")),
        many => bail!("{} is set {} times", key.join("."), many.len()),
    };
    let ending = &lines[n][lines[n].trim_end_matches(['\n', '\r']).len()..];
    let mut out = String::with_capacity(yaml.len() + value.len());
    for (i, line) in lines.iter().enumerate() {
        if i == n {
            out.push_str(&format!(
                "{}{name}: \"{value}\"{ending}",
                " ".repeat(indent)
            ));
        } else {
            out.push_str(line);
        }
    }
    Ok(out)
}

/// Copies the folder `from` to `to`, which must not exist yet: folders and regular files only.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to).with_context(|| format!("creating {}", to.display()))?;
    for entry in fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry?;
        let (source, dest) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&source, &dest)?;
        } else if kind.is_file() {
            fs::copy(&source, &dest).with_context(|| format!("copying {}", source.display()))?;
        } else {
            bail!("{} is neither a file nor a folder", source.display());
        }
    }
    Ok(())
}

/// A copy of `chart` inside `stage`, with these digests written into its values.yaml. The chart
/// itself is never modified.
fn stage_chart(chart: &Path, stage: &Path, digests: &[(&[&str], &str)]) -> Result<PathBuf> {
    let name = chart
        .file_name()
        .context("the chart path has no folder name")?;
    let staged = stage.join(name);
    copy_tree(chart, &staged)?;
    if !digests.is_empty() {
        let values = staged.join("values.yaml");
        let mut text =
            fs::read_to_string(&values).with_context(|| format!("reading {}", values.display()))?;
        for (key, digest) in digests {
            text = stamp_value(&text, key, digest).context("pinning an image digest")?;
        }
        fs::write(&values, text)?;
    }
    Ok(staged)
}

/// `helm package` of a staged chart into `dest`; returns the archive's path.
fn helm_package(
    helm: &Path,
    root: &Path,
    staged: &Path,
    version: &str,
    app_version: &str,
    dest: &Path,
) -> Result<PathBuf> {
    fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?;
    let out = helm_command(helm, root)
        .arg("package")
        .arg(staged)
        .args(["--version", version, "--app-version", app_version])
        .arg("--destination")
        .arg(dest)
        // Helm stores each file's modification time in the archive, so a fresh checkout (or this
        // staging copy) would change its bytes. With SOURCE_DATE_EPOCH every entry carries that
        // time instead; helm already writes uid/gid 0, no user or group names, a fixed entry
        // order and a gzip header without a name or time, so the archive is byte-identical.
        .env("SOURCE_DATE_EPOCH", "0")
        .output()
        .context("running helm package")?;
    if !out.status.success() {
        bail!("helm package failed:\n{}", stderr(&out));
    }
    let archive = dest.join(format!("{CHART_NAME}-{version}.tgz"));
    if !archive.is_file() {
        bail!("helm package did not write {}", archive.display());
    }
    Ok(archive)
}

/// Sets the modification time of every file under `dir`.
fn set_mtimes(dir: &Path, time: SystemTime) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            set_mtimes(&path, time)?;
        } else {
            fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(time))
                .with_context(|| format!("setting the time of {}", path.display()))?;
        }
    }
    Ok(())
}

/// Packages the chart twice, staged with its files written at different times (a CI checkout
/// and a laptop's): the two archives must be byte-identical and carry the digests they were given.
fn package_reproducibility_check(helm: &Path, root: &Path) -> Result<()> {
    let node = format!("node=sha256:{}", "1".repeat(64));
    let web = format!("web=sha256:{}", "2".repeat(64));
    let pins = [parse_digest(&node)?, parse_digest(&web)?];
    let mut hashes = Vec::new();
    for written in [1_000_000_000, 1_700_000_000] {
        let tmp = tempfile::tempdir().context("creating a staging folder")?;
        let staged = stage_chart(&root.join(CHART_DIR), tmp.path(), &pins)?;
        set_mtimes(
            &staged,
            SystemTime::UNIX_EPOCH + Duration::from_secs(written),
        )?;
        let dest = tmp.path().join("out");
        let archive = helm_package(helm, root, &staged, "0.1.0", "v0.1.0", &dest)?;
        hashes.push(hex::encode(Sha256::digest(fs::read(&archive)?)));
        let shown = helm_command(helm, root)
            .args(["show", "values"])
            .arg(&archive)
            .output()
            .context("running helm show values")?;
        let values = String::from_utf8_lossy(&shown.stdout);
        for (key, digest) in &pins {
            let line = format!("{}digest: \"{digest}\"\n", "  ".repeat(key.len() - 1));
            if !values.contains(&line) {
                bail!(
                    "the archive's values do not pin {} to {digest}",
                    key.join(".")
                );
            }
        }
    }
    if hashes[0] != hashes[1] {
        bail!(
            "the archives differ (sha256 {} vs {})",
            hashes[0],
            hashes[1]
        );
    }
    Ok(())
}

/// What `cargo xtask helm package` is given.
pub struct PackageOptions<'a> {
    /// Stamp repositories alongside their digests when packaging for a registry.
    pub registry_image: Option<&'a str>,
    /// The chart's version (SemVer, no leading `v`).
    pub version: &'a str,
    /// The chart's appVersion: the tag the images were pushed under.
    pub app_version: &'a str,
    /// `<image>=sha256:<hex>`, at most one per image.
    pub digests: &'a [String],
    /// Where the archive is written.
    pub out: &'a Path,
}

/// `cargo xtask helm package`: the chart, with these image digests in a copy of its values.yaml,
/// as a byte-reproducible archive in `out`. Prints the archive's SHA-256 and path.
pub fn package(root: &Path, options: &PackageOptions) -> Result<()> {
    let PackageOptions {
        registry_image,
        version,
        app_version,
        digests,
        out,
    } = *options;
    if !is_chart_version(version) {
        bail!("--version {version:?}: expected a SemVer version without a leading v, e.g. 1.2.3");
    }
    if app_version.is_empty() || app_version.contains(char::is_whitespace) {
        bail!("--app-version {app_version:?}: expected the image tag, e.g. v1.2.3");
    }
    let mut pins: Vec<(&[&str], &str)> = Vec::new();
    for arg in digests {
        let (key, digest) = parse_digest(arg)?;
        if pins.iter().any(|(k, _)| *k == key) {
            bail!("--digest {arg:?}: that image's digest is already given");
        }
        pins.push((key, digest));
    }
    let repositories;
    if let Some(prefix) = registry_image {
        let component = |s: &str| {
            let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
            s.bytes().next().is_some_and(alnum)
                && s.bytes().last().is_some_and(alnum)
                && s.bytes().all(|b| alnum(b) || b".-_".contains(&b))
        };
        if !prefix.split_once('/').is_some_and(|(server, path)| {
            let (host, port) = server
                .split_once(':')
                .map_or((server, None), |(h, p)| (h, Some(p)));
            component(host)
                && port.is_none_or(|p| p.parse::<u16>().is_ok_and(|v| v != 0))
                && path.split('/').all(component)
        }) {
            bail!(
                "--registry-image needs a lowercase registry/project path, without a tag, digest or scheme"
            );
        }
        repositories = [format!("{prefix}/node"), format!("{prefix}/web")];
        pins.push((&["image", "repository"], &repositories[0]));
        pins.push((&["web", "image", "repository"], &repositories[1]));
    }
    let helm = HELM.fetch(root)?;
    let out = std::env::current_dir()?.join(out);
    let stage = tempfile::tempdir().context("creating a staging folder")?;
    let staged = stage_chart(&root.join(CHART_DIR), stage.path(), &pins)?;
    for (key, digest) in &pins {
        println!("pinned {} = {digest}", key.join("."));
    }
    let archive = helm_package(&helm, root, &staged, version, app_version, &out)?;
    let bytes = fs::read(&archive).with_context(|| format!("reading {}", archive.display()))?;
    println!(
        "{}  {}",
        hex::encode(Sha256::digest(&bytes)),
        archive.display()
    );
    Ok(())
}

/// The value paths the chart README's values table lists: the first cell, in backticks, of each
/// row under the `## Values` heading (up to the next `## ` heading).
pub fn readme_value_paths(readme: &str) -> Vec<String> {
    let mut in_values = false;
    let mut paths = Vec::new();
    for line in readme.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            in_values = heading.trim() == "Values";
            continue;
        }
        if !in_values {
            continue;
        }
        if let Some(rest) = line.strip_prefix("| `")
            && let Some((path, _)) = rest.split_once('`')
        {
            paths.push(path.to_string());
        }
    }
    paths
}

/// Follows `$ref`s into the schema's own definitions.
fn resolve_ref<'a>(
    root: &'a serde_json::Value,
    mut node: &'a serde_json::Value,
) -> &'a serde_json::Value {
    // A schema's references are not cyclic through `$ref` alone; the bound only stops a typo.
    for _ in 0..16 {
        let Some(target) = node
            .get("$ref")
            .and_then(|r| r.as_str())
            .and_then(|r| r.strip_prefix('#'))
            .and_then(|pointer| root.pointer(pointer))
        else {
            break;
        };
        node = target;
    }
    node
}

/// What is wrong with the README's values table against `values.schema.json`: a listed path the
/// schema does not define, a top-level schema property no row lists, or no table at all.
pub fn readme_value_problems(readme: &str, schema: &serde_json::Value) -> Vec<String> {
    let paths = readme_value_paths(readme);
    if paths.is_empty() {
        return vec!["the README has no values table under `## Values`".to_string()];
    }
    let mut problems = Vec::new();
    for path in &paths {
        let mut node = schema;
        let mut defined = true;
        for key in path.split('.') {
            node = resolve_ref(schema, node);
            match node.get("properties").and_then(|p| p.get(key)) {
                Some(next) => node = next,
                None => {
                    defined = false;
                    break;
                }
            }
        }
        if !defined {
            problems.push(format!("lists `{path}`, which the schema does not define"));
        }
    }
    let listed: BTreeSet<&str> = paths.iter().filter_map(|p| p.split('.').next()).collect();
    if let Some(top) = schema.get("properties").and_then(|p| p.as_object()) {
        for key in top.keys() {
            if !listed.contains(key.as_str()) {
                problems.push(format!("does not list the top-level value `{key}`"));
            }
        }
    }
    problems
}

/// The README's values table matches the schema (no helm needed).
fn readme_check(root: &Path) -> Result<()> {
    let chart = root.join(CHART_DIR);
    let readme_path = chart.join("README.md");
    let readme = fs::read_to_string(&readme_path)
        .with_context(|| format!("reading {}", readme_path.display()))?;
    let schema_path = chart.join("values.schema.json");
    let schema: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&schema_path)
            .with_context(|| format!("reading {}", schema_path.display()))?,
    )
    .with_context(|| format!("parsing {}", schema_path.display()))?;
    let problems = readme_value_problems(&readme, &schema);
    if problems.is_empty() {
        Ok(())
    } else {
        bail!("{}", problems.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE_DIGEST: &str =
        "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    const WEB_DIGEST: &str =
        "sha256:2222222222222222222222222222222222222222222222222222222222222222";

    /// `cargo xtask helm test` runs the same check (the CI `helm` job), so plain `cargo test`
    /// needs no helm.
    #[test]
    #[ignore = "needs the pinned helm (downloads on first run)"]
    fn package_twice_is_byte_identical() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let helm = HELM.fetch(root).unwrap();
        package_reproducibility_check(&helm, root).unwrap();
    }

    #[test]
    #[ignore = "downloads the pinned Helm into a cold tool cache"]
    fn simultaneous_cold_fetches_install_one_working_helm() {
        let cache = tempfile::tempdir().unwrap();
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        let bin = HELM.fetch(cache.path()).unwrap();
                        let out = Command::new(bin)
                            .args(["version", "--short"])
                            .output()
                            .unwrap();
                        assert!(out.status.success());
                        assert!(
                            String::from_utf8(out.stdout)
                                .unwrap()
                                .starts_with(HELM.version)
                        );
                    })
                })
                .collect();
            for worker in workers {
                worker.join().unwrap();
            }
        });
    }

    #[test]
    fn digests_are_written_to_their_keys_only() {
        let values = "# image:\n#   digest: x\nimage:\n  repository: r/node\n  # sha256:…\n  digest: \"\"\n  pullPolicy: IfNotPresent\nmesh:\n  image:\n    digest: \"\"\n  config: |\n    image:\n      digest: in a block scalar\n  list:\n    - image:\n        digest: \"\"\nweb:\n  enabled: false\n  image:\n    repository: r/web\n    digest: \"\"\n";
        let node = stamp_value(values, &["image", "digest"], NODE_DIGEST).unwrap();
        let web = stamp_value(&node, &["web", "image", "digest"], WEB_DIGEST).unwrap();
        let expected = values
            .replacen(
                "  digest: \"\"\n  pullPolicy",
                &format!("  digest: \"{NODE_DIGEST}\"\n  pullPolicy"),
                1,
            )
            .replacen(
                "    repository: r/web\n    digest: \"\"\n",
                &format!("    repository: r/web\n    digest: \"{WEB_DIGEST}\"\n"),
                1,
            );
        assert_eq!(web, expected);
        // The file's own line endings are kept.
        let crlf = stamp_value("image:\r\n  digest: \"\"\r\n", &["image", "digest"], "d").unwrap();
        assert_eq!(crlf, "image:\r\n  digest: \"d\"\r\n");
    }

    #[test]
    fn a_digest_key_must_be_one_plain_scalar() {
        let err = |yaml: &str| {
            stamp_value(yaml, &["image", "digest"], NODE_DIGEST)
                .unwrap_err()
                .to_string()
        };
        assert_eq!(err("image:\n  tag: \"\"\n"), "no image.digest key");
        assert_eq!(
            err("web:\n  image:\n    digest: \"\"\n"),
            "no image.digest key"
        );
        assert_eq!(
            err("image:\n  digest: \"\"\nimage:\n  digest: \"\"\n"),
            "image.digest is set 2 times"
        );
        assert_eq!(
            err("image:\n  digest:\n    sha: x\n"),
            "image.digest is not a plain scalar"
        );
        assert_eq!(
            err("image:\n  digest: |\n    x\n"),
            "image.digest is not a plain scalar"
        );
    }

    #[test]
    fn digest_arguments_name_an_image_and_a_sha256() {
        let node = format!("node={NODE_DIGEST}");
        let (key, digest) = parse_digest(&node).unwrap();
        assert_eq!((key, digest), (&["image", "digest"][..], NODE_DIGEST));
        let (key, _) = parse_digest(&format!("web={WEB_DIGEST}")).unwrap();
        assert_eq!(key, ["web", "image", "digest"]);
        for bad in [
            NODE_DIGEST.to_string(),
            format!("app={NODE_DIGEST}"),
            "node=sha256:abc".to_string(),
            format!("node=sha256:{}", "A".repeat(64)),
            format!("node={}", NODE_DIGEST.replace("sha256", "sha512")),
            format!("node= {NODE_DIGEST}"),
        ] {
            assert!(parse_digest(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn chart_versions_are_semver_without_a_v() {
        for good in [
            "0.1.0",
            "1.20.3",
            "1.2.3-rc.1",
            "1.2.3-0.beta-2",
            "1.2.3-01a.0",
        ] {
            assert!(is_chart_version(good), "{good}");
        }
        for bad in [
            "v0.1.0",
            "0.1",
            "0.1.0.1",
            "01.2.3",
            "1.2.x",
            "1.2.3-",
            "1.2.3-rc..1",
            "1.2.3+",
            "1.2.3+build.7",
            "1.2.3-01",
            "",
        ] {
            assert!(!is_chart_version(bad), "{bad}");
        }
    }

    #[test]
    fn the_config_checksum_is_read_from_the_pod_annotations() {
        let render = "kind: StatefulSet\n  template:\n    metadata:\n      annotations:\n        # Rolls the members.\n        checksum/config: 04caea8e\n        team: sre\n";
        assert_eq!(config_checksum(render), Some("04caea8e"));
        assert_eq!(config_checksum("kind: Service\n"), None);
    }

    #[test]
    fn golden_diff_reports_the_first_differing_line() {
        assert_eq!(golden_diff("a\nb\n", "a\nb\n"), None);
        let diff = golden_diff("a\nb\nc\nd\n", "a\nb\nx\ny\n").unwrap();
        assert!(diff.starts_with("line 3:"), "{diff}");
        assert!(diff.contains("\"c\"") && diff.contains("\"x\""), "{diff}");
        assert!(!diff.contains("\"y\""), "only the first difference: {diff}");
        let shorter = golden_diff("a\nb\n", "a\n").unwrap();
        assert!(shorter.starts_with("line 2:"), "{shorter}");
        assert!(shorter.contains("end of file"), "{shorter}");
        let empty_golden = golden_diff("", "kind: Service\n").unwrap();
        assert!(empty_golden.starts_with("line 1:"), "{empty_golden}");
        let newline = golden_diff("a\n", "a").unwrap();
        assert!(newline.contains("final newline"), "{newline}");
    }

    #[test]
    fn invalid_expectation_is_read_from_the_first_line() {
        assert_eq!(
            invalid_expectation("# expect: authority\nmesh: {}\n"),
            Some("authority")
        );
        assert_eq!(
            invalid_expectation("#expect:   additional properties  \n"),
            Some("additional properties")
        );
        assert_eq!(invalid_expectation("mesh: {}\n# expect: authority\n"), None);
        assert_eq!(
            invalid_expectation("# a comment\n# expect: authority\n"),
            None
        );
        assert_eq!(invalid_expectation("# expect:\n"), None);
        assert_eq!(invalid_expectation(""), None);
    }

    #[test]
    fn mesh_ports_behind_a_route_are_found() {
        let route = "kind: HTTPRoute\nspec:\n  rules:\n    - backendRefs:\n        - name: m-api\n          port: 8080\n---\nkind: HTTPRoute\nspec:\n  rules:\n    - backendRefs:\n        - name: m-0\n          port: 8790\n";
        assert_eq!(
            mesh_port_exposures(route),
            ["HTTPRoute routes to mesh-only port 8790"]
        );
        let ingress = "kind: Ingress\nspec:\n  rules:\n    - http:\n        paths:\n          - backend:\n              service:\n                name: m-metrics\n                port:\n                  number: 9464\n";
        assert_eq!(
            mesh_port_exposures(ingress),
            ["Ingress routes to mesh-only port 9464"]
        );
        let named = ingress.replace("number: 9464", "name: gossip");
        assert_eq!(
            mesh_port_exposures(&named),
            ["Ingress routes to mesh-only port gossip"]
        );
        // A Service listing the same ports is not a route.
        let service = "kind: Service\nspec:\n  ports:\n    - port: 8790\n    - name: gossip\n";
        assert!(mesh_port_exposures(service).is_empty());
        let fine = ingress.replace("number: 9464", "number: 8080");
        assert!(mesh_port_exposures(&fine).is_empty());
    }

    #[test]
    fn web_policies_open_only_the_api_and_dns() {
        let kubernetes = "kind: NetworkPolicy\nmetadata:\n  name: m-web\n  labels:\n    app.kubernetes.io/component: web\nspec:\n  policyTypes:\n    - Ingress\n    - Egress\n  ingress:\n    - from:\n        - podSelector: {}\n      ports:\n        - protocol: TCP\n          port: 8080\n  egress:\n    # The members' API.\n    - to:\n        - podSelector: {}\n      ports:\n        - protocol: TCP\n          port: 8080\n    - to:\n        - namespaceSelector: {}\n      ports:\n        - protocol: UDP\n          port: 53\n";
        assert!(
            web_policy_violations(kubernetes).is_empty(),
            "{:?}",
            web_policy_violations(kubernetes)
        );
        let cilium = "kind: CiliumNetworkPolicy\nmetadata:\n  name: m-web\n  labels:\n    app.kubernetes.io/component: web\nspec:\n  ingress:\n    - {}\n  egress:\n    - toEndpoints:\n        - matchLabels: {}\n      toPorts:\n        - ports:\n            - port: \"8080\"\n              protocol: TCP\n";
        assert!(
            web_policy_violations(cilium).is_empty(),
            "{:?}",
            web_policy_violations(cilium)
        );
        // A mesh port, by number, quoted or not.
        assert_eq!(
            web_policy_violations(&kubernetes.replacen("port: 8080", "port: 8791", 2)),
            ["NetworkPolicy m-web opens port 8791 to the web pods"]
        );
        assert_eq!(
            web_policy_violations(&cilium.replace("\"8080\"", "\"8790\"")),
            ["CiliumNetworkPolicy m-web opens port 8790 to the web pods"]
        );
        // Egress left open: not restricted at all, or a rule without ports.
        assert_eq!(
            web_policy_violations(&kubernetes.replace("    - Egress\n", "")),
            ["NetworkPolicy m-web does not restrict the web pods' egress"]
        );
        assert_eq!(
            web_policy_violations(&cilium.replace("  egress:\n", "  egressDeny:\n")),
            ["CiliumNetworkPolicy m-web does not restrict the web pods' egress"]
        );
        let open = kubernetes.replace("  egress:\n", "  egress:\n    - {}\n");
        assert_eq!(
            web_policy_violations(&open),
            ["NetworkPolicy m-web has an egress rule without ports for the web pods"]
        );
        // The mesh's own policy opens the mesh ports, and is not the web pods'.
        let mesh = kubernetes
            .replace("component: web", "component: mesh")
            .replace("port: 8080", "port: 8791");
        assert!(web_policy_violations(&mesh).is_empty());
    }

    #[test]
    fn every_tool_pins_each_supported_platform() {
        for tool in TOOLS {
            for platform in ["darwin-arm64", "darwin-amd64", "linux-amd64", "linux-arm64"] {
                let asset = tool
                    .asset(platform)
                    .unwrap_or_else(|| panic!("{} has no {platform} pin", tool.name));
                assert_eq!(asset.sha256.len(), 64, "{} {platform}", tool.name);
                assert!(
                    asset
                        .sha256
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                    "{} {platform}: lowercase hex",
                    tool.name
                );
            }
            assert!(tool.asset("windows-amd64").is_none());
        }
    }

    #[test]
    fn download_urls_and_paths_are_versioned() {
        assert_eq!(
            HELM.download_url("linux-amd64"),
            "https://get.helm.sh/helm-v4.3.0-linux-amd64.tar.gz"
        );
        assert_eq!(
            KUBECONFORM.download_url("darwin-arm64"),
            "https://github.com/yannh/kubeconform/releases/download/v0.8.0/kubeconform-darwin-arm64.tar.gz"
        );
        assert_eq!(
            K3D.download_url("linux-arm64"),
            "https://github.com/k3d-io/k3d/releases/download/v5.9.0/k3d-linux-arm64"
        );
        assert_eq!(
            HELM.binary_path(Path::new("/r")),
            Path::new("/r/target/tools/helm-v4.3.0/helm")
        );
    }

    const README_SCHEMA: &str = r##"{
      "properties": {
        "image": {"$ref": "#/definitions/image"},
        "mesh": {"properties": {"replicas": {"type": "integer"}}},
        "web": {"properties": {"enabled": {"type": "boolean"}}}
      },
      "definitions": {"image": {"properties": {"tag": {"type": "string"}}}}
    }"##;

    fn readme_with(rows: &[&str]) -> String {
        let table: Vec<String> = rows.iter().map(|r| format!("| `{r}` | x | y |")).collect();
        format!(
            "# Chart\n\n| `not.a.value` | before the section |\n\n## Values\n\n| Value | Default | Description |\n|---|---|---|\n{}\n\n## Next\n\n| `after.section` | x |\n",
            table.join("\n")
        )
    }

    fn readme_problems(rows: &[&str]) -> Vec<String> {
        let schema: serde_json::Value = serde_json::from_str(README_SCHEMA).unwrap();
        readme_value_problems(&readme_with(rows), &schema)
    }

    #[test]
    fn readme_lists_every_top_level_value() {
        // Nested rows count for their top-level key, and `$ref`s are followed.
        assert_eq!(
            readme_problems(&["image.tag", "mesh.replicas", "web"]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn readme_missing_a_top_level_value_fails() {
        assert_eq!(
            readme_problems(&["image.tag", "mesh.replicas"]),
            vec!["does not list the top-level value `web`".to_string()]
        );
    }

    #[test]
    fn readme_listing_an_unknown_value_fails() {
        assert_eq!(
            readme_problems(&["image.tag", "image.nope", "mesh.replicas", "web", "extra"]),
            vec![
                "lists `image.nope`, which the schema does not define".to_string(),
                "lists `extra`, which the schema does not define".to_string(),
            ]
        );
    }

    #[test]
    fn readme_without_a_values_table_fails() {
        let schema: serde_json::Value = serde_json::from_str(README_SCHEMA).unwrap();
        assert_eq!(
            readme_value_problems("# Chart\n\n| `image` | x |\n", &schema).len(),
            1
        );
    }

    #[test]
    fn the_real_readme_matches_the_real_schema() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        readme_check(root).unwrap();
    }
}
