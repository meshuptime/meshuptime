//! `cargo xtask helm e2e [--keep] [--image <ref>] [--web-image <ref>]`: the chart end to end on
//! a throwaway k3d cluster.
//!
//! Builds the node and web images from this checkout (or takes `--image` and `--web-image`),
//! creates the cluster `mu-e2e` from the pinned k3s image (one server, two agents, k3s's own
//! servicelb off), imports both images, and runs the scenarios in order, one PASS/FAIL line
//! each. The cluster is deleted at the end unless `--keep`.
//!
//! Three releases: `meshuptime` in `mu-e2e` (scenarios 1–9 and 11–14; 12 switches its web
//! console on), `lb` in `mu-lb` (its own mesh with a LoadBalancer per member, scenario 10, on a
//! pinned MetalLB) and `join` in `mu-join` (joins the first release's mesh, scenario 11).
//! Scenario 14 revokes the bootstrap token the API checks present, so it runs last.
//!
//! Every kubectl and helm call names the context `k3d-mu-e2e`. The cluster is created without
//! switching the user's current context, and that context is checked and restored right after.
//! Secrets and enrollment packages reach the cluster through kubectl's stdin, and the API token
//! (with the console's cookie) through curl's stdin, so none is ever on a command line or
//! printed.

use crate::cluster;
use crate::corrosion::verify_sha256;
use crate::helm::{CHART_DIR, HELM, K3D, helm_cluster_command};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CLUSTER: &str = "mu-e2e";
const CONTEXT: &str = "k3d-mu-e2e";
/// The cluster's Docker network (k3d names it after the cluster).
const NETWORK: &str = "k3d-mu-e2e";
/// k3d v5.9.0's default k3s, pinned by its multi-platform index digest
/// (`docker buildx imagetools inspect rancher/k3s:v1.35.5-k3s1`).
const K3S_IMAGE: &str = "rancher/k3s:v1.35.5-k3s1@sha256:2074403abe1bded11ef3dde09d457e13be8e0b64c218b1c4f8269b4565cfbc65";
const NAMESPACE: &str = "mu-e2e";
/// The release. Its name contains the chart's, so it is also the fullname <f>.
const RELEASE: &str = "meshuptime";
const VALUES: &str = "deploy/helm/meshuptime/tests/e2e/values.yaml";
/// The Secrets the values file names; the harness creates them, in every release's namespace.
const AUTHORITY_SECRET: &str = "mu-e2e-authority";
const JOIN_SECRET: &str = "mu-e2e-join-token";
const BOOTSTRAP_SECRET: &str = "mu-e2e-bootstrap-token";
/// The enrollment package the `join` release's ordinal 0 joins with (scenario 11).
const JOIN_PACKAGE_SECRET: &str = "mu-join-package";
/// The Secret holding the key of the console's sticky cookie (scenario 12), and its key in it.
const WEB_COOKIE_SECRET: &str = "mu-e2e-web-cookie";
const WEB_COOKIE_KEY: &str = "secret";
/// The web console's image, built from this checkout unless `--web-image` names another.
const WEB_IMAGE: &str = "meshuptime/web:dev";
const WEB_DOCKERFILE: &str = "deploy/docker/web.Dockerfile";
/// The console's replicas in the e2e values: each is checked to honour the other's cookie.
const WEB_REPLICAS: usize = 2;
/// The sticky cookie the console's Caddy sets (deploy/web/upstreams/dns.caddy).
const LB_COOKIE: &str = "mu_lb";

/// A release of the chart the scenarios install.
#[derive(Clone, Copy, Debug)]
struct Release {
    name: &'static str,
    namespace: &'static str,
    /// Its fullname <f>: the release name if it contains the chart's, else `<release>-meshuptime`.
    fullname: &'static str,
}

/// Scenarios 1–9 and 12–14 build on it; scenario 11 joins it.
const MAIN: Release = Release {
    name: RELEASE,
    namespace: NAMESPACE,
    fullname: RELEASE,
};
/// Scenario 10: a mesh of its own, a LoadBalancer per member.
const LB: Release = Release {
    name: "lb",
    namespace: "mu-lb",
    fullname: "lb-meshuptime",
};
const LB_REPLICAS: usize = 3;
/// Scenario 11: joins MAIN's mesh with a package minted on it.
const JOIN: Release = Release {
    name: "join",
    namespace: "mu-join",
    fullname: "join-meshuptime",
};
const JOIN_REPLICAS: usize = 2;

impl Release {
    fn pod(&self, ordinal: usize) -> String {
        format!("{}-{ordinal}", self.fullname)
    }

    fn pods(&self, replicas: usize) -> BTreeSet<String> {
        (0..replicas).map(|i| self.pod(i)).collect()
    }

    /// Selects the release's mesh pods.
    fn selector(&self) -> String {
        format!(
            "app.kubernetes.io/instance={},app.kubernetes.io/component=mesh",
            self.name
        )
    }

    /// Selects the release's web console pods.
    fn web_selector(&self) -> String {
        format!(
            "app.kubernetes.io/instance={},app.kubernetes.io/component=web",
            self.name
        )
    }
}

/// MetalLB, the load balancer of scenario 10, in L2 mode. k3s's own servicelb is off: it hands
/// out node addresses, so the per-member Services, all on 8787/8790/8791 (the advertised ports),
/// would collide on a three-node cluster. Release v0.16.2 (2026-11-04; tag object
/// d3684040055973b1735a98b31e597943541aa761). The manifest is fetched by the tag's commit and
/// checked against its SHA-256, and its two images are pinned by their multi-platform index
/// digests (`docker buildx imagetools inspect quay.io/metallb/<image>:v0.16.2`).
const METALLB_VERSION: &str = "v0.16.2";
const METALLB_MANIFEST_URL: &str = "https://raw.githubusercontent.com/metallb/metallb/37f058643f74370e53f2c66220b11da9d37f1141/config/manifests/metallb-native.yaml";
const METALLB_MANIFEST_SHA256: &str =
    "e5f7c268f114c446dc60aaad71b7cabf861f637743e033e354d7d48592807c6d";
const METALLB_IMAGES: [(&str, &str); 2] = [
    (
        "quay.io/metallb/controller:v0.16.2",
        "sha256:34a6f107f29c4fc6e9d084a7f3bdb781aae7b5ee2b534195a2775ab68c09c503",
    ),
    (
        "quay.io/metallb/speaker:v0.16.2",
        "sha256:01666518b091a6651d68891c802db84b2219495d7e0e41c2e61c46f9976be231",
    ),
];
const METALLB_NAMESPACE: &str = "metallb-system";
/// The address pool; the `lb` release asks for it by annotation.
const METALLB_POOL: &str = "mu-e2e";
/// How long a recreated member may take to be Ready: the chart's startup budget plus slack.
const MEMBER_READY: Duration = Duration::from_secs(420);
const POLL: Duration = Duration::from_secs(2);
/// How long after its wipe a member must be back in the mesh, seeing every other member alive.
/// Includes pod scheduling and storage provisioning. The replacement must verify
/// sync before readiness; reaching this deadline is a failure.
const REJOIN_AFTER_WIPE: Duration = Duration::from_secs(420);
/// The two ways a member's warm-up ends (`crates/mesh/src/runtime.rs`).
const WARMUP_COMPLETE: &str = "warm-up complete: initial sync observed";
const WARMUP_TIMED_OUT: &str = "warm-up timed out";
/// The administrator scenario 14 creates through first-run setup, and the one the revoked
/// bootstrap token then fails to create.
const SETUP_ADMIN: &str = "e2e-first-admin";
const SETUP_REFUSED: &str = "e2e-second-admin";
/// A member's log line once it finds the configured bootstrap token revoked
/// (`apps/server/src/bootstrap.rs`).
const FILE_TOKEN_REVOKED: &str = "the configured bootstrap token was revoked; it is ignored";

pub struct Options {
    pub keep: bool,
    /// A local image to use instead of building `meshuptime/node:dev`.
    pub image: Option<String>,
    /// A local image to use instead of building `meshuptime/web:dev`.
    pub web_image: Option<String>,
}

type Scenario = fn(&mut E2e) -> Result<()>;

/// The scenarios, in the order they run; each builds on the state the previous ones left.
const SCENARIOS: [(&str, Scenario); 14] = [
    (
        "install_with_no_manual_steps",
        E2e::install_with_no_manual_steps,
    ),
    ("replicates_across_pods", E2e::replicates_across_pods),
    (
        "pod_restart_keeps_its_address",
        E2e::pod_restart_keeps_its_address,
    ),
    ("scale_up_auto_joins", E2e::scale_up_auto_joins),
    (
        "wiping_pod0_rejoins_the_same_mesh",
        E2e::wiping_pod0_rejoins_the_same_mesh,
    ),
    (
        "upgrade_rolls_one_at_a_time",
        E2e::upgrade_rolls_one_at_a_time,
    ),
    (
        "works_without_the_bootstrap_token",
        E2e::works_without_the_bootstrap_token,
    ),
    (
        "scaling_outside_the_chart_fails_loudly",
        E2e::scaling_outside_the_chart_fails_loudly,
    ),
    (
        "networkpolicy_keeps_the_mesh_working",
        E2e::networkpolicy_keeps_the_mesh_working,
    ),
    (
        "loadbalancer_mode_forms_a_mesh",
        E2e::loadbalancer_mode_forms_a_mesh,
    ),
    (
        "a_second_release_joins_an_existing_mesh",
        E2e::a_second_release_joins_an_existing_mesh,
    ),
    ("web_console_is_sticky", E2e::web_console_is_sticky),
    (
        "scaling_down_and_up_keeps_the_address",
        E2e::scaling_down_and_up_keeps_the_address,
    ),
    // Last: it revokes the bootstrap token every API check before it presents.
    (
        "first_admin_via_setup_then_revoke",
        E2e::first_admin_via_setup_then_revoke,
    ),
];

