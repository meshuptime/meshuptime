//! `meshuptime-bench`: measures an orchestrated three-node mesh of real processes on this
//! machine (each node a `meshuptime serve` supervising its post-quantum Corrosion agent).
//!
//! ```sh
//! cargo xtask corrosion build-patched
//! cargo build --release -p meshuptime-server
//! cargo run --release -p meshuptime-bench -- all --label 2026-12-06-native-macos
//! ```
//!
//! Results go to `benchmarks/results/<label>/` (`results.json`, `SUMMARY.md`). Methodology:
//! `benchmarks/README.md`.

mod docker;
mod footprint;
mod probes;
mod raw;
mod report;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use report::{Environment, ReplicationRun, ResourceSample, Results, SoakSample, WriteRun, latency};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TOKEN: &str = "benchmark-bootstrap-token-0123456789abcdef0123456789";

#[derive(Parser)]
#[command(name = "meshuptime-bench")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Transactions and replication through Corrosion's own API, with no meshuptime server.
    Corrosion {
        #[arg(long)]
        label: String,
    },
    /// Completed HTTP checks and simultaneous requests against an isolated loopback fixture.
    Probes {
        #[arg(long)]
        label: String,
        #[arg(long)]
        meshuptime: Option<PathBuf>,
    },
    /// Heartbeat-only three-node mesh: database, memory and replication bookkeeping every 30 seconds.
    Soak {
        #[arg(long)]
        label: String,
        #[arg(long, conflicts_with = "meshuptime", requires = "subnet_octet")]
        docker_image: Option<String>,
        #[arg(long, requires = "docker_image", value_parser = clap::value_parser!(u8).range(1..=254))]
        subnet_octet: Option<u8>,
        /// The native server binary (default: target/release/meshuptime).
        #[arg(long)]
        meshuptime: Option<PathBuf>,
        #[arg(long, default_value_t = 1800)]
        seconds: u64,
    },
    /// Measure a one-node installation, then 0, 1,000 and 10,000 monitors on a three-node mesh.
    Footprint {
        #[arg(long)]
        label: String,
        #[arg(long)]
        docker_image: String,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=253))]
        subnet_octet: u8,
        /// Only measure the single-node installation, empty and with exactly 1,000 monitors.
        #[arg(long)]
        single_node_only: bool,
    },
    /// B1–B4 on fresh meshes; writes benchmarks/results/<label>/.
    All {
        #[arg(long)]
        label: String,
        /// The heartbeat soak's length. Zero runs B1–B3 only.
        #[arg(long, default_value_t = 300)]
        soak_seconds: u64,
        /// The meshuptime binary (default: target/release/meshuptime).
        #[arg(long)]
        meshuptime: Option<PathBuf>,
        /// Run each node and its agent in their own container using this local node image.
        #[arg(long, conflicts_with = "meshuptime")]
        docker_image: Option<String>,
        /// First of two free 10.88.N.0/24 subnets for the Docker meshes.
        #[arg(long, default_value_t = 193, value_parser = clap::value_parser!(u8).range(1..=253))]
        subnet_octet: u8,
    },
}

fn free_tcp() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_or(0, |a| a.port())
}

fn free_udp() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .and_then(|s| s.local_addr())
        .map_or(0, |a| a.port())
}