/// `cargo xtask helm e2e`.
pub fn run(root: &Path, options: &Options) -> Result<()> {
    let started = Instant::now();
    let helm = HELM.fetch(root)?;
    let k3d = K3D.fetch(root)?;
    for (tool, probe) in [
        ("docker", &["version"][..]),
        ("kubectl", &["version", "--client"][..]),
        ("curl", &["--version"][..]),
    ] {
        let found = Command::new(tool)
            .args(probe)
            .output()
            .is_ok_and(|o| o.status.success());
        ensure!(
            found,
            "`{tool}` is needed on PATH (and Docker must be running)"
        );
    }

    let image = local_image(
        root,
        options.image.as_deref(),
        "--image",
        cluster::NODE_DOCKERFILE,
        cluster::IMAGE,
    )?;
    let web_image = local_image(
        root,
        options.web_image.as_deref(),
        "--web-image",
        WEB_DOCKERFILE,
        WEB_IMAGE,
    )?;
    let image_ready = started.elapsed().as_secs();

    let previous_context = current_context();
    // A cluster left by an earlier `--keep` or an interrupted run: start clean.
    if cluster_exists(&k3d)? {
        delete_cluster(&k3d)?;
    }
    let mut teardown = Teardown {
        k3d: k3d.clone(),
        keep: options.keep,
        armed: true,
        previous_context: previous_context.clone(),
    };
    let setup = (|| -> Result<()> {
        output(
            Command::new(&k3d).args([
                "cluster",
                "create",
                CLUSTER,
                "--image",
                K3S_IMAGE,
                "--servers",
                "1",
                "--agents",
                "2",
                "--k3s-arg",
                "--disable=traefik@server:0",
                // MetalLB hands out the LoadBalancer addresses (scenario 10).
                "--k3s-arg",
                "--disable=servicelb@server:0",
                "--wait",
                "--timeout",
                "5m",
                "--kubeconfig-update-default=true",
                "--kubeconfig-switch-context=false",
            ]),
            "k3d cluster create",
        )?;
        restore_context(previous_context.as_deref())?;
        output(
            Command::new(&k3d).args([
                "image",
                "import",
                &image.reference,
                &web_image.reference,
                "--cluster",
                CLUSTER,
            ]),
            "k3d image import",
        )?;
        Ok(())
    })();
    if let Err(e) = setup {
        println!("FAIL  setup: {e:#}");
        println!("e2e   {}", teardown.run());
        return Err(e.context("e2e setup failed"));
    }
    println!(
        "setup images {} and {} ready in {image_ready} s; cluster {CLUSTER} (k3s v1.35.5-k3s1, 1 server + 2 agents, no servicelb) ready in {} s",
        image.reference,
        web_image.reference,
        started.elapsed().as_secs() - image_ready
    );

    let mut e2e = E2e::new(root, helm, image, web_image, CONTEXT.to_owned());
    let mut failed: Vec<&str> = Vec::new();
    for (n, &(name, scenario)) in SCENARIOS.iter().enumerate() {
        let n = n + 1;
        if failed.contains(&SCENARIOS[0].0) {
            println!("FAIL  {n} {name}: not run, the install failed");
            failed.push(name);
            continue;
        }
        let begun = Instant::now();
        let result = scenario(&mut e2e);
        let note = e2e
            .note
            .take()
            .map(|n| format!("; {n}"))
            .unwrap_or_default();
        match result {
            Ok(()) => println!("PASS  {n} {name} ({} s{note})", begun.elapsed().as_secs()),
            Err(e) => {
                println!("FAIL  {n} {name} ({} s): {e:#}", begun.elapsed().as_secs());
                println!("{}", indent(&e2e.diagnostics()));
                failed.push(name);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&e2e.work);
    let passed = SCENARIOS.len() - failed.len();
    let total = started.elapsed().as_secs();
    let kept = teardown.run();
    println!(
        "e2e   {passed}/{} passed in {total} s; {kept}",
        SCENARIOS.len()
    );
    if !failed.is_empty() {
        bail!(
            "{} e2e scenario(s) failed: {}",
            failed.len(),
            failed.join(", ")
        );
    }
    Ok(())
}

/// Uses the same install, scale and wipe scenarios as the full suite. The namespace must
/// not already exist. It and its remaining volumes stay available for inspection afterwards.
pub fn recovery(root: &Path, cluster: &str, image: &str) -> Result<()> {
    let helm = HELM.fetch(root)?;
    let k3d = K3D.fetch(root)?;
    let context = format!("k3d-{cluster}");
    let nodes = output(
        Command::new("kubectl").args([
            "--context",
            &context,
            "get",
            "nodes",
            "-o",
            "jsonpath={.items[*].metadata.name}",
        ]),
        "checking the k3d nodes",
    )?;
    ensure!(
        !nodes.is_empty()
            && nodes
                .split_whitespace()
                .all(|n| n.starts_with(&format!("{context}-server-"))
                    || n.starts_with(&format!("{context}-agent-"))),
        "context {context} does not name the requested k3d test cluster"
    );
    output(
        Command::new(k3d).args(["image", "import", image, "--cluster", cluster]),
        "k3d image import",
    )?;
    let mut e2e = E2e::new(
        root,
        helm,
        ImageRef::parse(image)?,
        ImageRef::parse(WEB_IMAGE)?,
        context,
    );
    for n in [1, 4, 5, 7] {
        let (name, scenario) = SCENARIOS[n - 1];
        let started = Instant::now();
        scenario(&mut e2e).with_context(|| format!("scenario {n}: {name}"))?;
        println!(
            "PASS  {n} {name} ({} s) {}",
            started.elapsed().as_secs(),
            e2e.note.take().unwrap_or_default()
        );
    }
    Ok(())
}

/// The image `reference` names (it must be local), or else `default`, built from `dockerfile`.
fn local_image(
    root: &Path,
    reference: Option<&str>,
    flag: &str,
    dockerfile: &str,
    default: &str,
) -> Result<ImageRef> {
    match reference {
        Some(reference) => {
            output(
                Command::new("docker").args(["image", "inspect", reference]),
                "docker image inspect",
            )
            .with_context(|| format!("{flag} {reference} is not a local image"))?;
            ImageRef::parse(reference)
        }
        None => {
            cluster::build_image_quietly(root, dockerfile, default)?;
            ImageRef::parse(default)
        }
    }
}

/// Deletes the cluster unless `--keep`, also when the harness panics.
struct Teardown {
    k3d: PathBuf,
    keep: bool,
    armed: bool,
    previous_context: Option<String>,
}

impl Teardown {
    /// What happened to the cluster, for the summary line.
    fn run(&mut self) -> String {
        if !self.armed {
            return String::new();
        }
        self.armed = false;
        let mut said = if self.keep {
            format!(
                "cluster {CLUSTER} kept (kubectl --context {CONTEXT} -n {NAMESPACE} …; delete it with `{} cluster delete {CLUSTER}`)",
                self.k3d.display()
            )
        } else if cluster_exists(&self.k3d).unwrap_or(true) {
            match delete_cluster(&self.k3d) {
                Ok(()) => format!("cluster {CLUSTER} deleted"),
                Err(e) => format!("deleting cluster {CLUSTER} FAILED: {e:#}"),
            }
        } else {
            format!("cluster {CLUSTER} was not created")
        };
        if current_context() != self.previous_context
            && let Err(e) = restore_context(self.previous_context.as_deref())
        {
            said.push_str(&format!("; restoring the kube context FAILED: {e:#}"));
        }
        said
    }
}

impl Drop for Teardown {
    fn drop(&mut self) {
        if self.armed {
            println!("{}", self.run());
        }
    }
}

fn cluster_exists(k3d: &Path) -> Result<bool> {
    let list = output(
        Command::new(k3d).args(["cluster", "list", "--output", "json"]),
        "k3d cluster list",
    )?;
    let clusters: Value = serde_json::from_str(&list).context("parsing k3d cluster list")?;
    Ok(clusters
        .as_array()
        .is_some_and(|a| a.iter().any(|c| c["name"] == CLUSTER)))
}

fn delete_cluster(k3d: &Path) -> Result<()> {
    output(
        Command::new(k3d).args(["cluster", "delete", CLUSTER]),
        "k3d cluster delete",
    )
    .map(|_| ())
}

/// The kubeconfig's current context, if one is set.
fn current_context() -> Option<String> {
    let out = Command::new("kubectl")
        .args(["config", "current-context"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !name.is_empty()).then_some(name)
}

/// Makes `previous` the current context again (or none, if there was none) and checks it.
fn restore_context(previous: Option<&str>) -> Result<()> {
    if current_context().as_deref() == previous {
        return Ok(());
    }
    match previous {
        Some(name) => output(
            Command::new("kubectl").args(["config", "use-context", name]),
            "kubectl config use-context",
        )?,
        None => output(
            Command::new("kubectl").args(["config", "unset", "current-context"]),
            "kubectl config unset current-context",
        )?,
    };
    let now = current_context();
    ensure!(
        now.as_deref() == previous,
        "the kube context is {now:?}, expected {previous:?}"
    );
    Ok(())
}

/// A container image reference, split the way the chart's `image.*` values want it.
#[derive(Debug, PartialEq, Eq)]
struct ImageRef {
    reference: String,
    repository: String,
    tag: Option<String>,
    digest: Option<String>,
}

impl ImageRef {
    fn parse(reference: &str) -> Result<ImageRef> {
        let (name, digest) = match reference.split_once('@') {
            Some((name, digest)) => (name, Some(digest.to_string())),
            None => (reference, None),
        };
        // A ':' after the last '/' starts the tag; one before it is a registry port.
        let slash = name.rfind('/').map_or(0, |i| i + 1);
        let (repository, tag) = match name[slash..].rfind(':') {
            Some(i) => (&name[..slash + i], Some(name[slash + i + 1..].to_string())),
            None => (name, None),
        };
        ensure!(
            !repository.is_empty() && tag.as_deref() != Some("") && digest.as_deref() != Some(""),
            "{reference:?} is not an image reference"
        );
        let tag = if tag.is_none() && digest.is_none() {
            Some("latest".to_string())
        } else {
            tag
        };
        Ok(ImageRef {
            reference: reference.to_string(),
            repository: repository.to_string(),
            tag,
            digest,
        })
    }

    /// `--set` values that make the chart run exactly this image, for the image values at
    /// `prefix` (`image`, `web.image`).
    fn helm_sets(&self, prefix: &str) -> Vec<String> {
        let mut sets = vec![format!("{prefix}.repository={}", self.repository)];
        if let Some(tag) = &self.tag {
            sets.push(format!("{prefix}.tag={tag}"));
        }
        if let Some(digest) = &self.digest {
            sets.push(format!("{prefix}.digest={digest}"));
        }
        sets
    }
}

struct E2e {
    context: String,
    root: PathBuf,
    helm: PathBuf,
    image: ImageRef,
    web_image: ImageRef,
    /// Holds the generated bundle and tokens only until they are Secrets.
    work: PathBuf,
    /// The test client's bearer: a scoped cluster token during the no-bootstrap scenario.
    api_token: Option<String>,
    /// The mesh id in the generated authority bundle.
    cluster_id: Option<String>,
    /// `--set`/`--set-string` arguments the scenarios have added, in order; every upgrade
    /// carries all of them.
    sets: Vec<(&'static str, String)>,
    replicas: usize,
    /// A detail a scenario adds to its PASS line (how long membership took).
    note: Option<String>,
}

/// The main release's pod of this ordinal.
fn pod_name(ordinal: usize) -> String {
    MAIN.pod(ordinal)
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

impl E2e {
    fn new(
        root: &Path,
        helm: PathBuf,
        image: ImageRef,
        web_image: ImageRef,
        context: String,
    ) -> Self {
        Self {
            context,
            root: root.to_path_buf(),
            helm,
            image,
            web_image,
            work: root.join("target/helm").join(format!("e2e-{}", unix_ms())),
            api_token: None,
            cluster_id: None,
            sets: Vec::new(),
            replicas: 3,
            note: None,
        }
    }

    // ---- scenarios -------------------------------------------------------------------------

    /// A restricted namespace, Secrets from a freshly generated bundle and tokens, one
    /// `helm install --wait`, and every member Ready.
    fn install_with_no_manual_steps(&mut self) -> Result<()> {
        output(
            self.kubectl().args(["create", "namespace", NAMESPACE]),
            "kubectl create namespace",
        )?;
        output(
            self.kubectl().args([
                "label",
                "namespace",
                NAMESPACE,
                "pod-security.kubernetes.io/enforce=restricted",
                "pod-security.kubernetes.io/enforce-version=latest",
            ]),
            "kubectl label namespace",
        )?;
        self.create_secrets()?;
        self.helm_deploy("install", Some("10m"))?;
        self.ensure_all_ready()
    }

    /// A monitor created through `<f>-0` is listed through `<f>-2` within 30 s.
    fn replicates_across_pods(&mut self) -> Result<()> {
        self.replicates(&pod_name(0), &pod_name(2))
    }

    /// `<f>-1` deleted and recreated keeps its Service address and node id, and neither renews
    /// its certificate nor sees its advertised endpoints change.
    fn pod_restart_keeps_its_address(&mut self) -> Result<()> {
        let pod = pod_name(1);
        let address = self.service_cluster_ip(&pod)?;
        let node = self.local_node_id(&pod)?;
        let uid = self.pod_uid(&pod)?;
        output(
            self.kubectl_unbounded()
                .args(["delete", "pod", &pod, "--wait=true", "--timeout=180s"]),
            "kubectl delete pod",
        )?;
        self.wait_replaced_and_ready(&pod, &uid)?;
        let address_after = self.service_cluster_ip(&pod)?;
        ensure!(
            address_after == address,
            "the Service address of {pod} changed from {address} to {address_after}"
        );
        let node_after = self.local_node_id(&pod)?;
        ensure!(
            node_after == node,
            "{pod}'s node id changed from {node} to {node_after}"
        );
        let log = self.logs(&pod)?;
        for unwanted in ["Restart(Credentials)", "advertised endpoints changed"] {
            ensure!(
                !log.contains(unwanted),
                "{pod}'s log contains {unwanted:?}:\n{}",
                matching_lines(&log, unwanted)
            );
        }
        Ok(())
    }

    /// `mesh.replicas=4`: `<f>-3` auto-joins and `<f>-0` sees four live members.
    fn scale_up_auto_joins(&mut self) -> Result<()> {
        self.replicas = 4;
        self.sets.push(("--set", "mesh.replicas=4".into()));
        self.helm_deploy("upgrade", Some("15m"))?;
        self.ensure_all_ready()?;
        self.wait_all_alive(&pod_name(0), Duration::from_secs(90))
    }

    /// `<f>-0` deleted together with its volume joins the same mesh under a new node id, holds
    /// the authority again, and does not found a mesh.
    fn wiping_pod0_rejoins_the_same_mesh(&mut self) -> Result<()> {
        let pod = pod_name(0);
        let mesh = self.cluster_id.clone().context("no cluster id recorded")?;
        let before = cluster_id_in(&self.logs(&pod)?);
        ensure!(
            before.as_deref() == Some(mesh.as_str()),
            "{pod}'s log names mesh {before:?} before the wipe, the bundle {mesh}"
        );
        let node = self.local_node_id(&pod)?;
        let uid = self.pod_uid(&pod)?;
        let claim = format!("data-{pod}");
        let claim_uid = self.object_uid("pvc", &claim)?;
        let peers = self.healthy_peers_except(&pod)?;
        let wiped = Instant::now();
        output(
            self.kubectl()
                .args(["delete", "pvc", &claim, "--wait=false"]),
            "kubectl delete pvc",
        )?;
        output(
            self.kubectl_unbounded()
                .args(["delete", "pod", &pod, "--wait=true", "--timeout=180s"]),
            "kubectl delete pod",
        )?;
        self.wait_replaced_and_ready(&pod, &uid)?;
        let ready_after = wiped.elapsed().as_secs();
        let claim_after = self.object_uid("pvc", &claim)?;
        ensure!(
            claim_after != claim_uid,
            "{claim} is still the old volume claim"
        );
        let log = self.logs(&pod)?;
        ensure!(
            !log.contains("initialized mesh"),
            "{pod} founded a mesh after the wipe:\n{}",
            matching_lines(&log, "initialized mesh")
        );
        let after = cluster_id_in(&log);
        ensure!(
            log.contains(WARMUP_COMPLETE) && !log.contains(WARMUP_TIMED_OUT),
            "{pod} became Ready without verified replication"
        );
        ensure!(
            after.as_deref() == Some(mesh.as_str()),
            "{pod}'s log names mesh {after:?} after the wipe, expected {mesh}"
        );
        let view = self.mesh_view(&pod)?;
        let node_after = view["local_node_id"].as_str().unwrap_or_default();
        ensure!(
            !node_after.is_empty() && node_after != node,
            "{pod}'s node id is {node_after:?}, expected a new one (was {node})"
        );
        ensure!(
            view["membership"]["authority"] == true,
            "{pod}'s mesh view does not show authority: true (membership: {})",
            view["membership"]
        );
        // Rejoining means gossip membership, not only the same cluster id: the new member sees
        // every other member alive. A peer is alive only after this node observed one of its
        // heartbeats change, so a one-off copy of the data cannot pass, and an island of the new
        // member and its sponsor cannot either (it would miss the other two).
        let expected: BTreeSet<String> = (0..self.replicas).map(pod_name).collect();
        let api = self.api(&pod)?;
        wait_until(
            &format!(
                "{pod} seeing every other member alive within {} s of the wipe",
                REJOIN_AFTER_WIPE.as_secs()
            ),
            REJOIN_AFTER_WIPE.saturating_sub(wiped.elapsed()),
            POLL,
            || {
                let (status, view) = api.call("GET", "/api/v1/mesh", None)?;
                ensure!(status == 200, "GET /api/v1/mesh answered {status}: {view}");
                let alive = alive_members(&view, &pod);
                let names: BTreeSet<String> = alive.iter().cloned().collect();
                Ok((alive.len() == expected.len() && names == expected).then_some(()))
            },
        )
        .with_context(|| {
            let view = api.call("GET", "/api/v1/mesh", None).map(|v| v.1);
            format!("last mesh view: {}", peers_summary(view.as_ref().ok()))
        })?;
        self.replicates(&pod, &pod_name(1))?;
        self.replicates(&pod_name(2), &pod)?;
        ensure!(
            self.healthy_peers_except(&pod)? == peers,
            "a healthy peer restarted during the wipe"
        );
        self.note = Some(format!(
            "{pod} Ready {ready_after} s and seeing every member alive {} s after the wipe",
            wiped.elapsed().as_secs()
        ));
        Ok(())
    }

    /// A changed pod annotation rolls the members, and at no sample (every 2 s) are two of
    /// them unready at once.
    fn upgrade_rolls_one_at_a_time(&mut self) -> Result<()> {
        let before: Vec<String> = (0..self.replicas)
            .map(|i| self.pod_uid(&pod_name(i)))
            .collect::<Result<_>>()?;
        self.sets.push((
            "--set-string",
            format!("mesh.podAnnotations.e2e-rollout={}", unix_ms()),
        ));
        self.helm_deploy("upgrade", None)?;
        let deadline = Instant::now() + Duration::from_secs(1200);
        loop {
            let pods = self.pods()?;
            let unready: Vec<String> = (0..self.replicas)
                .map(pod_name)
                .filter(|name| {
                    !pods
                        .iter()
                        .any(|p| p["metadata"]["name"] == name.as_str() && is_ready(p))
                })
                .collect();
            ensure!(
                unready.len() < 2,
                "{} members unready at once: {}",
                unready.len(),
                unready.join(", ")
            );
            if self.rollout_complete()? {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "the rollout did not complete within 20 minutes"
            );
            std::thread::sleep(POLL);
        }
        for (i, uid) in before.iter().enumerate() {
            ensure!(
                self.pod_uid(&pod_name(i))? != *uid,
                "{} was not replaced by the rollout",
                pod_name(i)
            );
        }
        self.ensure_all_ready()
    }

    /// Without a configured bootstrap token, a member wiped with its volume still auto-joins.
    /// An independent, scoped credential lets the test client verify bidirectional replication.
    fn works_without_the_bootstrap_token(&mut self) -> Result<()> {
        self.sets
            .push(("--set", "mesh.bootstrapToken.existingSecret=".into()));
        self.helm_deploy("upgrade", Some("15m"))?;
        let peer = pod_name(1);
        let token = output(
            self.kubectl().args([
                "exec",
                &peer,
                "--",
                "meshuptime",
                "tokens",
                "create",
                "--name",
                "volume-recovery-check",
                "--scope",
                "mesh:read",
                "--scope",
                "monitors:write",
                "--expires-in-days",
                "1",
                "--config",
                &format!("/etc/meshuptime/{peer}.toml"),
            ]),
            "issuing the scoped recovery test credential",
        )?;
        ensure!(
            token.starts_with("muc_"),
            "the CLI did not issue a cluster credential"
        );
        self.api_token = Some(token);
        let config = output(
            self.kubectl().args([
                "get",
                "configmap",
                &format!("{RELEASE}-config"),
                "--output",
                "json",
            ]),
            "kubectl get configmap",
        )?;
        ensure!(
            !config.contains("bootstrap_token_file"),
            "the rendered configs still name a bootstrap token file"
        );
        let mesh = self.cluster_id.clone().context("no cluster id recorded")?;
        let pod = pod_name(3);
        let old_member = self.local_node_id(&pod)?;
        let peers = self.healthy_peers_except(&pod)?;
        let uid = self.pod_uid(&pod)?;
        let claim = format!("data-{pod}");
        let claim_uid = self.object_uid("pvc", &claim)?;
        let wiped = Instant::now();
        output(
            self.kubectl()
                .args(["delete", "pvc", &claim, "--wait=false"]),
            "kubectl delete pvc",
        )?;
        output(
            self.kubectl_unbounded()
                .args(["delete", "pod", &pod, "--wait=true", "--timeout=180s"]),
            "kubectl delete pod",
        )?;
        self.wait_replaced_and_ready(&pod, &uid)?;
        let ready_after = wiped.elapsed().as_secs();
        let log = self.logs(&pod)?;
        ensure!(
            !log.contains("initialized mesh"),
            "{pod} founded a mesh:\n{}",
            matching_lines(&log, "initialized mesh")
        );
        ensure!(
            log.contains(&format!("joined mesh {mesh}")),
            "{pod}'s log has no \"joined mesh {mesh}\""
        );
        ensure!(
            log.contains(WARMUP_COMPLETE) && !log.contains(WARMUP_TIMED_OUT),
            "{pod} became Ready without verified replication"
        );
        ensure!(
            self.object_uid("pvc", &claim)? != claim_uid,
            "{claim} did not change"
        );
        ensure!(
            self.local_node_id(&pod)? != old_member,
            "{pod} reused its lost identity"
        );
        self.replicates(&pod, &peer)?;
        self.replicates(&pod_name(2), &pod)?;
        ensure!(
            self.healthy_peers_except(&pod)? == peers,
            "a healthy peer restarted during the wipe"
        );
        self.note = Some(format!(
            "{pod} Ready {ready_after} s after the wipe with verified replication"
        ));
        self.ensure_all_ready()
    }

    /// `kubectl scale` past the chart: `<f>-4` has no config, never becomes Ready, and says so.
    /// The way back is the guide's: `helm upgrade --force-conflicts`. Helm 4 applies server-side,
    /// and `kubectl scale` left kubectl owning `.spec.replicas` (the scale subresource), so the
    /// next upgrade that changes `mesh.replicas` would otherwise fail on that conflict (scenario
    /// 13 changes it). Forcing changes the value back and takes the field from kubectl.
    fn scaling_outside_the_chart_fails_loudly(&mut self) -> Result<()> {
        let pod = pod_name(self.replicas);
        let missing = format!("/etc/meshuptime/{pod}.toml");
        output(
            self.kubectl().args([
                "scale",
                "statefulset",
                RELEASE,
                &format!("--replicas={}", self.replicas + 1),
            ]),
            "kubectl scale",
        )?;
        let observed = (|| {
            let deadline = Instant::now() + Duration::from_secs(300);
            loop {
                if let Some(p) = self.pod(&pod)? {
                    ensure!(!is_ready(&p), "{pod} became Ready");
                    let restarts = p["status"]["containerStatuses"][0]["restartCount"]
                        .as_u64()
                        .unwrap_or(0);
                    // Seen failing twice, naming the file it is missing.
                    if restarts >= 1 && self.logs(&pod).is_ok_and(|log| log.contains(&missing)) {
                        return Ok(());
                    }
                }
                ensure!(
                    Instant::now() < deadline,
                    "{pod} did not fail twice naming {missing} within 5 minutes; log:\n{}",
                    self.logs(&pod).unwrap_or_default()
                );
                std::thread::sleep(POLL);
            }
        })();
        self.helm_release_with(
            "upgrade",
            &MAIN,
            &self.sets,
            &["--force-conflicts"],
            Some("15m"),
        )?;
        observed?;
        wait_until(
            &format!("{pod} gone after scaling back"),
            Duration::from_secs(180),
            POLL,
            || Ok(self.pod(&pod)?.is_none().then_some(())),
        )?;
        let statefulset = output(
            self.kubectl().args([
                "get",
                "statefulset",
                RELEASE,
                "--show-managed-fields",
                "--output",
                "json",
            ]),
            "kubectl get statefulset",
        )?;
        let statefulset: Value =
            serde_json::from_str(&statefulset).context("parsing the StatefulSet")?;
        let owners: Vec<String> = statefulset["metadata"]["managedFields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["fieldsV1"]["f:spec"].get("f:replicas").is_some())
            .map(|m| format!("{} {}", m["manager"], m["subresource"]))
            .collect();
        ensure!(
            owners.iter().all(|o| o.starts_with("\"helm\"")),
            "after the forced upgrade .spec.replicas is still owned by {owners:?}"
        );
        self.ensure_all_ready()
    }

    /// Enabling the chart's NetworkPolicy (the Kubernetes flavor, egress limited to the mesh and
    /// DNS) on the running mesh rolls every member, and the fresh members still get Ready, see
    /// each other alive through gossip, and replicate through the API. k3s enforces
    /// NetworkPolicy (kube-router), so a policy that blocks gossip, peers, enrollment, DNS or the
    /// kubelet's probes fails here. The same upgrade puts the bootstrap token back (scenario 7
    /// took it away) so the API checks can run.
    fn networkpolicy_keeps_the_mesh_working(&mut self) -> Result<()> {
        let token = output(
            self.kubectl().args([
                "get",
                "secret",
                BOOTSTRAP_SECRET,
                "--output",
                "go-template={{ index .data \"token\" | base64decode }}",
            ]),
            "kubectl get secret (bootstrap token)",
        )?;
        ensure!(!token.is_empty(), "the bootstrap token Secret is empty");
        self.sets.push((
            "--set",
            format!("mesh.bootstrapToken.existingSecret={BOOTSTRAP_SECRET}"),
        ));
        for set in [
            "networkPolicy.enabled=true",
            "networkPolicy.flavor=kubernetes",
            "networkPolicy.egress.allowAll=false",
            "networkPolicy.ingressFrom.podSelector.matchLabels.mu-probe=network",
        ] {
            self.sets.push(("--set", set.into()));
        }
        let before: Vec<String> = (0..self.replicas)
            .map(|i| self.pod_uid(&pod_name(i)))
            .collect::<Result<_>>()?;
        self.helm_deploy("upgrade", Some("20m"))?;
        self.api_token = Some(token);
        let policy = output(
            self.kubectl().args([
                "get",
                "networkpolicy",
                RELEASE,
                "--output",
                "jsonpath={.spec.policyTypes}",
            ]),
            "kubectl get networkpolicy",
        )?;
        ensure!(
            policy.contains("Ingress") && policy.contains("Egress"),
            "the NetworkPolicy {RELEASE} does not restrict both directions: {policy}"
        );
        let deadline = Instant::now() + Duration::from_secs(1200);
        while !self.rollout_complete()? {
            ensure!(
                Instant::now() < deadline,
                "the rollout did not complete within 20 minutes"
            );
            std::thread::sleep(POLL);
        }
        for (i, uid) in before.iter().enumerate() {
            ensure!(
                self.pod_uid(&pod_name(i))? != *uid,
                "{} was not restarted under the policy",
                pod_name(i)
            );
        }
        self.ensure_all_ready()?;
        let last = pod_name(self.replicas - 1);
        // Use the pod IP, not a Service that omits the protected ports. The
        // same probe must reach the API; a broken image, nc or route cannot
        // make the two negative checks pass. No credentials go to the probe.
        let ip = self
            .pod(&pod_name(0))?
            .and_then(|p| p["status"]["podIP"].as_str().map(String::from))
            .context("member has no pod IP")?;
        let probe = "mu-network-probe";
        output(
            self.kubectl().args([
                "run",
                probe,
                "--restart=Never",
                "--image-pull-policy=Never",
                "--labels=mu-probe=network",
                "--image",
                &self.web_image.reference,
                "--command",
                "--",
                "sh",
                "-ec",
                r#"nc -z -w 3 "$1" 8080
               for port in 8788 9464; do
                 if nc -z -w 3 "$1" "$port"; then echo "unexpected connection: $port"; exit 1; fi
               done"#,
                "probe",
                &ip,
            ]),
            "starting network-policy probe",
        )?;
        output(
            self.kubectl().args([
                "wait",
                "--for=jsonpath={.status.phase}=Succeeded",
                "--timeout=90s",
                "pod/mu-network-probe",
            ]),
            "network-policy probe: API allowed, storage and metrics denied",
        )?;
        self.wait_all_alive(&pod_name(0), Duration::from_secs(120))?;
        self.wait_all_alive(&last, Duration::from_secs(120))?;
        self.replicates(&pod_name(0), &last)
    }

    /// The release `lb` in `mu-lb`, a mesh of its own (a new authority bundle) with a
    /// LoadBalancer per member. MetalLB gives each member's Service the address the chart asks
    /// for, from a pool carved out of the k3d network; every member advertises its address, the
    /// joiners are admitted through the others' addresses, and the members see each other alive
    /// and replicate. Every Service admits only the source ranges (required in this mode): the
    /// k3d network, where another cluster's members would come from, and this cluster's pod
    /// ranges, because the members reach their own and each other's addresses from their pods
    /// (kube-proxy applies the ranges to that traffic too).
    fn loadbalancer_mode_forms_a_mesh(&mut self) -> Result<()> {
        let (ips, network) = self.install_metallb(LB_REPLICAS)?;
        let mut sources = vec![network];
        sources.extend(self.pod_cidrs()?);
        self.create_namespace(LB.namespace)?;
        let (bundle, mesh) = self.authority_bundle()?;
        self.create_secret(LB.namespace, AUTHORITY_SECRET, &[("bundle.json", &bundle)])?;
        drop(bundle);
        self.create_secret(
            LB.namespace,
            JOIN_SECRET,
            &[("token", &cluster::random_hex(32)?)],
        )?;
        self.copy_secret(BOOTSTRAP_SECRET, NAMESPACE, LB.namespace)?;
        let sets = [
            ("--set", format!("mesh.replicas={LB_REPLICAS}")),
            ("--set", "mesh.exposure.mode=loadBalancer".to_string()),
            (
                "--set",
                format!("mesh.exposure.loadBalancer.ips={{{}}}", ips.join(",")),
            ),
            (
                "--set",
                format!(
                    "mesh.exposure.loadBalancer.sourceRanges={{{}}}",
                    sources.join(",")
                ),
            ),
            (
                "--set-string",
                format!(
                    "mesh.exposure.loadBalancer.annotations.metallb\\.io/address-pool={METALLB_POOL}"
                ),
            ),
        ];
        self.helm_release("install", &LB, &sets, Some("10m"))?;
        self.ensure_ready(&LB, LB_REPLICAS)?;

        for (i, ip) in ips.iter().enumerate() {
            let name = LB.pod(i);
            let service = wait_until(
                &format!("Service {name} given {ip}"),
                Duration::from_secs(60),
                POLL,
                || {
                    let service = output(
                        self.kubectl_in(LB.namespace)
                            .args(["get", "service", &name, "--output", "json"]),
                        "kubectl get service",
                    )?;
                    let service: Value =
                        serde_json::from_str(&service).context("parsing a Service")?;
                    let given = &service["status"]["loadBalancer"]["ingress"];
                    if given[0]["ip"] == ip.as_str() {
                        return Ok(Some(service));
                    }
                    bail!("its load balancer status is {given}")
                },
            )?;
            ensure!(
                service["spec"]["type"] == "LoadBalancer"
                    && service["spec"]["externalTrafficPolicy"] == "Local",
                "Service {name} is type {} with externalTrafficPolicy {}",
                service["spec"]["type"],
                service["spec"]["externalTrafficPolicy"]
            );
            ensure!(
                service["spec"]["loadBalancerSourceRanges"] == json!(sources),
                "Service {name} admits {}, not the source ranges {sources:?}",
                service["spec"]["loadBalancerSourceRanges"]
            );
        }
        // Ordinal 0 founded the mesh; every other member was admitted through another member's
        // load-balanced address (TLS verified that address against the member's certificate).
        let founder = self.logs_in(LB.namespace, &LB.pod(0))?;
        ensure!(
            founder.contains(&format!("initialized mesh {mesh}")),
            "{} did not found mesh {mesh}:\n{}",
            LB.pod(0),
            matching_lines(&founder, "mesh ")
        );
        for (i, own) in ips.iter().enumerate().skip(1) {
            let pod = LB.pod(i);
            let log = self.logs_in(LB.namespace, &pod)?;
            ensure!(
                log.contains(&format!("joined mesh {mesh}")),
                "{pod}'s log has no \"joined mesh {mesh}\""
            );
            let via = joined_via(&log).with_context(|| format!("{pod}'s log names no sponsor"))?;
            ensure!(
                ips.iter()
                    .any(|ip| ip != own && via == format!("{ip}:8791")),
                "{pod} joined via {via}, not another member's load-balanced address"
            );
        }
        let last = LB.pod(LB_REPLICAS - 1);
        self.wait_alive(
            LB.namespace,
            &LB.pod(0),
            &LB.pods(LB_REPLICAS),
            Duration::from_secs(120),
        )?;
        self.replicates_across((LB.namespace, &LB.pod(0)), (LB.namespace, &last))?;
        self.note = Some(format!(
            "addresses {}, sources {}",
            ips.join(", "),
            sources.join(", ")
        ));
        Ok(())
    }

    /// The release `join` in `mu-join` joins the main release's mesh. A package minted on the
    /// main release (`POST /api/v1/mesh/enrollments`) admits its ordinal 0; its ordinal 1
    /// auto-joins through ordinal 0, presenting a join token of its own (sponsors are in-release
    /// only, so the two releases' tokens need not match). Both releases run in clusterIP mode,
    /// in one cluster: the main release's network policy (scenario 9) opens the mesh ports to the
    /// cluster's pod ranges (spanningCIDRs), as a mesh that spans clusters would. Then each
    /// release's view lists the other's members alive, and a monitor created through the new
    /// release is listed through the main one.
    fn a_second_release_joins_an_existing_mesh(&mut self) -> Result<()> {
        let mesh = self.cluster_id.clone().context("no cluster id recorded")?;
        let ranges = self.pod_cidrs()?;
        self.sets.push((
            "--set",
            format!("networkPolicy.spanningCIDRs={{{}}}", ranges.join(",")),
        ));
        self.helm_deploy("upgrade", Some("10m"))?;
        self.ensure_all_ready()?;

        let joiner = JOIN.pod(0);
        let package = {
            let api = self.api(&pod_name(0))?;
            let (status, body) = api.call(
                "POST",
                "/api/v1/mesh/enrollments",
                Some(&json!({"name": joiner, "ttl_minutes": 60})),
            )?;
            ensure!(
                status == 201,
                "minting a package for {joiner} answered {status}: {body}"
            );
            body["package"]
                .as_str()
                .context("the enrollment answer has no package")?
                .to_string()
        };
        self.create_namespace(JOIN.namespace)?;
        self.create_secret(
            JOIN.namespace,
            JOIN_PACKAGE_SECRET,
            &[("package", &package)],
        )?;
        drop(package);
        // The same mesh: the same authority bundle. Its own join token.
        self.copy_secret(AUTHORITY_SECRET, NAMESPACE, JOIN.namespace)?;
        self.create_secret(
            JOIN.namespace,
            JOIN_SECRET,
            &[("token", &cluster::random_hex(32)?)],
        )?;
        self.copy_secret(BOOTSTRAP_SECRET, NAMESPACE, JOIN.namespace)?;
        let sets = [
            ("--set", format!("mesh.replicas={JOIN_REPLICAS}")),
            ("--set", "mesh.bootstrap.mode=join".to_string()),
            (
                "--set",
                format!("mesh.bootstrap.joinPackage.existingSecret={JOIN_PACKAGE_SECRET}"),
            ),
        ];
        self.helm_release("install", &JOIN, &sets, Some("10m"))?;
        self.ensure_ready(&JOIN, JOIN_REPLICAS)?;

        // Ordinal 0 joined with the package; the others through this release's own members.
        let package_file = "/run/secrets/meshuptime/package/package";
        let sponsor = format!("{joiner}.{}.svc.cluster.local:8791", JOIN.namespace);
        for i in 0..JOIN_REPLICAS {
            let pod = JOIN.pod(i);
            let log = self.logs_in(JOIN.namespace, &pod)?;
            ensure!(
                !log.contains("initialized mesh"),
                "{pod} founded a mesh:\n{}",
                matching_lines(&log, "initialized mesh")
            );
            ensure!(
                log.contains(&format!("joined mesh {mesh}")),
                "{pod}'s log has no \"joined mesh {mesh}\""
            );
            let via = joined_via(&log).with_context(|| format!("{pod}'s log names no sponsor"))?;
            let expected = if i == 0 {
                package_file
            } else {
                sponsor.as_str()
            };
            ensure!(
                via == expected,
                "{pod} joined via {via}, expected {expected}"
            );
        }

        let mut everyone = MAIN.pods(self.replicas);
        everyone.extend(JOIN.pods(JOIN_REPLICAS));
        let last = JOIN.pod(JOIN_REPLICAS - 1);
        self.wait_alive(NAMESPACE, &pod_name(0), &everyone, Duration::from_secs(180))?;
        self.wait_alive(JOIN.namespace, &last, &everyone, Duration::from_secs(120))?;
        self.replicates_across((JOIN.namespace, &last), (NAMESPACE, &pod_name(0)))
    }

    /// The admin console, switched on for the main release: two Caddy replicas behind `<f>-web`
    /// that proxy the API to the ready members (the records of `<f>-api-headless`), with their
    /// own network policy beside the members' (on since scenario 9). Switching it on rolls no
    /// member. Through a port-forward to `<f>-web`, `GET /` is the console's HTML and an API
    /// answer sets the `mu_lb` cookie; ten calls carrying it are all answered by one member, and
    /// none is given a new cookie. So are calls through each replica on its own, since they share
    /// the cookie's key. `GET /api/v1/system` names the member that answers (`node_name`,
    /// `node_id`); the health answer names none. Ten calls without the cookie reach more than one
    /// member, so the stickiness is the cookie's doing. From inside a console pod the members'
    /// API is reachable and their peer and enrollment ports are not; scenario 11's policy lets
    /// every pod range reach those, so only the console's own egress policy stands in the way.
    fn web_console_is_sticky(&mut self) -> Result<()> {
        let token = self
            .api_token
            .clone()
            .context("no bootstrap token: the API is not reachable in this scenario")?;
        self.create_secret(
            NAMESPACE,
            WEB_COOKIE_SECRET,
            &[(WEB_COOKIE_KEY, &cluster::random_hex(32)?)],
        )?;
        let before: Vec<String> = (0..self.replicas)
            .map(|i| self.pod_uid(&pod_name(i)))
            .collect::<Result<_>>()?;
        self.sets.push(("--set", "web.enabled=true".into()));
        self.helm_deploy("upgrade", Some("5m"))?;
        let consoles = self.ensure_web_ready()?;
        for (i, uid) in before.iter().enumerate() {
            ensure!(
                self.pod_uid(&pod_name(i))? == *uid,
                "{} was replaced: switching the console on rolled the members",
                pod_name(i)
            );
        }
        let auth = bearer(&token);

        let web = PortForward::open(&self.context, NAMESPACE, &format!("service/{RELEASE}-web"))?;
        let page = request(web.port, "GET", "/", &[], None)?;
        ensure!(
            page.status == 200
                && page
                    .header("content-type")
                    .is_some_and(|t| t.starts_with("text/html"))
                && page.body.to_ascii_lowercase().contains("<!doctype html"),
            "GET / answered {} ({:?}), not the console's HTML",
            page.status,
            page.header("content-type")
        );
        let health = request(
            web.port,
            "GET",
            "/api/v1/system/health",
            std::slice::from_ref(&auth),
            None,
        )?;
        ensure!(
            health.status == 200,
            "GET /api/v1/system/health answered {}: {}",
            health.status,
            health.body
        );
        let cookie = health.cookie(LB_COOKIE).with_context(|| {
            let names: Vec<&str> = health.headers.iter().map(|(n, _)| n.as_str()).collect();
            format!("GET /api/v1/system/health set no {LB_COOKIE} cookie (headers: {names:?})")
        })?;
        let sticky = [auth.clone(), format!("Cookie: {LB_COOKIE}={cookie}")];
        let pinned = stuck_to(web.port, &sticky, 10)?;
        ensure!(
            MAIN.pods(self.replicas).contains(&pinned.name),
            "the cookie's member {pinned} is not one of the main release's"
        );
        for console in &consoles {
            let forward = PortForward::open(&self.context, NAMESPACE, &format!("pod/{console}"))?;
            let here = stuck_to(forward.port, &sticky, 3)
                .with_context(|| format!("through {console} alone"))?;
            ensure!(
                here == pinned,
                "{console} sent the cookie's client to {here}, not to {pinned}"
            );
        }
        // The negative control: without the cookie a member is drawn at random each time, so ten
        // calls landing on one of four members would happen about once in 260,000 runs.
        let mut reached = BTreeSet::new();
        for _ in 0..10 {
            reached.insert(served_by(web.port, std::slice::from_ref(&auth))?.0.name);
        }
        ensure!(
            reached.len() > 1,
            "ten calls without the cookie all reached {reached:?}: one member answering every call that carries it proves nothing"
        );
        drop(web);

        let console = &consoles[0];
        let member = format!("{}.{NAMESPACE}.svc.cluster.local", pod_name(0));
        ensure!(
            self.console_reaches(console, &member, 8080)?,
            "{console} cannot reach the members' API at {member}:8080"
        );
        for port in [8790, 8791] {
            ensure!(
                !self.console_reaches(console, &member, port)?,
                "{console} reaches {member}:{port}, a mesh port"
            );
        }
        self.note = Some(format!(
            "{} answered all 10 calls carrying the cookie, and 3 through each replica; without it {} of {} members answered",
            pinned.name,
            reached.len(),
            self.replicas
        ));
        Ok(())
    }

    /// `mesh.replicas=3`, then `4` again. The chart keeps `<f>-3`'s own Service while the member
    /// is scaled away (`helm.sh/resource-policy: keep`, like its volume), and Helm adopts it again
    /// on the way back: the same Service object at the same ClusterIP. So the returning member has
    /// its node id, address and certificate: its log shows no changed endpoints and no credential
    /// restart, and the mesh (with the `join` release's members) sees it alive again.
    fn scaling_down_and_up_keeps_the_address(&mut self) -> Result<()> {
        ensure!(
            self.replicas == 4,
            "expected four members, found {}",
            self.replicas
        );
        let pod = pod_name(3);
        let claim = format!("data-{pod}");
        let address = self.service_cluster_ip(&pod)?;
        let service = self.object_uid("service", &pod)?;
        let volume = self.object_uid("pvc", &claim)?;
        let node = self.local_node_id(&pod)?;

        self.replicas = 3;
        self.sets.push(("--set", "mesh.replicas=3".into()));
        self.helm_deploy("upgrade", Some("15m"))?;
        wait_until(
            &format!("{pod} gone after scaling down"),
            Duration::from_secs(180),
            POLL,
            || Ok(self.pod(&pod)?.is_none().then_some(())),
        )?;
        self.ensure_all_ready()?;
        let manifest = output(
            helm_cluster_command(&self.helm, &self.root).args([
                "get",
                "manifest",
                RELEASE,
                "--kube-context",
                &self.context,
                "--namespace",
                NAMESPACE,
            ]),
            "helm get manifest",
        )?;
        ensure!(
            !manifest.contains(&format!("name: {pod}\n")),
            "the release still lists {pod}'s Service after scaling down"
        );
        ensure!(
            self.object_uid("service", &pod)? == service
                && self.service_cluster_ip(&pod)? == address,
            "{pod}'s Service was not kept as it was while the member was scaled away"
        );

        self.replicas = 4;
        self.sets.push(("--set", "mesh.replicas=4".into()));
        self.helm_deploy("upgrade", Some("15m"))?;
        self.ensure_all_ready()?;
        ensure!(
            self.object_uid("service", &pod)? == service,
            "{pod}'s Service was replaced, not adopted again"
        );
        let address_after = self.service_cluster_ip(&pod)?;
        ensure!(
            address_after == address,
            "{pod}'s Service address changed from {address} to {address_after}"
        );
        let owner = output(
            self.kubectl().args([
                "get",
                "service",
                &pod,
                "--output",
                "go-template={{ index .metadata.annotations \"meta.helm.sh/release-name\" }}",
            ]),
            "kubectl get service (owner)",
        )?;
        ensure!(
            owner == RELEASE,
            "{pod}'s Service belongs to release {owner:?}, not {RELEASE}"
        );
        ensure!(
            self.object_uid("pvc", &claim)? == volume,
            "{claim} is not the volume {pod} had"
        );
        let node_after = self.local_node_id(&pod)?;
        ensure!(
            node_after == node,
            "{pod}'s node id changed from {node} to {node_after}"
        );
        let log = self.logs(&pod)?;
        ensure!(
            log.contains("already a member"),
            "{pod}'s log does not say it is already a member"
        );
        for unwanted in ["Restart(Credentials)", "advertised endpoints changed"] {
            ensure!(
                !log.contains(unwanted),
                "{pod}'s log contains {unwanted:?}:\n{}",
                matching_lines(&log, unwanted)
            );
        }
        // The `join` release (scenario 11) is part of this mesh.
        let mut everyone = MAIN.pods(self.replicas);
        everyone.extend(JOIN.pods(JOIN_REPLICAS));
        self.wait_alive(NAMESPACE, &pod, &everyone, Duration::from_secs(180))?;
        self.wait_alive(NAMESPACE, &pod_name(0), &everyone, Duration::from_secs(120))?;
        self.note = Some(format!("{pod} back at {address} as node {node}"));
        Ok(())
    }

    /// The first administrator through first-run setup with no CLI, then the bootstrap token
    /// revoked through the API. The harness's token is the main release's Secret, mounted on
    /// every member of the mesh (the `join` release's too; the `lb` release is a mesh of its
    /// own and keeps its copy).
    ///
    /// - Every member authenticates the token as the same `bootstrap` credential.
    /// - Through `<f>-0`: `POST /api/v1/setup` creates the administrator and answers their
    ///   enrollment link (`no-store`), and the link starts a passkey ceremony (the finish needs a
    ///   browser). `GET /api/v1/tokens?kind=bootstrap` lists exactly the token's credential, and
    ///   `DELETE /api/v1/tokens/{id}` revokes it.
    /// - Then every member refuses the token through its own port-forward: 401 `unauthorized`
    ///   on the API and 401 `bootstrap-invalid` on setup.
    /// - Members admit each other with the separate join token, so a member wiped with its
    ///   volume still auto-joins through another member. It still mounts the Secret: once it has
    ///   synced, its log says the token was revoked, and it refuses the token too.
    fn first_admin_via_setup_then_revoke(&mut self) -> Result<()> {
        let token = self
            .api_token
            .clone()
            .context("no bootstrap token: the API is not reachable in this scenario")?;
        let auth = [bearer(&token)];
        let members: Vec<(&str, String)> = MAIN
            .pods(self.replicas)
            .into_iter()
            .map(|pod| (NAMESPACE, pod))
            .chain(
                JOIN.pods(JOIN_REPLICAS)
                    .into_iter()
                    .map(|pod| (JOIN.namespace, pod)),
            )
            .collect();

        // Before: every member accepts the token, so the refusals below are the revocation's.
        let mut credential: Option<String> = None;
        for (namespace, pod) in &members {
            let forward = PortForward::open(&self.context, namespace, &format!("pod/{pod}"))?;
            let session = request(forward.port, "GET", "/api/v1/auth/session", &auth, None)?;
            let body = session.json();
            ensure!(
                session.status == 200 && body["principal"]["kind"] == "bootstrap",
                "{pod}: GET /api/v1/auth/session with the bootstrap token answered {}: {body}",
                session.status
            );
            let id = body["credential_id"]
                .as_str()
                .with_context(|| format!("{pod}'s session answer has no credential_id: {body}"))?;
            match &credential {
                None => credential = Some(id.to_string()),
                Some(first) => ensure!(
                    first == id,
                    "{pod} authenticates the token as credential {id}, {} as {first}",
                    members[0].1
                ),
            }
        }
        let credential = credential.context("the mesh has no members")?;

        let founder = pod_name(0);
        let forward = PortForward::open(&self.context, NAMESPACE, &format!("pod/{founder}"))?;
        let created = request(
            forward.port,
            "POST",
            "/api/v1/setup",
            &auth,
            Some(&json!({"username": SETUP_ADMIN, "display_name": "E2E first admin"})),
        )?;
        let body = created.json();
        ensure!(
            created.status == 201,
            "POST /api/v1/setup on {founder} answered {}: {body}",
            created.status
        );
        ensure!(
            body["user"]["username"] == SETUP_ADMIN && body["user"]["role"] == "admin",
            "setup created {}, not the administrator {SETUP_ADMIN}",
            body["user"]
        );
        ensure!(
            created
                .header("cache-control")
                .is_some_and(|v| v.contains("no-store")),
            "the setup answer carries an enrollment token but is cacheable: Cache-Control {:?}",
            created.header("cache-control")
        );
        let enrollment = body["enrollment"]["token"]
            .as_str()
            .filter(|t| t.starts_with("mue_"))
            .context("the setup answer has no enrollment token (mue_…)")?;
        let started = post_secret(
            forward.port,
            "/api/v1/auth/enrollment/start",
            &json!({"token": enrollment}),
        )?;
        let body = started.json();
        ensure!(
            started.status == 200,
            "POST /api/v1/auth/enrollment/start with the setup link answered {}: {body}",
            started.status
        );
        ensure!(
            body["ceremony_id"].as_str().is_some_and(|c| !c.is_empty())
                && body["user"]["username"] == SETUP_ADMIN,
            "the enrollment did not start a ceremony for {SETUP_ADMIN}: user {}",
            body["user"]
        );

        let listed = request(
            forward.port,
            "GET",
            "/api/v1/tokens?kind=bootstrap",
            &auth,
            None,
        )?;
        let body = listed.json();
        ensure!(
            listed.status == 200,
            "GET /api/v1/tokens?kind=bootstrap answered {}: {body}",
            listed.status
        );
        let items = body["items"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        ensure!(
            items.len() == 1
                && items[0]["id"] == credential.as_str()
                && items[0]["kind"] == "bootstrap"
                && body["next_cursor"].is_null(),
            "GET /api/v1/tokens?kind=bootstrap lists {}, not just the token's credential {credential}",
            body["items"]
        );
        let revoked = request(
            forward.port,
            "DELETE",
            &format!("/api/v1/tokens/{credential}"),
            &auth,
            None,
        )?;
        ensure!(
            revoked.status == 204,
            "DELETE /api/v1/tokens/{credential} answered {}: {}",
            revoked.status,
            revoked.body
        );
        drop(forward);
        // Revoked: no API check can present it any more.
        self.api_token = None;
        let revoked_at = Instant::now();
        for (namespace, pod) in &members {
            refuses_revoked_token(
                &self.context,
                namespace,
                pod,
                &auth,
                Duration::from_secs(60),
            )?;
        }
        let refused_after = revoked_at.elapsed().as_secs();

        let mesh = self.cluster_id.clone().context("no cluster id recorded")?;
        let pod = pod_name(2);
        let uid = self.pod_uid(&pod)?;
        let claim = format!("data-{pod}");
        let claim_uid = self.object_uid("pvc", &claim)?;
        let wiped = Instant::now();
        output(
            self.kubectl()
                .args(["delete", "pvc", &claim, "--wait=false"]),
            "kubectl delete pvc",
        )?;
        output(
            self.kubectl_unbounded()
                .args(["delete", "pod", &pod, "--wait=true", "--timeout=180s"]),
            "kubectl delete pod",
        )?;
        self.wait_replaced_and_ready(&pod, &uid)?;
        let ready_after = wiped.elapsed().as_secs();
        ensure!(
            self.object_uid("pvc", &claim)? != claim_uid,
            "{claim} is still the old volume claim"
        );
        let log = self.logs(&pod)?;
        ensure!(
            !log.contains("initialized mesh"),
            "{pod} founded a mesh:\n{}",
            matching_lines(&log, "initialized mesh")
        );
        ensure!(
            log.contains(&format!("joined mesh {mesh}")),
            "{pod}'s log has no \"joined mesh {mesh}\""
        );
        let via = joined_via(&log).with_context(|| format!("{pod}'s log names no sponsor"))?;
        let own = format!("{pod}.{NAMESPACE}.svc.cluster.local:8791");
        ensure!(
            via.ends_with(":8791") && via != own,
            "{pod} joined via {via}, not through another member's enrollment listener"
        );
        // A wiped member stores the file's token only after it synced with a peer, so the
        // replicated revocation is already there and the file cannot revive the token. Its log
        // saying so is what makes the refusal below more than "not stored yet".
        wait_until(
            &format!("{pod} logging {FILE_TOKEN_REVOKED:?}"),
            REJOIN_AFTER_WIPE
                .saturating_sub(wiped.elapsed())
                .max(Duration::from_secs(60)),
            POLL,
            || Ok(self.logs(&pod)?.contains(FILE_TOKEN_REVOKED).then_some(())),
        )?;
        let found_after = wiped.elapsed().as_secs();
        refuses_revoked_token(&self.context, NAMESPACE, &pod, &auth, Duration::ZERO)?;
        self.ensure_all_ready()?;
        self.note = Some(format!(
            "all {} members refused the token {refused_after} s after the revocation; {pod} wiped: Ready after {ready_after} s, joined via {via}, found the token revoked after {found_after} s",
            members.len()
        ));
        Ok(())
    }

    /// A monitor created through `from` is listed through `to` within 30 s.
    fn replicates(&self, from: &str, to: &str) -> Result<()> {
        self.replicates_across((NAMESPACE, from), (NAMESPACE, to))
    }

    /// A monitor created through `from` is listed through `to` within 30 s, each a
    /// (namespace, pod).
    fn replicates_across(
        &self,
        (from_namespace, from): (&str, &str),
        (to_namespace, to): (&str, &str),
    ) -> Result<()> {
        let name = format!("e2e-replication-{}", unix_ms());
        let body = json!({
            "name": name,
            "check": {"type": "http", "url": "https://example.com"},
            "interval_seconds": 60,
            "timeout_ms": 5000,
        });
        let created = {
            let api = self.api_in(from_namespace, from)?;
            api.call("POST", "/api/v1/monitors", Some(&body))?
        };
        ensure!(
            matches!(created.0, 200 | 201),
            "creating a monitor on {from} answered {}: {}",
            created.0,
            created.1
        );
        let api = self.api_in(to_namespace, to)?;
        wait_until(
            &format!("the monitor listed on {to}"),
            Duration::from_secs(30),
            Duration::from_secs(1),
            || {
                let (status, list) = api.call("GET", "/api/v1/monitors?limit=200", None)?;
                ensure!(status == 200, "listing monitors answered {status}: {list}");
                let listed = list["items"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|m| m["name"] == name.as_str()));
                Ok(listed.then_some(()))
            },
        )
    }

    /// `pod`'s mesh view shows every member `0..replicas` alive (and nothing else) within `within`.
    fn wait_all_alive(&self, pod: &str, within: Duration) -> Result<()> {
        self.wait_alive(NAMESPACE, pod, &MAIN.pods(self.replicas), within)
    }

    /// The mesh view of `pod` (in `namespace`) shows exactly `expected` alive, itself included,
    /// within `within`.
    fn wait_alive(
        &self,
        namespace: &str,
        pod: &str,
        expected: &BTreeSet<String>,
        within: Duration,
    ) -> Result<()> {
        let api = self.api_in(namespace, pod)?;
        wait_until(
            &format!("{pod} seeing {} alive members", expected.len()),
            within,
            POLL,
            || {
                let (status, view) = api.call("GET", "/api/v1/mesh", None)?;
                ensure!(status == 200, "GET /api/v1/mesh answered {status}: {view}");
                let alive = alive_members(&view, pod);
                let names: BTreeSet<String> = alive.iter().cloned().collect();
                Ok((alive.len() == expected.len() && names == *expected).then_some(()))
            },
        )
        .with_context(|| {
            let view = api.call("GET", "/api/v1/mesh", None).map(|v| v.1);
            format!("last mesh view: {}", peers_summary(view.as_ref().ok()))
        })
    }

    // ---- setup -----------------------------------------------------------------------------

    /// The authority bundle, the join token and the bootstrap token of the main release.
    fn create_secrets(&mut self) -> Result<()> {
        let (bundle, mesh) = self.authority_bundle()?;
        self.create_secret(NAMESPACE, AUTHORITY_SECRET, &[("bundle.json", &bundle)])?;
        drop(bundle);
        self.cluster_id = Some(mesh);
        self.create_secret(
            NAMESPACE,
            JOIN_SECRET,
            &[("token", &cluster::random_hex(32)?)],
        )?;
        let bootstrap = cluster::random_hex(32)?;
        self.create_secret(NAMESPACE, BOOTSTRAP_SECRET, &[("token", &bootstrap)])?;
        self.api_token = Some(bootstrap);
        Ok(())
    }

    /// A new authority bundle, made by the image itself (`meshuptime authority create`): its
    /// JSON and its mesh id. The file lives in a private directory only until it is read.
    fn authority_bundle(&self) -> Result<(String, String)> {
        if self.work.exists() {
            std::fs::remove_dir_all(&self.work)?;
        }
        std::fs::create_dir_all(&self.work)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.work, std::fs::Permissions::from_mode(0o700))?;
        }
        let result = self.authority_bundle_in();
        let _ = std::fs::remove_dir_all(&self.work);
        result
    }

    fn authority_bundle_in(&self) -> Result<(String, String)> {
        let uid = output(Command::new("id").arg("-u"), "id -u")?;
        let gid = output(Command::new("id").arg("-g"), "id -g")?;
        output(
            Command::new("docker").args([
                "run",
                "--rm",
                "--network",
                "none",
                // As this user: on a Linux host the image's nonroot user could not write to this
                // private directory (Docker Desktop maps ownership either way).
                "--user",
                &format!("{uid}:{gid}"),
                "--volume",
                &format!("{}:/out", self.work.display()),
                &self.image.reference,
                "authority",
                "create",
                "--out",
                "/out/bundle.json",
            ]),
            "meshuptime authority create",
        )?;
        let text = std::fs::read_to_string(self.work.join("bundle.json"))
            .context("reading the generated bundle")?;
        let bundle: Value = serde_json::from_str(&text).context("parsing the generated bundle")?;
        let mesh = bundle["cluster_id"]
            .as_str()
            .context("the bundle has no cluster_id")?
            .to_string();
        Ok((text, mesh))
    }

    /// A namespace that enforces the restricted Pod Security Standard.
    fn create_namespace(&self, namespace: &str) -> Result<()> {
        output(
            self.kubectl_in(namespace)
                .args(["create", "namespace", namespace]),
            "kubectl create namespace",
        )?;
        output(
            self.kubectl_in(namespace).args([
                "label",
                "namespace",
                namespace,
                "pod-security.kubernetes.io/enforce=restricted",
                "pod-security.kubernetes.io/enforce-version=latest",
            ]),
            "kubectl label namespace",
        )
        .map(|_| ())
    }

    /// A Secret of `(key, value)` entries, created through kubectl's stdin.
    fn create_secret(&self, namespace: &str, name: &str, entries: &[(&str, &str)]) -> Result<()> {
        let data: serde_json::Map<String, Value> = entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), Value::String((*value).to_string())))
            .collect();
        let secret = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {"name": name, "namespace": namespace},
            "type": "Opaque",
            "stringData": data,
        });
        output_with_stdin(
            self.kubectl_in(namespace)
                .args(["create", "--filename", "-"]),
            secret.to_string().as_bytes(),
            &format!("kubectl create secret {name}"),
        )
        .map(|_| ())
    }

    /// The Secret `name` of namespace `from`, copied into namespace `to`.
    fn copy_secret(&self, name: &str, from: &str, to: &str) -> Result<()> {
        let secret = output(
            self.kubectl_in(from)
                .args(["get", "secret", name, "--output", "json"]),
            &format!("kubectl get secret {name}"),
        )?;
        let secret: Value = serde_json::from_str(&secret)
            .map_err(|_| anyhow!("the Secret {name} in {from} is not JSON"))?;
        let copy = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {"name": name, "namespace": to},
            "type": secret["type"],
            "data": secret["data"],
        });
        output_with_stdin(
            self.kubectl_in(to).args(["create", "--filename", "-"]),
            copy.to_string().as_bytes(),
            &format!("kubectl create secret {name} (copied from {from})"),
        )
        .map(|_| ())
    }

    /// MetalLB in L2 mode with an address pool at the top of the k3d network; returns the
    /// pool's first `count` addresses.
    /// MetalLB with a pool of `count` addresses at the top of the k3d network: the addresses,
    /// and the network's IPv4 subnet.
    fn install_metallb(&self, count: usize) -> Result<(Vec<String>, String)> {
        let manifest = metallb_manifest(&self.root)?;
        output_with_stdin(
            self.kubectl_in(METALLB_NAMESPACE)
                .args(["apply", "--server-side", "--filename", "-"]),
            manifest.as_bytes(),
            "kubectl apply (MetalLB)",
        )?;
        for workload in ["deployment/controller", "daemonset/speaker"] {
            output(
                self.kubectl_unbounded_in(METALLB_NAMESPACE).args([
                    "rollout",
                    "status",
                    workload,
                    "--timeout=300s",
                ]),
                &format!("kubectl rollout status {workload} (MetalLB)"),
            )?;
        }
        let ipam = output(
            Command::new("docker").args([
                "network",
                "inspect",
                NETWORK,
                "--format",
                "{{json .IPAM.Config}}",
            ]),
            "docker network inspect",
        )?;
        let ipam: Value = serde_json::from_str(&ipam).context("parsing the network's IPAM")?;
        let subnet = ipam
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["Subnet"].as_str())
            .find(|s| s.contains('.'))
            .with_context(|| format!("the network {NETWORK} has no IPv4 subnet: {ipam}"))?;
        let (first, last) = lb_pool(subnet)?;
        let config = json!({
            "apiVersion": "v1",
            "kind": "List",
            "items": [
                {
                    "apiVersion": "metallb.io/v1beta1",
                    "kind": "IPAddressPool",
                    "metadata": {"name": METALLB_POOL, "namespace": METALLB_NAMESPACE},
                    // Only Services that ask for the pool get its addresses.
                    "spec": {"addresses": [format!("{first}-{last}")], "autoAssign": false},
                },
                {
                    "apiVersion": "metallb.io/v1beta1",
                    "kind": "L2Advertisement",
                    "metadata": {"name": METALLB_POOL, "namespace": METALLB_NAMESPACE},
                    "spec": {"ipAddressPools": [METALLB_POOL]},
                },
            ],
        })
        .to_string();
        // MetalLB's webhook checks the pool, and may answer only a little after the rollout.
        wait_until(
            "MetalLB accepting the address pool",
            Duration::from_secs(120),
            POLL,
            || {
                output_with_stdin(
                    self.kubectl_in(METALLB_NAMESPACE)
                        .args(["apply", "--filename", "-"]),
                    config.as_bytes(),
                    "kubectl apply (MetalLB address pool)",
                )
                .map(Some)
            },
        )?;
        Ok((pool_addresses(first, count), subnet.to_string()))
    }

    /// The pod ranges of the cluster's nodes.
    fn pod_cidrs(&self) -> Result<Vec<String>> {
        let ranges = output(
            self.kubectl().args([
                "get",
                "nodes",
                "--output",
                "jsonpath={.items[*].spec.podCIDR}",
            ]),
            "kubectl get nodes",
        )?;
        let ranges: Vec<String> = ranges.split_whitespace().map(String::from).collect();
        ensure!(!ranges.is_empty(), "the nodes have no pod ranges");
        Ok(ranges)
    }

    // ---- helpers ---------------------------------------------------------------------------

    /// kubectl on the e2e cluster and the main release's namespace only.
    /// Every request is bounded, so a poll never hangs on the API server.
    fn kubectl(&self) -> Command {
        self.kubectl_in(NAMESPACE)
    }

    /// kubectl on the e2e cluster and `namespace`, each request bounded.
    fn kubectl_in(&self, namespace: &str) -> Command {
        let mut command = self.kubectl_unbounded_in(namespace);
        command.args(["--request-timeout", "60s"]);
        command
    }

    /// For commands that watch (`delete --wait`) and bound themselves with `--timeout`.
    fn kubectl_unbounded(&self) -> Command {
        self.kubectl_unbounded_in(NAMESPACE)
    }

    fn kubectl_unbounded_in(&self, namespace: &str) -> Command {
        let mut command = Command::new("kubectl");
        command.args(["--context", &self.context, "--namespace", namespace]);
        command
    }

    /// `helm install|upgrade` of the main release with the e2e values and every `--set` so far;
    /// `wait` is the `--wait --timeout` bound, if any.
    fn helm_deploy(&self, verb: &str, wait: Option<&str>) -> Result<()> {
        self.helm_release(verb, &MAIN, &self.sets, wait)
    }

    /// `helm install|upgrade` of `release` with the e2e values, the image and `sets`.
    fn helm_release(
        &self,
        verb: &str,
        release: &Release,
        sets: &[(&str, String)],
        wait: Option<&str>,
    ) -> Result<()> {
        self.helm_release_with(verb, release, sets, &[], wait)
    }

    /// [`E2e::helm_release`] with extra `flags` (e.g. `--force-conflicts`).
    fn helm_release_with(
        &self,
        verb: &str,
        release: &Release,
        sets: &[(&str, String)],
        flags: &[&str],
        wait: Option<&str>,
    ) -> Result<()> {
        let mut command = helm_cluster_command(&self.helm, &self.root);
        command
            .args([verb, release.name, CHART_DIR])
            .args([
                "--kube-context",
                &self.context,
                "--namespace",
                release.namespace,
            ])
            .arg("--values")
            .arg(self.root.join(VALUES));
        for set in self
            .image
            .helm_sets("image")
            .into_iter()
            .chain(self.web_image.helm_sets("web.image"))
        {
            command.args(["--set", &set]);
        }
        for (flag, set) in sets {
            command.args([flag, set.as_str()]);
        }
        command.args(flags);
        if let Some(timeout) = wait {
            command.args(["--wait", "--timeout", timeout]);
        }
        output(&mut command, &format!("helm {verb} {}", release.name)).map(|_| ())
    }

    fn pods(&self) -> Result<Vec<Value>> {
        self.pods_of(&MAIN)
    }

    /// The mesh pods of `release`.
    fn pods_of(&self, release: &Release) -> Result<Vec<Value>> {
        self.pods_matching(release.namespace, &release.selector())
    }

    /// The web console pods of `release`.
    fn web_pods_of(&self, release: &Release) -> Result<Vec<Value>> {
        self.pods_matching(release.namespace, &release.web_selector())
    }

    fn pods_matching(&self, namespace: &str, selector: &str) -> Result<Vec<Value>> {
        let list = output(
            self.kubectl_in(namespace).args([
                "get",
                "pods",
                "--selector",
                selector,
                "--output",
                "json",
            ]),
            "kubectl get pods",
        )?;
        let list: Value = serde_json::from_str(&list).context("parsing the pod list")?;
        Ok(list["items"].as_array().cloned().unwrap_or_default())
    }

    /// Exactly `WEB_REPLICAS` console pods of the main release exist and are Ready; their names.
    fn ensure_web_ready(&self) -> Result<Vec<String>> {
        wait_until(
            &format!("{WEB_REPLICAS} console pods of {} Ready", MAIN.name),
            Duration::from_secs(180),
            POLL,
            || {
                let pods = self.web_pods_of(&MAIN)?;
                let ready: Vec<String> = pods
                    .iter()
                    .filter(|p| is_ready(p))
                    .filter_map(|p| p["metadata"]["name"].as_str().map(String::from))
                    .collect();
                Ok((pods.len() == WEB_REPLICAS && ready.len() == WEB_REPLICAS).then_some(ready))
            },
        )
    }

    /// Whether a TCP connection from the console pod `pod` to `host:port` opens within 3 s
    /// (busybox `nc` in the image). A connection the network policy drops is `false`; kubectl
    /// failing to run the command at all is an error.
    fn console_reaches(&self, pod: &str, host: &str, port: u16) -> Result<bool> {
        let out = self
            .kubectl()
            .args(["exec", pod, "--container", "web", "--"])
            .args(["nc", "-z", "-w", "3", host, &port.to_string()])
            .stdin(Stdio::null())
            .output()
            .context("running kubectl exec")?;
        if out.status.success() {
            return Ok(true);
        }
        let said = String::from_utf8_lossy(&out.stderr);
        ensure!(
            said.contains("command terminated with exit code"),
            "kubectl exec {pod} -- nc {host} {port} failed: {}",
            said.trim()
        );
        Ok(false)
    }

    fn pod(&self, name: &str) -> Result<Option<Value>> {
        let pod = output(
            self.kubectl()
                .args(["get", "pod", name, "--ignore-not-found", "--output", "json"]),
            "kubectl get pod",
        )?;
        if pod.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&pod).context("parsing a pod")?))
    }

    fn object_uid(&self, kind: &str, name: &str) -> Result<String> {
        let uid = output(
            self.kubectl()
                .args(["get", kind, name, "--output", "jsonpath={.metadata.uid}"]),
            &format!("kubectl get {kind}"),
        )?;
        ensure!(!uid.is_empty(), "{kind} {name} has no uid");
        Ok(uid)
    }

    fn pod_uid(&self, name: &str) -> Result<String> {
        self.object_uid("pod", name)
    }

    /// A stable pod UID alone misses container restarts within it.
    fn healthy_peers_except(&self, excluded: &str) -> Result<BTreeSet<(String, String, u64)>> {
        let mut peers = BTreeSet::new();
        for pod in self.pods()? {
            let name = pod["metadata"]["name"]
                .as_str()
                .context("pod name missing")?;
            if name == excluded {
                continue;
            }
            ensure!(is_ready(&pod), "{name} is not Ready");
            let uid = pod["metadata"]["uid"].as_str().context("pod UID missing")?;
            let restarts = pod["status"]["containerStatuses"][0]["restartCount"]
                .as_u64()
                .context("restart count missing")?;
            peers.insert((name.to_owned(), uid.to_owned(), restarts));
        }
        ensure!(peers.len() + 1 == self.replicas, "missing healthy peer");
        Ok(peers)
    }

    fn service_cluster_ip(&self, name: &str) -> Result<String> {
        let ip = output(
            self.kubectl().args([
                "get",
                "service",
                name,
                "--output",
                "jsonpath={.spec.clusterIP}",
            ]),
            "kubectl get service",
        )?;
        ensure!(!ip.is_empty() && ip != "None", "{name} has no ClusterIP");
        Ok(ip)
    }

    /// Exactly the main release's members `0..replicas` exist and are Ready.
    fn ensure_all_ready(&self) -> Result<()> {
        self.ensure_ready(&MAIN, self.replicas)
    }

    /// Exactly the members `0..replicas` of `release` exist and are Ready.
    fn ensure_ready(&self, release: &Release, replicas: usize) -> Result<()> {
        let expected = release.pods(replicas);
        wait_until(
            &format!("all {replicas} members of {} Ready", release.name),
            MEMBER_READY,
            POLL,
            || {
                let pods = self.pods_of(release)?;
                let names: BTreeSet<String> = pods
                    .iter()
                    .filter(|p| is_ready(p))
                    .filter_map(|p| p["metadata"]["name"].as_str().map(String::from))
                    .collect();
                Ok((pods.len() == replicas && names == expected).then_some(()))
            },
        )
    }

    /// Waits for `name` to exist as a new pod (not `old_uid`) and be Ready.
    fn wait_replaced_and_ready(&self, name: &str, old_uid: &str) -> Result<()> {
        wait_until(
            &format!("{name} recreated and Ready"),
            MEMBER_READY,
            POLL,
            || {
                let Some(pod) = self.pod(name)? else {
                    return Ok(None);
                };
                let replaced = pod["metadata"]["uid"]
                    .as_str()
                    .is_some_and(|u| u != old_uid);
                Ok((replaced && is_ready(&pod)).then_some(()))
            },
        )
    }

    fn rollout_complete(&self) -> Result<bool> {
        let set = output(
            self.kubectl()
                .args(["get", "statefulset", RELEASE, "--output", "json"]),
            "kubectl get statefulset",
        )?;
        let set: Value = serde_json::from_str(&set).context("parsing the StatefulSet")?;
        let status = &set["status"];
        let replicas = self.replicas as u64;
        Ok(
            status["observedGeneration"].as_u64() >= set["metadata"]["generation"].as_u64()
                && status["updateRevision"] == status["currentRevision"]
                && status["updatedReplicas"].as_u64() == Some(replicas)
                && status["readyReplicas"].as_u64() == Some(replicas),
        )
    }

    /// The pod's log: the previous container's, if it restarted, then the current one's.
    fn logs(&self, pod: &str) -> Result<String> {
        self.logs_in(NAMESPACE, pod)
    }

    fn logs_in(&self, namespace: &str, pod: &str) -> Result<String> {
        let previous = output(
            self.kubectl_in(namespace).args(["logs", pod, "--previous"]),
            "kubectl logs --previous",
        )
        .unwrap_or_default();
        let current = output(
            self.kubectl_in(namespace).args(["logs", pod]),
            "kubectl logs",
        )?;
        Ok(format!("{previous}\n{current}"))
    }

    /// A port-forward to the main release member's API.
    fn api(&self, pod: &str) -> Result<Api> {
        self.api_in(NAMESPACE, pod)
    }

    /// A port-forward to the API of `pod` with the current test credential.
    fn api_in(&self, namespace: &str, pod: &str) -> Result<Api> {
        let token = self
            .api_token
            .clone()
            .context("no API credential in this scenario")?;
        Ok(Api {
            forward: PortForward::open(&self.context, namespace, &format!("pod/{pod}"))?,
            token,
        })
    }

    /// `GET /api/v1/mesh` on `pod`, retried through a fresh port-forward for up to a minute.
    fn mesh_view(&self, pod: &str) -> Result<Value> {
        wait_until(
            &format!("GET /api/v1/mesh on {pod}"),
            Duration::from_secs(60),
            POLL,
            || {
                let (status, view) = self.api(pod)?.call("GET", "/api/v1/mesh", None)?;
                ensure!(status == 200, "answered {status}: {view}");
                Ok(Some(view))
            },
        )
    }

    fn local_node_id(&self, pod: &str) -> Result<String> {
        let view = self.mesh_view(pod)?;
        Ok(view["local_node_id"]
            .as_str()
            .with_context(|| format!("{pod}'s mesh view has no local_node_id"))?
            .to_string())
    }

    /// Per release that exists: its pods and volume claims (and Services, past the main
    /// release), and the last log lines of every member or console pod that is not Ready.
    fn diagnostics(&self) -> String {
        let mut out = String::new();
        for release in [MAIN, LB, JOIN] {
            let kinds = if release.namespace == NAMESPACE {
                "pods,pvc"
            } else {
                "pods,pvc,services"
            };
            let listed = output(
                self.kubectl_in(release.namespace)
                    .args(["get", kinds, "--output", "wide"]),
                &format!("kubectl get {kinds}"),
            )
            .unwrap_or_else(|e| format!("{e:#}"));
            // kubectl says "No resources found" on stderr: a release not installed yet.
            if listed.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            if release.namespace != NAMESPACE {
                out.push_str(&format!("--- namespace {}\n", release.namespace));
            }
            out.push_str(&listed);
            let mut pods = self.pods_of(&release).unwrap_or_default();
            pods.extend(self.web_pods_of(&release).unwrap_or_default());
            for pod in pods {
                if is_ready(&pod) {
                    continue;
                }
                let name = pod["metadata"]["name"].as_str().unwrap_or_default();
                let log = output(
                    self.kubectl_in(release.namespace)
                        .args(["logs", name, "--tail", "15"]),
                    "kubectl logs",
                )
                .unwrap_or_else(|e| format!("{e:#}"));
                out.push_str(&format!("\n--- {name} (not Ready), last lines:\n{log}"));
            }
        }
        out
    }
}

/// A member's API through `kubectl port-forward`, authenticated with the bootstrap token.
struct Api {
    forward: PortForward,
    token: String,
}

impl Api {
    /// One request; returns the status and the JSON body (`null` when empty).
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value)> {
        let response = request(
            self.forward.port,
            method,
            path,
            &[bearer(&self.token)],
            body,
        )?;
        Ok((response.status, response.json()))
    }
}

/// The `Authorization` header for an API token.
fn bearer(token: &str) -> String {
    format!("Authorization: Bearer {token}")
}

/// `pod` (in `namespace`) refuses the revoked bootstrap token (`auth`, its header) within
/// `within` (zero: on the first try): 401 `unauthorized` on `GET /api/v1/auth/session`, then
/// 401 `bootstrap-invalid` on `POST /api/v1/setup`, which would otherwise create another
/// administrator.
fn refuses_revoked_token(
    context: &str,
    namespace: &str,
    pod: &str,
    auth: &[String],
    within: Duration,
) -> Result<()> {
    let forward = PortForward::open(context, namespace, &format!("pod/{pod}"))?;
    let refused = wait_until(
        &format!("{pod} refusing the revoked bootstrap token"),
        within,
        POLL,
        || {
            let session = request(forward.port, "GET", "/api/v1/auth/session", auth, None)?;
            Ok((session.status != 200).then_some(session))
        },
    )?;
    let body = refused.json();
    ensure!(
        refused.status == 401 && body["code"] == "unauthorized",
        "{pod}: GET /api/v1/auth/session with the revoked bootstrap token answered {}: {body}",
        refused.status
    );
    let setup = request(
        forward.port,
        "POST",
        "/api/v1/setup",
        auth,
        Some(&json!({"username": SETUP_REFUSED})),
    )?;
    let body = setup.json();
    ensure!(
        setup.status == 401 && body["code"] == "bootstrap-invalid",
        "{pod}: POST /api/v1/setup with the revoked bootstrap token answered {}: {body}",
        setup.status
    );
    Ok(())
}