struct Node {
    name: String,
    bin: PathBuf,
    dir: tempfile::TempDir,
    api: u16,
    metrics: u16,
    corrosion_api: u16,
    child: Option<Child>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Node {
    fn new(bin: &Path, name: &str, heartbeat_ms: u64) -> Result<Node> {
        Self::with_probes(bin, name, heartbeat_ms, false)
    }

    fn with_probes(bin: &Path, name: &str, heartbeat_ms: u64, probes: bool) -> Result<Node> {
        let dir = tempfile::tempdir()?;
        let api = free_tcp();
        let metrics = free_tcp();
        let corrosion_api = free_tcp();
        std::fs::write(dir.path().join("bootstrap.token"), TOKEN)?;
        let root = meshuptime_testkit::repo_root();
        let corrosion = meshuptime_testkit::CorrosionBinary::locate_patched()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let config = format!(
            r#"[node]
name = "{name}"
region = "local"
data_dir = "{data}"

[http]
listen = "127.0.0.1:{api}"

[metrics]
listen = "127.0.0.1:{metrics}"

[auth]
bootstrap_token_file = "{token}"

[monitoring]
enabled = {probes}
{probe_settings}

[mesh]
mode = "mesh"
heartbeat_interval_ms = {heartbeat_ms}
warmup_timeout_ms = 10000

[orchestration]
corrosion_bin = "{bin}"
schema_dir = "{schema}"
peer_listen = "127.0.0.1:{peer}"
enroll_listen = "127.0.0.1:{enroll}"
gossip_listen = "127.0.0.1:{gossip}"
corrosion_api = "127.0.0.1:{capi}"
advertise_host = "127.0.0.1"
"#,
            data = dir.path().join("data").display(),
            probe_settings = if probes {
                "allow_targets = [\"127.0.0.1/32\"]\nmax_concurrent_checks = 16\nper_target_concurrency = 8"
            } else {
                ""
            },
            token = dir.path().join("bootstrap.token").display(),
            bin = corrosion.path().display(),
            schema = root.join("schemas/corrosion").display(),
            peer = free_tcp(),
            enroll = free_tcp(),
            gossip = free_udp(),
            capi = corrosion_api,
        );
        std::fs::write(dir.path().join("meshuptime.toml"), config)?;
        Ok(Node {
            name: name.into(),
            bin: bin.to_path_buf(),
            dir,
            api,
            metrics,
            corrosion_api,
            child: None,
        })
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("meshuptime.toml")
    }

    fn cli(&self, args: &[&str]) -> Result<String> {
        let out = Command::new(&self.bin)
            .args(args)
            .arg("--config")
            .arg(self.config())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()?;
        if !out.status.success() {
            bail!(
                "{} {args:?}: {}{}",
                self.name,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn start(&mut self) -> Result<()> {
        let log = std::fs::File::create(self.dir.path().join("serve.log"))?;
        self.child = Some(
            Command::new(&self.bin)
                .args(["serve", "--config"])
                .arg(self.config())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("RUST_LOG", "warn")
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()?,
        );
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status();
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.api)
    }

    async fn ready(&self, http: &reqwest::Client) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(180);
        while Instant::now() < deadline {
            if http
                .get(format!("{}/readyz", self.base()))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        bail!("{} did not become ready", self.name)
    }

    fn app_pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    fn agent_pid(&self) -> Option<u32> {
        let text =
            std::fs::read_to_string(self.dir.path().join("data/corrosion/corrosion.pid")).ok()?;
        serde_json::from_str::<Value>(&text).ok()?["pid"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
    }

    fn db_sizes(&self) -> (u64, u64) {
        let db = self.dir.path().join("data/corrosion/db/state.db");
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
        (size(&db), size(&db.with_file_name("state.db-wal")))
    }

    fn resources(&self, phase: &str) -> ResourceSample {
        let (app_rss, app_cpu) = self.app_pid().map_or((0, 0.0), ps);
        let (agent_rss, agent_cpu) = self.agent_pid().map_or((0, 0.0), ps);
        let (db, wal) = self.db_sizes();
        ResourceSample {
            phase: phase.into(),
            node: self.name.clone(),
            app_rss_kib: app_rss,
            agent_rss_kib: agent_rss,
            app_cpu_percent: app_cpu,
            agent_cpu_percent: agent_cpu,
            db_bytes: db,
            wal_bytes: wal,
        }
    }
}

/// RSS (KiB) and CPU (%) of a process.
fn ps(pid: u32) -> (u64, f64) {
    let out = Command::new("ps")
        .args(["-o", "rss=,%cpu=", "-p", &pid.to_string()])
        .output();
    let text = out
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let mut fields = text.split_whitespace();
    let rss = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let cpu = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    (rss, cpu)
}

fn monitor(name: &str) -> Value {
    json!({
        "name": name,
        "interval_seconds": 60,
        "timeout_ms": 5000,
        "check": {"type": "http", "url": "https://example.com/health"}
    })
}

#[derive(Debug)]
struct CreateFailure {
    reason: String,
    timeout: bool,
    ambiguous: bool,
}

impl std::fmt::Display for CreateFailure {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.write_str(&self.reason)
    }
}

/// Creates a monitor on `node`; the id and how long the acknowledgement took.
async fn create(
    http: &reqwest::Client,
    base: &str,
    name: &str,
) -> Result<(String, Duration), CreateFailure> {
    let started = Instant::now();
    let response = http
        .post(format!("{base}/api/v1/monitors"))
        .json(&monitor(name))
        .send()
        .await
        .map_err(|e| CreateFailure {
            timeout: e.is_timeout(),
            ambiguous: !e.is_connect() && !e.is_builder(),
            reason: e.to_string(),
        })?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|e| CreateFailure {
        timeout: e.is_timeout(),
        ambiguous: status.is_server_error(),
        reason: format!("{status}: {e}"),
    })?;
    if status != 201 {
        return Err(CreateFailure {
            timeout: false,
            ambiguous: body["code"] == "write-outcome-unknown",
            reason: format!("status {status}: {}", body["code"]),
        });
    }
    let id = body["id"].as_str().ok_or_else(|| CreateFailure {
        timeout: false,
        ambiguous: false,
        reason: "201 response missing monitor id".into(),
    })?;
    Ok((id.to_owned(), started.elapsed()))
}

/// How long after `since` the monitor became readable on `base` (5 ms polling).
async fn seen(http: &reqwest::Client, base: &str, id: &str, since: Instant) -> Option<Duration> {
    let deadline = since + Duration::from_secs(30);
    while Instant::now() < deadline {
        let found = http
            .get(format!("{base}/api/v1/monitors/{id}"))
            .send()
            .await
            .is_ok_and(|r| r.status() == 200);
        if found {
            return Some(since.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    None
}

async fn mesh(bin: &Path, http: &reqwest::Client, heartbeat_ms: u64) -> Result<Vec<Node>> {
    let mut a = Node::new(bin, "a", heartbeat_ms)?;
    a.cli(&["init"])?;
    a.start()?;
    a.ready(http).await?;
    let mut nodes = vec![a];
    for name in ["b", "c"] {
        let mut node = Node::new(bin, name, heartbeat_ms)?;
        let package = node.dir.path().join("enrollment.package");
        nodes[0].cli(&[
            "node",
            "enroll",
            "--name",
            name,
            "--out",
            &package.display().to_string(),
        ])?;
        node.cli(&["join", "--package", &package.display().to_string()])?;
        node.start()?;
        node.ready(http).await?;
        nodes.push(node);
    }
    Ok(nodes)
}

async fn b1(http: &reqwest::Client, bases: &[String]) -> Result<Vec<ReplicationRun>> {
    let mut runs = Vec::new();
    for (rate, count) in [(1u32, 30usize), (10, 100), (50, 200)] {
        let interval = Duration::from_secs_f64(1.0 / f64::from(rate));
        let mut pending = Vec::new();
        for i in 0..count {
            let tick = Instant::now();
            let (id, _) = create(http, &bases[0], &format!("b1-{rate}-{i}"))
                .await
                .map_err(anyhow::Error::msg)?;
            let acked = Instant::now();
            let (http, b, c) = (http.clone(), bases[1].clone(), bases[2].clone());
            pending.push(tokio::spawn(async move {
                let (to_b, to_c) =
                    tokio::join!(seen(&http, &b, &id, acked), seen(&http, &c, &id, acked));
                (to_b, to_c)
            }));
            if let Some(rest) = interval.checked_sub(tick.elapsed()) {
                tokio::time::sleep(rest).await;
            }
        }
        let (mut to_b, mut to_c, mut not_seen) = (Vec::new(), Vec::new(), 0);
        for task in pending {
            match task.await? {
                (Some(b), Some(c)) => {
                    to_b.push(b);
                    to_c.push(c);
                }
                _ => not_seen += 1,
            }
        }
        runs.push(ReplicationRun {
            rate_per_s: rate,
            writes: count,
            to_b: latency(&to_b),
            to_c: latency(&to_c),
            not_seen,
        });
        eprintln!("B1 {rate}/s done");
    }
    Ok(runs)
}

async fn b2(http: &reqwest::Client, base: &str) -> Result<Vec<WriteRun>> {
    let mut runs = Vec::new();
    for concurrency in [1usize, 8, 32] {
        let start = Instant::now();
        let stop = start + Duration::from_secs(15);
        let results = Arc::new(tokio::sync::Mutex::new((
            Vec::new(),
            0usize,
            0usize,
            0usize,
        )));
        let workers: Vec<_> = (0..concurrency)
            .map(|w| {
                let (http, base, results) = (http.clone(), base.to_string(), results.clone());
                tokio::spawn(async move {
                    let mut i = 0;
                    while Instant::now() < stop {
                        let outcome =
                            create(&http, &base, &format!("b2-{concurrency}-{w}-{i}")).await;
                        let mut r = results.lock().await;
                        match outcome {
                            Ok((_, took)) => r.0.push(took),
                            Err(e) => {
                                r.1 += usize::from(!e.timeout);
                                r.2 += usize::from(e.timeout);
                                r.3 += usize::from(e.ambiguous);
                            }
                        }
                        i += 1;
                    }
                })
            })
            .collect();
        for w in workers {
            w.await?;
        }
        let seconds = start.elapsed().as_secs_f64();
        let (ok, errors, timeouts, ambiguous) = {
            let r = results.lock().await;
            (r.0.clone(), r.1, r.2, r.3)
        };
        runs.push(WriteRun {
            concurrency,
            seconds,
            ok: ok.len(),
            errors,
            timeouts,
            ambiguous,
            per_second: ok.len() as f64 / seconds,
            latency: latency(&ok),
        });
        eprintln!("B2 concurrency {concurrency} done");
    }
    Ok(runs)
}

fn sha256_file(path: &Path) -> String {
    std::fs::read(path).map_or_else(|_| "unreadable".into(), |b| hex::encode(Sha256::digest(&b)))
}

fn sh(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

#[tokio::main]
async fn main() -> Result<()> {
    let root = meshuptime_testkit::repo_root();
    let (label, soak_seconds, meshuptime, docker_image, subnet_octet) = match Cli::parse().command {
        Cmd::Footprint {
            label,
            docker_image,
            subnet_octet,
            single_node_only,
        } => {
            return footprint::run(&root, &label, &docker_image, subnet_octet, single_node_only)
                .await;
        }
        Cmd::Corrosion { label } => return raw::run(&root, &label).await,
        Cmd::Probes { label, meshuptime } => return probes::run(&root, &label, meshuptime).await,
        Cmd::Soak {
            label,
            docker_image,
            subnet_octet,
            meshuptime,
            seconds,
        } => {
            let (environment, samples) = if let Some(image) = docker_image {
                let mesh = docker::DockerMesh::new(
                    &root,
                    &image,
                    subnet_octet.context("Docker needs a subnet")?,
                    SOAK_HEARTBEAT_MS,
                )?;
                mesh.client().await?;
                (
                    mesh.environment(&image)?,
                    docker_soak(seconds, &mesh).await?,
                )
            } else {
                let bin = meshuptime.unwrap_or_else(|| root.join("target/release/meshuptime"));
                let nodes = mesh(&bin, &client(TOKEN)?, SOAK_HEARTBEAT_MS).await?;
                (
                    native_environment(&bin)?,
                    native_soak(seconds, &nodes[0]).await?,
                )
            };
            return save_measurement(
                &root,
                &label,
                "heartbeat.json",
                &json!({
                    "environment": environment, "heartbeat_ms": SOAK_HEARTBEAT_MS, "samples": samples
                }),
            );
        }
        Cmd::All {
            label,
            soak_seconds,
            meshuptime,
            docker_image,
            subnet_octet,
        } => (label, soak_seconds, meshuptime, docker_image, subnet_octet),
    };
    let (environment, workload, soak) = if let Some(image) = docker_image {
        let main = docker::DockerMesh::new(&root, &image, subnet_octet, 5_000)?;
        let http = main.client().await?;
        let environment = main.environment(&image)?;
        let workload = load(&http, &main.bases, |phase| main.samples(phase)).await?;
        drop(main);
        let soak = if soak_seconds > 0 {
            let fresh =
                docker::DockerMesh::new(&root, &image, subnet_octet + 1, SOAK_HEARTBEAT_MS)?;
            fresh.client().await?;
            docker_soak(soak_seconds, &fresh).await?
        } else {
            Vec::new()
        };
        (environment, workload, soak)
    } else {
        native(&root, meshuptime, soak_seconds).await?
    };
    let (replication, writes, resources) = workload;
    let results = Results {
        label: label.clone(),
        environment,
        replication,
        writes,
        resources,
        soak,
        soak_heartbeat_ms: SOAK_HEARTBEAT_MS,
    };
    let out = root.join("benchmarks/results").join(&label);
    std::fs::create_dir_all(&out)?;
    std::fs::write(
        out.join("results.json"),
        serde_json::to_string_pretty(&results)?,
    )?;
    std::fs::write(out.join("SUMMARY.md"), report::summary(&results))
        .with_context(|| format!("writing {}", out.display()))?;
    println!("{}", out.join("SUMMARY.md").display());
    Ok(())
}

fn native_host() -> serde_json::Value {
    if cfg!(target_os = "macos") {
        json!({"model":sh("sysctl",&["-n","hw.model"]), "cpus":sh("sysctl",&["-n","hw.ncpu"]),
            "memory_bytes":sh("sysctl",&["-n","hw.memsize"]), "os":sh("sw_vers",&["-productVersion"]),
            "arch":std::env::consts::ARCH,"rustc":sh("rustc",&["--version"])})
    } else {
        json!({"os":sh("uname",&["-sr"]), "arch":std::env::consts::ARCH, "cpus":sh("getconf",&["_NPROCESSORS_ONLN"]),
            "memory":std::fs::read_to_string("/proc/meminfo").ok().and_then(|s|s.lines().next().map(str::to_owned)),
            "rustc": sh("rustc",&["--version"])})
    }
}

fn save_measurement(root: &Path, label: &str, file: &str, data: &Value) -> Result<()> {
    use std::io::Write;
    anyhow::ensure!(
        Path::new(label).components().count() == 1
            && matches!(
                Path::new(label).components().next(),
                Some(std::path::Component::Normal(_))
            ),
        "label must be a directory name"
    );
    let out = root.join("benchmarks/results").join(label);
    std::fs::create_dir_all(&out)?;
    let path = out.join(file);
    let mut dest = std::fs::File::create_new(&path).with_context(|| {
        format!(
            "creating {} (use a new label for a new run)",
            path.display()
        )
    })?;
    writeln!(dest, "{}", serde_json::to_string_pretty(data)?)?;
    println!("{}", path.display());
    Ok(())
}

const SOAK_HEARTBEAT_MS: u64 = 100;
type Workload = (Vec<ReplicationRun>, Vec<WriteRun>, Vec<ResourceSample>);

fn client(token: &str) -> Result<reqwest::Client> {
    use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
    let mut headers = HeaderMap::new();
    let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))?;
    bearer.set_sensitive(true);
    headers.insert(AUTHORIZATION, bearer);
    Ok(reqwest::Client::builder()
        .default_headers(headers)
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()?)
}

async fn native(
    root: &Path,
    meshuptime: Option<PathBuf>,
    soak_seconds: u64,
) -> Result<(Environment, Workload, Vec<SoakSample>)> {
    let bin = meshuptime.unwrap_or_else(|| root.join("target/release/meshuptime"));
    if !bin.exists() {
        bail!(
            "{} not found: run `cargo build --release -p meshuptime-server`",
            bin.display()
        );
    }
    let http = client(TOKEN)?;
    let environment = native_environment(&bin)?;

    let nodes = mesh(&bin, &http, 5_000).await?;
    let bases: Vec<_> = nodes.iter().map(Node::base).collect();
    let workload = load(&http, &bases, |phase| {
        Ok(nodes.iter().map(|n| n.resources(phase)).collect())
    })
    .await?;
    drop(nodes);
    let soak = if soak_seconds > 0 {
        let fresh = mesh(&bin, &http, SOAK_HEARTBEAT_MS).await?;
        native_soak(soak_seconds, &fresh[0]).await?
    } else {
        Vec::new()
    };
    Ok((environment, workload, soak))
}

fn native_environment(bin: &Path) -> Result<Environment> {
    let corrosion = meshuptime_testkit::CorrosionBinary::locate_patched()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let host = native_host();
    let field = |key: &str| host[key].as_str().unwrap_or("unknown").to_string();
    let memory_bytes = host["memory_bytes"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            host["memory"]
                .as_str()?
                .split_whitespace()
                .nth(1)?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
                .map(|n| n.to_string())
        });
    Ok(Environment {
        host: format!("{} ({})", host["model"].as_str().unwrap_or("native"), field("arch")),
        cpus: field("cpus"),
        memory_bytes: memory_bytes.context("could not measure host memory")?,
        os: field("os"),
        rustc: field("rustc"),
        meshuptime_sha256: sha256_file(bin),
        corrosion_sha256: sha256_file(corrosion.path()),
        notes: "Three native processes on one machine over loopback, each with its own PQ Corrosion agent. Probes disabled.".into(),
    })
}

async fn load(
    http: &reqwest::Client,
    bases: &[String],
    sample: impl Fn(&str) -> Result<Vec<ResourceSample>>,
) -> Result<Workload> {
    let mut resources = sample("idle, empty")?;
    // Keep generating requests on a separate Tokio task while Docker samples each process.
    let (h, endpoints) = (http.clone(), bases.to_vec());
    let running = tokio::spawn(async move { b1(&h, &endpoints).await });
    tokio::time::sleep(Duration::from_secs(5)).await;
    resources.extend(tokio::task::block_in_place(|| {
        sample("during B1, 1 write/s")
    })?);
    let replication = running.await??;
    let (h, a) = (http.clone(), bases[0].clone());
    let running = tokio::spawn(async move { b2(&h, &a).await });
    tokio::time::sleep(Duration::from_secs(5)).await;
    resources.extend(tokio::task::block_in_place(|| {
        sample("during B2, 1 writer")
    })?);
    let writes = running.await??;
    resources.extend(sample("after B1 and B2")?);
    // Seed to roughly a thousand more monitors, then let the mesh settle.
    let base = &bases[0];
    let seeds: Vec<_> = (0..8)
        .map(|w| {
            let (http, base) = (http.clone(), base.clone());
            tokio::spawn(async move {
                for i in 0..125 {
                    create(&http, &base, &format!("seed-{w}-{i}"))
                        .await
                        .map_err(anyhow::Error::msg)?;
                }
                anyhow::Ok(())
            })
        })
        .collect();
    for s in seeds {
        s.await??;
    }
    tokio::time::sleep(Duration::from_secs(15)).await;
    resources.extend(sample("idle, after 1000 more monitors")?);
    Ok((replication, writes, resources))
}

async fn docker_soak(seconds: u64, mesh: &docker::DockerMesh) -> Result<Vec<SoakSample>> {
    soak(seconds, async || {
        Ok((mesh.sample('a', "soak")?, mesh.bookkeeping()?))
    })
    .await
}

async fn native_soak(seconds: u64, node: &Node) -> Result<Vec<SoakSample>> {
    let token = std::fs::read_to_string(node.dir.path().join("data/corrosion/api.token"))?;
    let http = client(token.trim())?;
    let url = format!("http://127.0.0.1:{}/v1/queries", node.corrosion_api);
    soak(seconds, async || {
        let response = http
            .post(&url)
            .json(&json!({"query": report::Bookkeeping::QUERY}))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok((
            node.resources("soak"),
            report::Bookkeeping::parse(&response)?,
        ))
    })
    .await
}

async fn soak(
    seconds: u64,
    mut sample: impl AsyncFnMut() -> Result<(ResourceSample, report::Bookkeeping)>,
) -> Result<Vec<SoakSample>> {
    let started = Instant::now();
    let mut soak = Vec::new();
    loop {
        let elapsed = started.elapsed().as_secs();
        let (sample, bookkeeping) = sample().await?;
        let observation = SoakSample {
            elapsed_s: elapsed,
            db_bytes: sample.db_bytes,
            wal_bytes: sample.wal_bytes,
            app_rss_kib: sample.app_rss_kib,
            agent_rss_kib: sample.agent_rss_kib,
            bookkeeping,
        };
        eprintln!("B4 {}", serde_json::to_string(&observation)?);
        soak.push(observation);
        if elapsed >= seconds {
            break;
        }
        tokio::time::sleep(Duration::from_secs(30.min(seconds - elapsed))).await;
    }
    Ok(soak)
}