/// A member as `GET /api/v1/system` names itself.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Member {
    name: String,
    id: String,
}

impl std::fmt::Display for Member {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.name, self.id)
    }
}

/// The member that answers `GET /api/v1/system` through the console at a port-forward's local
/// port, and the `mu_lb` cookie the answer sets, if any.
fn served_by(port: u16, headers: &[String]) -> Result<(Member, Option<String>)> {
    let response = request(port, "GET", "/api/v1/system", headers, None)?;
    ensure!(
        response.status == 200,
        "GET /api/v1/system answered {}: {}",
        response.status,
        response.body
    );
    let system: Value =
        serde_json::from_str(&response.body).context("parsing GET /api/v1/system")?;
    let field = |key: &str| {
        system[key]
            .as_str()
            .map(String::from)
            .with_context(|| format!("GET /api/v1/system has no {key}: {system}"))
    };
    let member = Member {
        name: field("node_name")?,
        id: field("node_id")?,
    };
    Ok((member, response.cookie(LB_COOKIE)))
}

/// The one member that answers `times` calls carrying the `mu_lb` cookie in `headers`, none of
/// which is given a new cookie (Caddy sets one only when the cookie matches no member).
fn stuck_to(port: u16, headers: &[String], times: usize) -> Result<Member> {
    let mut seen = BTreeSet::new();
    for _ in 0..times {
        let (member, renewed) = served_by(port, headers)?;
        ensure!(
            renewed.is_none(),
            "a call carrying the {LB_COOKIE} cookie was given a new one by {member}: it matched no member"
        );
        seen.insert(member);
    }
    ensure!(
        seen.len() == 1,
        "{times} calls carrying the {LB_COOKIE} cookie were answered by {} members: {}",
        seen.len(),
        seen.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    seen.pop_first().context("no call was answered")
}

/// One request to a port-forward's local port, through curl. The `headers` go to curl on stdin
/// (`-H @-`), so a token or a cookie is never on its command line.
fn request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[String],
    body: Option<&Value>,
) -> Result<Response> {
    let mut command = Command::new("curl");
    command
        .args(["--silent", "--show-error", "--max-time", "10", "--include"])
        .args(["--request", method, "--header", "@-"]);
    if let Some(body) = body {
        command
            .args(["--header", "Content-Type: application/json"])
            .args(["--data-binary", &body.to_string()]);
    }
    command.arg(format!("http://127.0.0.1:{port}{path}"));
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running curl")?;
    let mut stdin = child.stdin.take().context("curl has no stdin")?;
    for header in headers {
        writeln!(stdin, "{header}")?;
    }
    drop(stdin);
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "{method} {path}: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Response::parse(&String::from_utf8_lossy(&out.stdout))
        .with_context(|| format!("{method} {path}"))
}

/// A POST whose JSON `body` carries a secret (an enrollment token), with no credential header:
/// the body goes to curl on stdin (`--data-binary @-`), never on its command line.
fn post_secret(port: u16, path: &str, body: &Value) -> Result<Response> {
    let out = output_with_stdin(
        Command::new("curl")
            .args(["--silent", "--show-error", "--max-time", "10", "--include"])
            .args(["--request", "POST"])
            .args(["--header", "Content-Type: application/json"])
            .args(["--data-binary", "@-"])
            .arg(format!("http://127.0.0.1:{port}{path}")),
        body.to_string().as_bytes(),
        &format!("curl POST {path}"),
    )?;
    Response::parse(&out).with_context(|| format!("POST {path}"))
}

/// An HTTP response as `curl --include` prints it.
#[derive(Debug)]
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    /// The final response in curl's output (an interim `1xx` one is skipped).
    fn parse(raw: &str) -> Result<Response> {
        let mut rest = raw;
        loop {
            let (head, body) = rest.split_once("\r\n\r\n").unwrap_or((rest, ""));
            let mut lines = head.split("\r\n");
            let status_line = lines.next().unwrap_or_default();
            let status: u16 = status_line
                .strip_prefix("HTTP/")
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .with_context(|| format!("not an HTTP status line: {status_line:?}"))?;
            if (100..200).contains(&status) {
                rest = body;
                continue;
            }
            let headers = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                .collect();
            return Ok(Response {
                status,
                headers,
                body: body.to_string(),
            });
        }
    }

    /// The body as JSON: `null` when empty, the text itself when it is not JSON.
    fn json(&self) -> Value {
        if self.body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&self.body).unwrap_or_else(|_| Value::String(self.body.clone()))
        }
    }

    /// The first value of the header `name` (any case).
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The value a `Set-Cookie` header of the response gives the cookie `name`.
    fn cookie(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case("set-cookie"))
            .find_map(|(_, value)| {
                let (cookie, value) = value.split(';').next()?.trim().split_once('=')?;
                (cookie == name).then(|| value.to_string())
            })
    }
}

/// `kubectl port-forward <target> :8080` (`pod/<name>`, `service/<name>`), stopped when dropped.
struct PortForward {
    child: Child,
    port: u16,
}

impl PortForward {
    fn open(context: &str, namespace: &str, target: &str) -> Result<PortForward> {
        let mut child = Command::new("kubectl")
            .args(["--context", context, "--namespace", namespace])
            .args(["port-forward", target, ":8080"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("running kubectl port-forward")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let mut stderr = child.stderr.take().context("no stderr")?;
        let (tx, rx) = mpsc::channel();
        // Both pipes are drained for the forward's lifetime, so kubectl never blocks on them.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = forwarded_port(&line) {
                    let _ = tx.send(port);
                }
            }
        });
        let errors = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&errors);
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            if let Ok(mut e) = sink.lock() {
                e.push_str(&text);
            }
        });
        let mut forward = PortForward { child, port: 0 };
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(port) => {
                forward.port = port;
                Ok(forward)
            }
            Err(_) => {
                let _ = forward.child.kill();
                let _ = forward.child.wait();
                std::thread::sleep(Duration::from_millis(100));
                let said = errors
                    .lock()
                    .map(|e| e.trim().to_string())
                    .unwrap_or_default();
                bail!("port-forward to {target} did not start: {said}")
            }
        }
    }
}

impl Drop for PortForward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The local port in kubectl's `Forwarding from 127.0.0.1:<port> -> 8080`.
fn forwarded_port(line: &str) -> Option<u16> {
    let rest = line.strip_prefix("Forwarding from 127.0.0.1:")?;
    rest.split_whitespace().next()?.parse().ok()
}

/// Runs a command to completion with no stdin; its stdout (trimmed), or both streams in the
/// error.
fn output(command: &mut Command, what: &str) -> Result<String> {
    let out = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {what}"))?;
    if !out.status.success() {
        bail!(
            "{what} failed ({}): {}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// [`output`] with `input` on the command's stdin, so Secrets and packages are never on a
/// command line or on disk.
fn output_with_stdin(command: &mut Command, input: &[u8], what: &str) -> Result<String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {what}"))?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let input = input.to_vec();
    // Written from another thread, so a command that answers before reading all of it cannot
    // block on a full pipe.
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output()?;
    let written = writer
        .join()
        .map_err(|_| anyhow!("writing to {what} panicked"))?;
    if !out.status.success() {
        bail!(
            "{what} failed ({}): {}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    written.with_context(|| format!("writing to {what}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The pinned MetalLB manifest, its images pinned by digest. Downloaded once into
/// `target/tools/metallb-<version>/` and checked against its SHA-256 on every use.
fn metallb_manifest(root: &Path) -> Result<String> {
    let dir = root
        .join("target")
        .join("tools")
        .join(format!("metallb-{METALLB_VERSION}"));
    let file = dir.join("metallb-native.yaml");
    let bytes = match std::fs::read(&file) {
        Ok(bytes) if verify_sha256(&bytes, METALLB_MANIFEST_SHA256).is_ok() => bytes,
        _ => {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            let part = dir.join("metallb-native.yaml.part");
            output(
                Command::new("curl")
                    .args(["-fsSL", "--retry", "3", "-o"])
                    .arg(&part)
                    .arg(METALLB_MANIFEST_URL),
                "curl (MetalLB manifest)",
            )?;
            let bytes = std::fs::read(&part)?;
            if let Err(e) = verify_sha256(&bytes, METALLB_MANIFEST_SHA256) {
                let _ = std::fs::remove_file(&part);
                return Err(e.context(format!("verifying {METALLB_MANIFEST_URL}")));
            }
            std::fs::rename(&part, &file)?;
            bytes
        }
    };
    pin_images(
        &String::from_utf8(bytes).context("the MetalLB manifest is not UTF-8")?,
        &METALLB_IMAGES,
    )
}

/// `manifest` with each `image: <reference>` line pinned to `<reference>@<digest>`. Every image
/// must be named exactly once, and none may be left unpinned.
fn pin_images(manifest: &str, images: &[(&str, &str)]) -> Result<String> {
    let mut pinned = manifest.to_string();
    for (image, digest) in images {
        let line = format!("image: {image}\n");
        ensure!(
            pinned.matches(&line).count() == 1,
            "the manifest does not name {image} exactly once"
        );
        pinned = pinned.replace(&line, &format!("image: {image}@{digest}\n"));
    }
    let unpinned: Vec<&str> = pinned
        .lines()
        .map(|l| l.trim().trim_start_matches("- "))
        .filter(|l| l.starts_with("image:") && !l.contains("@sha256:"))
        .collect();
    ensure!(
        unpinned.is_empty(),
        "the manifest has unpinned images: {unpinned:?}"
    );
    Ok(pinned)
}

/// The range MetalLB hands out in the k3d network `subnet` (IPv4 CIDR): addresses 200 to 250
/// of its last /24, far from the bottom where Docker numbers the containers.
fn lb_pool(subnet: &str) -> Result<(Ipv4Addr, Ipv4Addr)> {
    let (address, prefix) = subnet
        .split_once('/')
        .with_context(|| format!("{subnet:?} is not a CIDR"))?;
    let address: Ipv4Addr = address
        .parse()
        .with_context(|| format!("{subnet:?} is not an IPv4 CIDR"))?;
    let prefix: u32 = prefix
        .parse()
        .with_context(|| format!("{subnet:?} has no prefix length"))?;
    ensure!(
        (1..=24).contains(&prefix),
        "the network {subnet} is too small for an address pool (it needs a /24 or larger)"
    );
    let host_bits = u32::MAX >> prefix;
    let broadcast = u32::from(address) | host_bits;
    Ok((
        Ipv4Addr::from(broadcast - 55),
        Ipv4Addr::from(broadcast - 5),
    ))
}

/// The first `count` addresses from `first` on.
fn pool_addresses(first: Ipv4Addr, count: usize) -> Vec<String> {
    (0..count)
        .map(|i| Ipv4Addr::from(u32::from(first) + i as u32).to_string())
        .collect()
}

/// What a member's auto-join came through: the sponsor (`host:port`) or the package file in
/// its log's `joined mesh <id> as node <id> (<name>) via <what>`.
fn joined_via(log: &str) -> Option<String> {
    let line = log.lines().find(|l| l.contains("joined mesh "))?;
    let rest = &line[line.find("joined mesh ")?..];
    let via = &rest[rest.find(" via ")? + " via ".len()..];
    let end = via.find(['"', ' ', '\\']).unwrap_or(via.len());
    (end > 0).then(|| via[..end].to_string())
}

/// Polls `probe` every `every` until it yields a value; a probe error is remembered and
/// reported if the time runs out.
fn wait_until<T>(
    what: &str,
    within: Duration,
    every: Duration,
    mut probe: impl FnMut() -> Result<Option<T>>,
) -> Result<T> {
    let deadline = Instant::now() + within;
    let mut last_error = None;
    loop {
        match probe() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => {}
            Err(e) => last_error = Some(e),
        }
        if Instant::now() >= deadline {
            match last_error {
                Some(e) => bail!("{what}: not within {} s ({e:#})", within.as_secs()),
                None => bail!("{what}: not within {} s", within.as_secs()),
            }
        }
        std::thread::sleep(every);
    }
}

/// Ready, and not being deleted.
fn is_ready(pod: &Value) -> bool {
    pod["metadata"]["deletionTimestamp"].is_null()
        && pod["status"]["conditions"].as_array().is_some_and(|c| {
            c.iter()
                .any(|c| c["type"] == "Ready" && c["status"] == "True")
        })
}

/// The live members in a node's mesh view: its alive peers, and the node itself (`local`),
/// which the view lists only if it shows itself as a peer (`self`).
fn alive_members(view: &Value, local: &str) -> Vec<String> {
    let peers = view["peers"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut names: Vec<String> = peers
        .iter()
        .filter(|p| p["liveness"] == "alive" || p["liveness"] == "self")
        .filter_map(|p| p["name"].as_str().map(String::from))
        .collect();
    if !peers.iter().any(|p| p["liveness"] == "self") {
        names.push(local.to_string());
    }
    names
}

fn peers_summary(view: Option<&Value>) -> String {
    let Some(peers) = view.and_then(|v| v["peers"].as_array()) else {
        return "unavailable".into();
    };
    peers
        .iter()
        .map(|p| {
            format!(
                "{}={}",
                p["name"].as_str().unwrap_or("?"),
                p["liveness"].as_str().unwrap_or("?")
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The mesh id a member's log names first: `initialized mesh <id>`, `joined mesh <id>` or
/// `… of mesh <id>`.
fn cluster_id_in(log: &str) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for marker in ["initialized mesh ", "joined mesh ", " of mesh "] {
        let mut from = 0;
        while let Some(at) = log[from..].find(marker) {
            let start = from + at + marker.len();
            let candidate: String = log[start..].chars().take(36).collect();
            if is_uuid(&candidate) {
                if best.as_ref().is_none_or(|(pos, _)| start < *pos) {
                    best = Some((start, candidate));
                }
                break;
            }
            from = start;
        }
    }
    best.map(|(_, id)| id)
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn matching_lines(log: &str, needle: &str) -> String {
    log.lines()
        .filter(|l| l.contains(needle))
        .take(5)
        .collect::<Vec<_>>()
        .join("\n")
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|l| format!("      {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_references_split_into_chart_values() {
        let dev = ImageRef::parse("meshuptime/node:dev").unwrap();
        assert_eq!(
            (
                dev.repository.as_str(),
                dev.tag.as_deref(),
                dev.digest.as_deref()
            ),
            ("meshuptime/node", Some("dev"), None)
        );
        assert_eq!(
            dev.helm_sets("image"),
            ["image.repository=meshuptime/node", "image.tag=dev"]
        );
        let web = ImageRef::parse(WEB_IMAGE).unwrap();
        assert_eq!(
            web.helm_sets("web.image"),
            ["web.image.repository=meshuptime/web", "web.image.tag=dev"]
        );
        let port = ImageRef::parse("localhost:5000/mu/node").unwrap();
        assert_eq!(port.repository, "localhost:5000/mu/node");
        assert_eq!(port.tag.as_deref(), Some("latest"));
        let pinned = ImageRef::parse(
            "registry.example/node:1.0@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        assert_eq!(pinned.repository, "registry.example/node");
        assert_eq!(pinned.tag.as_deref(), Some("1.0"));
        assert!(pinned.digest.as_deref().unwrap().starts_with("sha256:0123"));
        assert!(ImageRef::parse("node:").is_err());
        assert!(ImageRef::parse("").is_err());
    }

    #[test]
    fn the_cluster_id_comes_from_the_first_membership_line() {
        let id = "0193a5b2-7c1d-7e2f-8a9b-0c1d2e3f4a5b";
        let other = "0193a5b2-0000-7e2f-8a9b-0c1d2e3f4a5b";
        let joined = format!(
            r#"{{"fields":{{"message":"not a member yet: auto-joining"}}}}
{{"fields":{{"message":"joined mesh {id} as node {other} (meshuptime-3) via meshuptime-0.mu-e2e.svc.cluster.local:8791"}}}}"#
        );
        assert_eq!(cluster_id_in(&joined).as_deref(), Some(id));
        let member = format!("already a member: node {other} of mesh {id}");
        assert_eq!(cluster_id_in(&member).as_deref(), Some(id));
        let founded = format!(
            "initialized mesh {id} from the authority bundle as node {other} (meshuptime-0)"
        );
        assert_eq!(cluster_id_in(&founded).as_deref(), Some(id));
        assert_eq!(cluster_id_in("joined mesh soon"), None);
        assert_eq!(cluster_id_in(""), None);
    }

    #[test]
    fn port_forward_output_names_the_local_port() {
        assert_eq!(
            forwarded_port("Forwarding from 127.0.0.1:54321 -> 8080"),
            Some(54321)
        );
        assert_eq!(forwarded_port("Forwarding from [::1]:54321 -> 8080"), None);
        assert_eq!(forwarded_port("Handling connection for 54321"), None);
    }

    #[test]
    fn responses_split_into_status_headers_and_body() {
        let raw = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nSet-Cookie: mu_lb=0a1b2c; Path=/\r\nVary: Accept-Encoding\r\n\r\n<!doctype html>\n<p>\r\n\r\nx</p>";
        let response = Response::parse(raw).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(
            response.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(response.header("X-Missing"), None);
        assert_eq!(response.cookie(LB_COOKIE).as_deref(), Some("0a1b2c"));
        assert_eq!(response.body, "<!doctype html>\n<p>\r\n\r\nx</p>");
        // Another cookie, a cookie whose name merely starts the same, and none at all.
        let other = Response::parse(
            "HTTP/1.1 401 Unauthorized\r\nset-cookie: __Host-session=x; Secure\r\nSet-Cookie: mu_lb_old=y\r\n\r\n",
        )
        .unwrap();
        assert_eq!(other.status, 401);
        assert_eq!(other.cookie(LB_COOKIE), None);
        assert_eq!(other.body, "");
        assert_eq!(other.json(), Value::Null);
        let problem = Response::parse(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/problem+json\r\n\r\n{\"code\":\"bootstrap-invalid\"}",
        )
        .unwrap();
        assert_eq!(problem.json()["code"], "bootstrap-invalid");
        assert_eq!(response.json(), Value::String(response.body.clone()));
        assert!(Response::parse("not http").is_err());
        assert!(Response::parse("HTTP/1.1 abc\r\n\r\n").is_err());
    }

    #[test]
    fn readiness_ignores_pods_being_deleted() {
        let ready = json!({"metadata": {}, "status": {"conditions": [{"type": "Ready", "status": "True"}]}});
        assert!(is_ready(&ready));
        let leaving = json!({"metadata": {"deletionTimestamp": "2026-12-06T00:00:00Z"}, "status": {"conditions": [{"type": "Ready", "status": "True"}]}});
        assert!(!is_ready(&leaving));
        let starting = json!({"metadata": {}, "status": {"conditions": [{"type": "Ready", "status": "False"}]}});
        assert!(!is_ready(&starting));
    }

    #[test]
    fn alive_members_count_this_node_and_alive_peers() {
        let view = json!({"peers": [
            {"name": "meshuptime-1", "liveness": "alive"},
            {"name": "meshuptime-2", "liveness": "down"},
            {"name": "meshuptime-3", "liveness": "suspect"},
        ]});
        assert_eq!(
            alive_members(&view, "meshuptime-0"),
            ["meshuptime-1", "meshuptime-0"]
        );
        let listed = json!({"peers": [
            {"name": "meshuptime-0", "liveness": "self"},
            {"name": "meshuptime-1", "liveness": "alive"},
        ]});
        assert_eq!(
            alive_members(&listed, "meshuptime-0"),
            ["meshuptime-0", "meshuptime-1"]
        );
        assert_eq!(alive_members(&json!({}), "meshuptime-0"), ["meshuptime-0"]);
    }

    #[test]
    fn the_metallb_pool_is_the_top_of_the_k3d_network() {
        let (first, last) = lb_pool("172.18.0.0/16").unwrap();
        assert_eq!(
            (first.to_string(), last.to_string()),
            ("172.18.255.200".into(), "172.18.255.250".into())
        );
        let (first, last) = lb_pool("192.168.97.0/24").unwrap();
        assert_eq!(
            (first.to_string(), last.to_string()),
            ("192.168.97.200".into(), "192.168.97.250".into())
        );
        // Host bits in the network address do not matter.
        assert_eq!(
            lb_pool("10.89.3.7/20").unwrap().0.to_string(),
            "10.89.15.200"
        );
        for bad in ["172.18.0.0/25", "172.18.0.0", "fd00::/64", "172.18.0.0/x"] {
            assert!(lb_pool(bad).is_err(), "{bad}");
        }
        assert_eq!(
            pool_addresses("172.18.255.200".parse().unwrap(), 3),
            ["172.18.255.200", "172.18.255.201", "172.18.255.202"]
        );
    }

    #[test]
    fn manifest_images_are_pinned_by_digest() {
        let manifest =
            "spec:\n  containers:\n  - image: quay.io/x/a:v1\n  - image: quay.io/x/b:v1\n";
        let images = [
            ("quay.io/x/a:v1", "sha256:aa"),
            ("quay.io/x/b:v1", "sha256:bb"),
        ];
        let pinned = pin_images(manifest, &images).unwrap();
        assert!(
            pinned.contains("image: quay.io/x/a:v1@sha256:aa\n"),
            "{pinned}"
        );
        assert!(
            pinned.contains("image: quay.io/x/b:v1@sha256:bb\n"),
            "{pinned}"
        );
        // A pinned image the manifest does not name, or names twice, is refused...
        assert!(pin_images(manifest, &[("quay.io/x/c:v1", "sha256:cc")]).is_err());
        let twice = format!("{manifest}  - image: quay.io/x/a:v1\n");
        assert!(pin_images(&twice, &images).is_err());
        // ...and so is an image left unpinned.
        assert!(pin_images(manifest, &images[..1]).is_err());
        assert_eq!(METALLB_IMAGES.len(), 2);
        for (image, digest) in METALLB_IMAGES {
            assert!(image.ends_with(&format!(":{METALLB_VERSION}")), "{image}");
            assert!(
                digest.starts_with("sha256:") && digest.len() == 7 + 64,
                "{digest}"
            );
        }
        assert_eq!(METALLB_MANIFEST_SHA256.len(), 64);
    }

    #[test]
    fn joined_via_names_the_sponsor_or_the_package() {
        let id = "0193a5b2-7c1d-7e2f-8a9b-0c1d2e3f4a5b";
        let sponsor = format!(
            r#"{{"fields":{{"message":"not a member yet"}}}}
{{"fields":{{"message":"joined mesh {id} as node {id} (lb-meshuptime-1) via 172.18.255.200:8791"}}}}"#
        );
        assert_eq!(joined_via(&sponsor).as_deref(), Some("172.18.255.200:8791"));
        let package = format!(
            "joined mesh {id} as node {id} (join-meshuptime-0) via /run/secrets/meshuptime/package/package\n"
        );
        assert_eq!(
            joined_via(&package).as_deref(),
            Some("/run/secrets/meshuptime/package/package")
        );
        assert_eq!(joined_via(&format!("initialized mesh {id}")), None);
        assert_eq!(joined_via(&format!("joined mesh {id} via ")), None);
    }

    #[test]
    fn revoking_the_bootstrap_token_is_the_last_scenario() {
        // Every API check presents the bootstrap token, so the scenario that revokes it must
        // come after all of them.
        let names: Vec<&str> = SCENARIOS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.last(), Some(&"first_admin_via_setup_then_revoke"));
        let unique: BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len());
    }

    #[test]
    fn releases_are_named_like_the_chart_names_them() {
        // The chart's fullname: the release name if it contains the chart's, else
        // <release>-meshuptime.
        for release in [MAIN, LB, JOIN] {
            let expected = if release.name.contains("meshuptime") {
                release.name.to_string()
            } else {
                format!("{}-meshuptime", release.name)
            };
            assert_eq!(release.fullname, expected);
        }
        assert_eq!(LB.pod(2), "lb-meshuptime-2");
        assert_eq!(
            JOIN.selector(),
            "app.kubernetes.io/instance=join,app.kubernetes.io/component=mesh"
        );
        let namespaces: BTreeSet<&str> = [MAIN, LB, JOIN].iter().map(|r| r.namespace).collect();
        assert_eq!(namespaces.len(), 3);
    }

    #[test]
    fn the_e2e_values_name_the_secrets_the_harness_creates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let values = std::fs::read_to_string(root.join(VALUES)).unwrap();
        for secret in [
            AUTHORITY_SECRET,
            JOIN_SECRET,
            BOOTSTRAP_SECRET,
            WEB_COOKIE_SECRET,
        ] {
            assert!(
                values.contains(&format!("existingSecret: {secret}\n")),
                "{secret}"
            );
        }
        // Both images are imported into the cluster, never pulled.
        assert_eq!(values.matches("pullPolicy: Never\n").count(), 2);
        assert!(values.contains(&format!("    key: {WEB_COOKIE_KEY}\n")));
        // The console is switched on by scenario 12, not by the values every release installs.
        assert!(!values.contains("enabled: true"));
        // Passkeys are configured, so the link first-run setup issues can start a ceremony
        // (scenario 14).
        assert!(values.contains("    rpId: localhost\n"));
        assert!(
            K3S_IMAGE.contains("@sha256:")
                && K3S_IMAGE.len() == "rancher/k3s:v1.35.5-k3s1@sha256:".len() + 64
        );
    }
}
