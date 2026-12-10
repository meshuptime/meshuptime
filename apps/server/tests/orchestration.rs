#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Unified mesh orchestration end to end, natively: real `meshuptime` processes, each managing
//! its own post-quantum Corrosion agent, over real loopback sockets
//! (`cargo xtask corrosion build-patched` first).
//!
//! The operator experience under test is the spec's: `meshuptime init` once, then
//! `meshuptime node enroll` on a member and `meshuptime join` on each new node.

use serde_json::{Value, json};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const BOOTSTRAP_TOKEN: &str = "orchestration-test-bootstrap-token-0123456789abcdef";

/// Ports for test nodes come from a fixed range below every OS's ephemeral range (Linux
/// starts at 32768, macOS at 49152): a port taken by binding `:0` and released could be
/// handed to an outgoing connection before the node binds it ("Address already in use").
/// A per-process counter (starting at an offset derived from the process id) never hands out
/// the same port twice in one run, and each candidate must be bindable for TCP and UDP.
fn reserve_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    const LOW: u32 = 20_000;
    const SPAN: u32 = 12_000;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let offset = std::process::id().wrapping_mul(2_654_435_761) % SPAN;
    for _ in 0..SPAN {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let port = u16::try_from(LOW + (offset + n) % SPAN).unwrap();
        let tcp = TcpListener::bind(("127.0.0.1", port)).is_ok();
        let udp = UdpSocket::bind(("127.0.0.1", port)).is_ok();
        if tcp && udp {
            return port;
        }
    }
    panic!("no free test port in {LOW}..{}", LOW + SPAN);
}

fn free_tcp() -> u16 {
    reserve_port()
}

fn free_udp() -> u16 {
    reserve_port()
}

fn repo() -> PathBuf {
    meshuptime_testkit::repo_root()
}

fn patched_corrosion() -> PathBuf {
    meshuptime_testkit::CorrosionBinary::locate_patched()
        .unwrap()
        .path()
        .to_path_buf()
}

#[derive(Clone, Copy, Debug)]
struct Ports {
    api: u16,
    public: u16,
    metrics: u16,
    peer: u16,
    enroll: u16,
    gossip: u16,
    corrosion_api: u16,
}

impl Ports {
    fn fresh() -> Ports {
        Ports {
            api: free_tcp(),
            public: free_tcp(),
            metrics: free_tcp(),
            peer: free_tcp(),
            enroll: free_tcp(),
            gossip: free_udp(),
            corrosion_api: free_tcp(),
        }
    }
}

/// One node: its directory, configuration and `meshuptime serve` process.
struct Node {
    name: String,
    dir: tempfile::TempDir,
    ports: Ports,
    cert_validity_ms: u64,
    renew_at_percent: u8,
    /// The monitoring engine runs only in the tests about it.
    monitoring: bool,
    public: bool,
    /// Appended to the generated configuration, under `[orchestration]`: plain keys first,
    /// then any sub-table such as `[orchestration.auto_join]`.
    extra_orchestration: String,
    /// `auth.bootstrap_token_file` names `bootstrap.token` (holding [`BOOTSTRAP_TOKEN`]);
    /// without it, the mesh's founder generates a token and logs it.
    bootstrap_file: bool,
    serve: Option<Child>,
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(mut child) = self.serve.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // The managed agent may outlive a killed server (that is the point of adoption).
        if let Ok(text) = std::fs::read_to_string(self.data().join("corrosion/corrosion.pid"))
            && let Ok(pid) = serde_json::from_str::<Value>(&text)
            && let Some(pid) = pid["pid"].as_u64()
        {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl Node {
    fn new(name: &str) -> Node {
        Node::with_validity(name, 30 * 24 * 3600 * 1000, 66)
    }

    /// A node that runs the monitoring engine (loopback targets allowed) and confirms and
    /// resolves incidents within seconds.
    fn with_monitoring(name: &str) -> Node {
        let mut node = Node::new(name);
        node.monitoring = true;
        node.write_config();
        node
    }

    fn with_status_pages(name: &str) -> Node {
        let mut node = Node::with_monitoring(name);
        node.public = name != "a";
        node.write_config();
        node
    }

    fn with_validity(name: &str, cert_validity_ms: u64, renew_at_percent: u8) -> Node {
        let node = Node {
            name: name.into(),
            dir: tempfile::tempdir().unwrap(),
            ports: Ports::fresh(),
            cert_validity_ms,
            renew_at_percent,
            monitoring: false,
            public: false,
            extra_orchestration: String::new(),
            bootstrap_file: true,
            serve: None,
        };
        std::fs::write(node.bootstrap_token_file(), BOOTSTRAP_TOKEN).unwrap();
        node.write_config();
        node
    }

    /// A node configured with no `auth.bootstrap_token_file`.
    fn without_bootstrap_file(name: &str) -> Node {
        let mut node = Node::new(name);
        node.bootstrap_file = false;
        std::fs::remove_file(node.bootstrap_token_file()).unwrap();
        node.write_config();
        node
    }

    fn bootstrap_token_file(&self) -> PathBuf {
        self.dir.path().join("bootstrap.token")
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("meshuptime.toml")
    }

    fn write_config(&self) {
        let p = self.ports;
        let config = format!(
            r#"
[node]
name = "{name}"
region = "local"
data_dir = "{data}"

[http]
listen = "127.0.0.1:{api}"

[status_pages]
enabled = {public}
listen = "127.0.0.1:{public_port}"
hosts = ["pages.test"]

[metrics]
listen = "127.0.0.1:{metrics}"
{auth}
[monitoring]
enabled = {monitoring}
allow_targets = ["127.0.0.0/8"]
assignment_interval_ms = 2000
{incidents}
[mesh]
mode = "mesh"
heartbeat_interval_ms = 1000
warmup_timeout_ms = 5000

[orchestration]
corrosion_bin = "{bin}"
schema_dir = "{schema}"
peer_listen = "127.0.0.1:{peer}"
enroll_listen = "127.0.0.1:{enroll}"
gossip_listen = "127.0.0.1:{gossip}"
corrosion_api = "127.0.0.1:{capi}"
advertise_host = "127.0.0.1"
interval_ms = 1000
isolation_after_ms = 5000
restart_interval_ms = 5000
cert_validity_ms = {validity}
renew_at_percent = {renew}
{extra}"#,
            name = self.name,
            data = self.data().display(),
            api = p.api,
            public = self.public,
            public_port = p.public,
            metrics = p.metrics,
            auth = if self.bootstrap_file {
                format!(
                    "\n[auth]\nbootstrap_token_file = \"{}\"\n",
                    self.bootstrap_token_file().display()
                )
            } else {
                String::new()
            },
            bin = patched_corrosion().display(),
            schema = repo().join("schemas/corrosion").display(),
            peer = p.peer,
            enroll = p.enroll,
            gossip = p.gossip,
            capi = p.corrosion_api,
            validity = self.cert_validity_ms,
            renew = self.renew_at_percent,
            monitoring = self.monitoring,
            // Incidents confirm and resolve within seconds in the tests about monitoring.
            incidents = if self.monitoring {
                "\n[incidents]\nevaluate_ms = 500\nconfirm_secs = 5\nresolve_secs = 5\n"
            } else {
                ""
            },
            extra = self.extra_orchestration,
        );
        std::fs::write(self.config(), config).unwrap();
    }

    fn cli(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .args(args)
            .arg("--config")
            .arg(self.config())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{} {args:?}: {text}", self.name);
        text
    }

    fn cli_fails(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .args(args)
            .arg("--config")
            .arg(self.config())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{} {args:?} succeeded", self.name);
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn start(&mut self) {
        assert!(self.serve.is_none());
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("serve.log"))
            .unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .args(["serve", "--config"])
            .arg(self.config())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", std::env::var("HOME").unwrap_or_default())
            .env("RUST_LOG", "info")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.serve = Some(child);
    }

    /// Rewrites the configuration with `extra` under `[orchestration]`.
    fn set_orchestration(&mut self, extra: String) {
        self.extra_orchestration = extra;
        self.write_config();
    }

    /// Everything `serve` printed, across restarts.
    fn serve_log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("serve.log")).unwrap_or_default()
    }

    /// Everything this node wrote: `serve`'s log and its agent's.
    fn all_logs(&self) -> String {
        let agent = std::fs::read_to_string(self.data().join("corrosion/corrosion.log"))
            .unwrap_or_default();
        format!("{}{agent}", self.serve_log())
    }

    /// The generated bootstrap tokens `serve` logged, across restarts: each JSON line's
    /// `bootstrap_token` and `credential_id` fields.
    fn logged_bootstrap_tokens(&self) -> Vec<(String, String)> {
        self.serve_log()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|line| {
                let fields = &line["fields"];
                Some((
                    fields["bootstrap_token"].as_str()?.to_string(),
                    fields["credential_id"].as_str()?.to_string(),
                ))
            })
            .collect()
    }

    /// Waits for the one bootstrap token this node generates and logs: its plaintext and id.
    async fn generated_bootstrap_token(&self, within: Duration) -> (String, String) {
        let deadline = Instant::now() + within;
        loop {
            let logged = self.logged_bootstrap_tokens();
            if let [one] = logged.as_slice() {
                return one.clone();
            }
            assert!(logged.is_empty(), "logged more than once: {logged:?}");
            assert!(
                Instant::now() < deadline,
                "{} logged no bootstrap token\n{}",
                self.name,
                self.logs()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Runs `serve`, which must exit within `within`: its status and its stderr (its log goes
    /// to `serve.log`).
    fn serve_until_exit(&self, within: Duration) -> (std::process::ExitStatus, String) {
        let stderr = self.dir.path().join("serve.stderr");
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("serve.log"))
            .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .args(["serve", "--config"])
            .arg(self.config())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("RUST_LOG", "info")
            .stdout(log)
            .stderr(std::fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return (status, std::fs::read_to_string(&stderr).unwrap());
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "{} still running after {within:?}\n{}",
                    self.name,
                    self.logs()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// SIGTERM, then wait: the server stops its agent before it exits.
    fn stop(&mut self) {
        if let Some(mut child) = self.serve.take() {
            let _ = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status();
            let deadline = Instant::now() + Duration::from_secs(40);
            while Instant::now() < deadline {
                if child.try_wait().unwrap().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// SIGKILL: the Rust process dies without stopping its agent.
    fn crash(&mut self) {
        if let Some(mut child) = self.serve.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    fn logs(&self) -> String {
        let serve = std::fs::read_to_string(self.dir.path().join("serve.log")).unwrap_or_default();
        let agent = std::fs::read_to_string(self.data().join("corrosion/corrosion.log"))
            .unwrap_or_default();
        let tail = |s: &str| {
            s.lines()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        };
        format!(
            "--- {} serve ---\n{}\n--- {} agent ---\n{}",
            self.name,
            tail(&serve),
            self.name,
            tail(&agent)
        )
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.ports.api)
    }

    async fn ready(&self, within: Duration) {
        let deadline = Instant::now() + within;
        loop {
            let ok = http()
                .get(format!("{}/readyz", self.base()))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ok {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{} not ready\n{}",
                self.name,
                self.logs()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    fn agent_pid(&self) -> Option<u32> {
        let text = std::fs::read_to_string(self.data().join("corrosion/corrosion.pid")).ok()?;
        serde_json::from_str::<Value>(&text).ok()?["pid"]
            .as_u64()
            .map(|p| p as u32)
    }

    fn state(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.data().join("mesh/state.json")).unwrap())
            .unwrap()
    }

    fn enroll(&self, name: &str, out: &Path) {
        self.enroll_as(name, "full", out);
    }

    fn enroll_as(&self, name: &str, role: &str, out: &Path) {
        self.cli(&[
            "node",
            "enroll",
            "--name",
            name,
            "--role",
            role,
            "--out",
            out.to_str().unwrap(),
        ]);
    }

    /// Configure a dedicated API or worker process against a full member's private API.
    fn use_corrosion_of(&self, other: &Node, role: &str) {
        let token =
            meshuptime_orchestrator::corrosion::CorrosionFiles::new(&other.data()).api_token();
        let mut config = std::fs::read_to_string(self.config()).unwrap().replacen(
            "[node]\n",
            &format!("[node]\nroles = [\"{role}\"]\n"),
            1,
        );
        config.push_str(&format!(
            "\n[corrosion]\napi_url = \"http://127.0.0.1:{}\"\nbearer_token_file = \"{}\"\n",
            other.ports.corrosion_api,
            token.display()
        ));
        std::fs::write(self.config(), config).unwrap();
    }

    /// Creates a monitor the way a client should: with an idempotency key, retrying 503s
    /// (storage briefly unavailable, e.g. while the controller restarts the agent after a
    /// node restart) for up to a minute.
    async fn create_monitor(&self, name: &str) -> String {
        let key = format!("{}-{name}", self.name);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let created = http()
                .post(format!("{}/api/v1/monitors", self.base()))
                .bearer_auth(BOOTSTRAP_TOKEN)
                .header("Idempotency-Key", &key)
                .json(&json!({
                    "name": name,
                    "interval_seconds": 60,
                    "timeout_ms": 5000,
                    "check": {"type": "http", "url": "https://example.com/health"}
                }))
                .send()
                .await
                .unwrap();
            let status = created.status();
            let body: Value = created.json().await.unwrap();
            if status == 503 && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
            assert!(
                status == 201 || status == 200,
                "{} create {name}: {status} {body}\n{}",
                self.name,
                self.logs()
            );
            return body["id"].as_str().unwrap().to_string();
        }
    }

    async fn sees(&self, monitor: &str, within: Duration) -> Result<Duration, String> {
        let started = Instant::now();
        let deadline = started + within;
        loop {
            let found = http()
                .get(format!("{}/api/v1/monitors/{monitor}", self.base()))
                .bearer_auth(BOOTSTRAP_TOKEN)
                .send()
                .await
                .is_ok_and(|r| r.status() == 200);
            if found {
                return Ok(started.elapsed());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "{} never saw {monitor}\n{}",
                    self.name,
                    self.logs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

const SLOW: Duration = Duration::from_secs(120);

/// A started mesh: A initialized, B and C joined (C through B, which is not an authority).
async fn three_nodes() -> (Node, Node, Node, tempfile::TempDir) {
    three_nodes_with(Node::new).await
}

async fn three_nodes_with(make: fn(&str) -> Node) -> (Node, Node, Node, tempfile::TempDir) {
    let packages = tempfile::tempdir().unwrap();
    let mut a = make("a");
    let out = a.cli(&["init"]);
    assert!(out.contains("initialized mesh"), "{out}");
    a.start();
    a.ready(SLOW).await;

    let mut b = make("b");
    let b_package = packages.path().join("b.package");
    a.enroll("b", &b_package);
    let out = b.cli(&["join", "--package", b_package.to_str().unwrap()]);
    assert!(out.contains("joined mesh"), "{out}");
    b.start();
    b.ready(SLOW).await;

    // C's package names only B's enrollment endpoint: B relays to the authority (A).
    let mut c = make("c");
    let c_package = packages.path().join("c.package");
    b.enroll("c", &c_package);
    let text = std::fs::read_to_string(&c_package).unwrap();
    let package = meshuptime_orchestrator::package::Package::decode(&text).unwrap();
    assert_eq!(
        package.endpoints[0],
        format!("127.0.0.1:{}", b.ports.enroll)
    );
    c.cli(&["join", "--package", c_package.to_str().unwrap()]);
    c.start();
    c.ready(SLOW).await;
    (a, b, c, packages)
}

#[tokio::test]
async fn init_join_relay_replicate_and_survive_losing_the_bootstrap_node() {
    let (mut a, mut b, mut c, packages) = three_nodes().await;
    let log = b.serve_log();
    assert!(
        log.lines()
            .any(|line| line.contains("relayed an enrollment answer")
                && line.contains(c.state()["node_id"].as_str().unwrap())),
        "the non-authority that admitted C must log the returned node id\n{log}"
    );

    // B's agent was provisioned automatically, under the policy, bootstrapping from A.
    let b_config = std::fs::read_to_string(b.data().join("corrosion/config.toml")).unwrap();
    assert!(
        b_config.contains("X25519MLKEM768") && b_config.contains("ML-DSA-65"),
        "{b_config}"
    );
    assert!(b_config.contains("session_resumption = false"));
    assert!(
        b_config.contains(&format!("127.0.0.1:{}", a.ports.gossip)),
        "{b_config}"
    );

    // All three replicate application state, whoever writes.
    for (writer, name) in [(&a, "from-a"), (&b, "from-b"), (&c, "from-c")] {
        let id = writer.create_monitor(name).await;
        for reader in [&a, &b, &c] {
            reader.sees(&id, SLOW).await.unwrap();
        }
    }

    // Reconciliation is idempotent: a steady mesh keeps its agents and configurations.
    let pids: Vec<_> = [&a, &b, &c].iter().map(|n| n.agent_pid()).collect();
    let configs: Vec<_> = [&a, &b, &c]
        .iter()
        .map(|n| std::fs::read_to_string(n.data().join("corrosion/config.toml")).unwrap())
        .collect();
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(
        pids,
        [&a, &b, &c]
            .iter()
            .map(|n| n.agent_pid())
            .collect::<Vec<_>>()
    );
    for (n, before) in [&a, &b, &c].iter().zip(&configs) {
        let after = std::fs::read_to_string(n.data().join("corrosion/config.toml")).unwrap();
        // Only the bootstrap list may move (it is written, never restarted for).
        assert!(
            meshuptime_orchestrator::corrosion::only_bootstrap_differs(before, &after),
            "{} changed its configuration",
            n.name
        );
    }

    // The authority is copied to B, then A — the original bootstrap node — is removed.
    let bundle = packages.path().join("authority.json");
    a.cli(&["authority", "export", "--out", bundle.to_str().unwrap()]);
    // Not while B serves: its controller would write its own state over the import.
    let refused = b.cli_fails(&["authority", "import", "--bundle", bundle.to_str().unwrap()]);
    assert!(refused.contains("meshuptime serve"), "{refused}");
    b.stop();
    b.cli(&["authority", "import", "--bundle", bundle.to_str().unwrap()]);
    b.start();
    b.ready(SLOW).await;
    a.stop();
    let a_id = a.state()["node_id"].as_str().unwrap().to_string();
    b.cli(&["node", "revoke", &a_id, "--reason", "decommissioned"]);

    // B and C keep replicating without A, and recover from a simultaneous restart from their
    // own cached peers (A's address is gone for good).
    let id = c.create_monitor("after-a").await;
    b.sees(&id, SLOW).await.unwrap();
    b.stop();
    c.stop();
    b.start();
    c.start();
    b.ready(SLOW).await;
    c.ready(SLOW).await;
    let id = b.create_monitor("after-restart").await;
    c.sees(&id, SLOW).await.unwrap();

    // The mesh still grows: D enrolls through B, now an authority.
    let mut d = Node::new("d");
    let d_package = packages.path().join("d.package");
    b.enroll("d", &d_package);
    d.cli(&["join", "--package", d_package.to_str().unwrap()]);
    d.start();
    d.ready(SLOW).await;
    d.sees(&id, SLOW).await.unwrap();
}

#[tokio::test]
async fn rust_and_corrosion_crashes_recover_without_duplicates_or_data_loss() {
    let packages = tempfile::tempdir().unwrap();
    let mut a = Node::new("a");
    a.cli(&["init"]);
    a.start();
    a.ready(SLOW).await;
    let mut b = Node::new("b");
    let package = packages.path().join("b.package");
    a.enroll("b", &package);
    b.cli(&["join", "--package", package.to_str().unwrap()]);
    b.start();
    b.ready(SLOW).await;
    let before = b.create_monitor("before-crash").await;
    a.sees(&before, SLOW).await.unwrap();

    // The Rust process dies; its agent keeps replicating, and is adopted on restart.
    let agent = b.agent_pid().unwrap();
    b.crash();
    let during = a.create_monitor("while-b-is-down").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(b.agent_pid(), Some(agent));
    b.start();
    b.ready(SLOW).await;
    assert_eq!(
        b.agent_pid(),
        Some(agent),
        "the agent was restarted instead of adopted"
    );
    b.sees(&during, SLOW).await.unwrap();

    // The agent dies; the controller restarts it, and nothing written is lost.
    Command::new("kill")
        .args(["-9", &agent.to_string()])
        .status()
        .unwrap();
    let deadline = Instant::now() + SLOW;
    while b.agent_pid() == Some(agent) || b.agent_pid().is_none() {
        assert!(
            Instant::now() < deadline,
            "the agent was not restarted\n{}",
            b.logs()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    b.ready(SLOW).await;
    b.sees(&before, SLOW).await.unwrap();
    let after = b.create_monitor("after-agent-crash").await;
    a.sees(&after, SLOW).await.unwrap();
}

#[tokio::test]
async fn certificate_rotation_keeps_replicating() {
    let packages = tempfile::tempdir().unwrap();
    // Certificates last 10 minutes and renew after a tenth of that (60 s).
    let mut a = Node::with_validity("a", 600_000, 10);
    a.cli(&["init"]);
    a.start();
    a.ready(SLOW).await;
    let mut b = Node::with_validity("b", 600_000, 10);
    let package = packages.path().join("b.package");
    a.enroll("b", &package);
    b.cli(&["join", "--package", package.to_str().unwrap()]);
    b.start();
    b.ready(SLOW).await;
    let generation = |n: &Node| n.state()["credential_generation"].as_u64().unwrap();
    let (a0, b0) = (generation(&a), generation(&b));
    let deadline = Instant::now() + Duration::from_secs(150);
    while generation(&a) == a0 || generation(&b) == b0 {
        assert!(
            Instant::now() < deadline,
            "no rotation\n{}\n{}",
            a.logs(),
            b.logs()
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    // Rotation restarted the agents with the new credentials; replication carries on.
    b.ready(SLOW).await;
    a.ready(SLOW).await;
    let id = a.create_monitor("after-rotation").await;
    b.sees(&id, SLOW).await.unwrap();
    let id = b.create_monitor("after-rotation-b").await;
    a.sees(&id, SLOW).await.unwrap();
}

#[tokio::test]
async fn a_revoked_node_is_cut_off_from_both_meshes() {
    let (a, b, mut c, _packages) = three_nodes().await;
    let c_id = c.state()["node_id"].as_str().unwrap().to_string();
    a.cli(&["node", "revoke", &c_id, "--reason", "compromised"]);

    // A and B install a revocation list naming C's certificates.
    let deadline = Instant::now() + SLOW;
    loop {
        let installed = [&a, &b].iter().all(|n| {
            std::fs::read_to_string(n.data().join("mesh/tls/crl.pem")).is_ok()
                && n.state()["crl_number"].as_u64().unwrap_or(0) >= 2
        });
        if installed {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no revocation list\n{}\n{}",
            a.logs(),
            b.logs()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // C, once it learns it is revoked, stops its own agent; a C that ignored that (or
    // restarts) still cannot replicate: writes on A never reach it and its peer calls fail.
    let id = a.create_monitor("after-revocation").await;
    b.sees(&id, SLOW).await.unwrap();
    c.stop();
    c.start();
    tokio::time::sleep(Duration::from_secs(10)).await;
    let reached = http()
        .get(format!("{}/api/v1/monitors/{id}", c.base()))
        .bearer_auth(BOOTSTRAP_TOKEN)
        .send()
        .await
        .is_ok_and(|r| r.status() == 200);
    assert!(
        !reached,
        "the revoked node received a write made after its revocation"
    );
    let refused = c.cli_fails(&["node", "enroll", "--name", "x", "--out", "/dev/null"]);
    assert!(!refused.is_empty());

    // C's own credentials, offered to A's peer listener, are refused (the revocation list),
    // while B's are still welcome.
    use meshuptime_orchestrator::controller::load_tls;
    use meshuptime_orchestrator::protocol::{Hello, paths};
    use meshuptime_orchestrator::state::{MeshPaths, MeshState};
    use meshuptime_orchestrator::transport::{AllowAll, PeerClient};
    let client_of = |n: &Node| {
        let paths = MeshPaths::new(&n.data());
        let state = MeshState::load(&paths).unwrap().unwrap();
        let tls = load_tls(
            &paths,
            &state,
            &meshuptime_pqtls::policy::TransportPolicy::approved(),
        )
        .unwrap();
        PeerClient::new(tls, std::sync::Arc::new(AllowAll), Duration::from_secs(5)).unwrap()
    };
    let a_peer = format!("127.0.0.1:{}", a.ports.peer);
    let from_c: Result<(_, Hello), _> = client_of(&c).get(&a_peer, paths::HELLO).await;
    assert!(
        from_c.is_err(),
        "the revoked node's credentials were accepted: {from_c:?}"
    );
    let from_b: Result<(_, Hello), _> = client_of(&b).get(&a_peer, paths::HELLO).await;
    assert!(from_b.is_ok(), "{from_b:?}");
}

/// API and worker members are application members without a database replica: they join the
/// mesh, use a full member's Corrosion API, and never grow the replication cluster.
#[tokio::test]
async fn an_api_member_serves_without_running_an_agent() {
    let packages = tempfile::tempdir().unwrap();
    let mut a = Node::new("a");
    a.cli(&["init"]);
    a.start();
    a.ready(SLOW).await;
    let database_before = mesh_view(&a).await["membership"]["database_members"].clone();

    let mut api = Node::new("api");
    let package = packages.path().join("api.package");
    a.enroll_as("api", "api", &package);
    api.cli(&["join", "--package", package.to_str().unwrap()]);
    assert_eq!(api.state()["role"], "api");
    api.use_corrosion_of(&a, "api");
    api.start();
    // Promptly: nothing of its own to start (a wrong registry kept it unready for 90 s).
    api.ready(Duration::from_secs(30)).await;

    // It serves what the mesh holds, and writes through the full member.
    let id = a.create_monitor("from-a").await;
    api.sees(&id, SLOW).await.unwrap();
    let id = api.create_monitor("from-api").await;
    a.sees(&id, SLOW).await.unwrap();
    // No agent of its own, and the database cluster is still one member.
    assert_eq!(api.agent_pid(), None, "{}", api.logs());
    assert!(!api.data().join("corrosion/config.toml").exists());
    assert!(!api.data().join("corrosion/db/state.db").exists());
    let api_id = api.state()["node_id"].as_str().unwrap().to_string();
    let a_id = a.state()["node_id"].as_str().unwrap().to_string();
    let m = mesh_view(&a).await["membership"].clone();
    assert_eq!(m["api_replicas"], serde_json::json!([api_id]), "{m}");
    assert_eq!(m["replication_peers"], serde_json::json!([a_id]), "{m}");
    assert_eq!(m["database_members"], database_before, "{m}");
    api.stop();
    a.stop();
}

#[tokio::test]
async fn a_dedicated_worker_runs_checks_without_adding_a_database_replica() {
    let mut a = Node::new("a"); // No monitoring engine on the full member.
    a.cli(&["init"]);
    a.start();
    a.ready(SLOW).await;
    let before = mesh_view(&a).await["membership"]["database_members"].clone();

    let mut worker = Node::with_monitoring("worker");
    let package = worker.dir.path().join("worker.package");
    a.enroll_as("worker", "worker", &package);
    worker.cli(&["join", "--package", package.to_str().unwrap()]);
    worker.use_corrosion_of(&a, "worker");
    worker.start();
    worker.ready(Duration::from_secs(30)).await;

    let (status, created) = api(
        &a,
        reqwest::Method::POST,
        "/api/v1/monitors",
        Some(json!({
            "name": "worker on a shared database", "interval_seconds": 10, "timeout_ms": 2000,
            "policy": {"mode": "all_eligible"},
            "check": {"type": "http", "url": format!("{}/livez", a.base())}
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let monitor = created["id"].as_str().unwrap();
    health_converges(&[&a, &worker], monitor, "operational", 1, SLOW).await;
    let worker_id = worker.state()["node_id"].as_str().unwrap().to_owned();
    let rows = streaks_since(&a, monitor, 0).await;
    assert!(
        !rows.is_empty()
            && rows
                .iter()
                .all(|r| r.node == worker_id && r.verdict == "up"),
        "{rows:?}"
    );
    let membership = &mesh_view(&a).await["membership"];
    assert_eq!(membership["workers"], json!([worker_id]));
    assert_eq!(
        membership["replication_peers"],
        json!([a.state()["node_id"]])
    );
    assert_eq!(membership["database_members"], before);
    assert!(worker.agent_pid().is_none() && !worker.data().join("corrosion/db/state.db").exists());
    worker.stop();
    a.stop();
}

async fn mesh_view(node: &Node) -> Value {
    http()
        .get(format!("{}/api/v1/mesh", node.base()))
        .bearer_auth(BOOTSTRAP_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_admin_api_admits_lists_and_revokes_nodes() {
    let packages = tempfile::tempdir().unwrap();
    let mut a = Node::new("a");
    a.cli(&["init"]);
    a.start();
    a.ready(SLOW).await;
    let created = http()
        .post(format!("{}/api/v1/mesh/enrollments", a.base()))
        .bearer_auth(BOOTSTRAP_TOKEN)
        .json(&json!({"name": "b", "ttl_minutes": 10}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    assert_eq!(created.headers()["cache-control"], "no-store");
    let body: Value = created.json().await.unwrap();
    let package = packages.path().join("b.package");
    std::fs::write(&package, body["package"].as_str().unwrap()).unwrap();
    assert_eq!(
        body["endpoints"][0],
        format!("127.0.0.1:{}", a.ports.enroll)
    );

    let mut b = Node::new("b");
    b.cli(&["join", "--package", package.to_str().unwrap()]);
    b.start();
    b.ready(SLOW).await;
    let b_id = b.state()["node_id"].as_str().unwrap().to_string();
    let a_id = a.state()["node_id"].as_str().unwrap().to_string();

    // A keeps the kinds of membership apart.
    let deadline = Instant::now() + SLOW;
    loop {
        let view = mesh_view(&a).await;
        let m = &view["membership"];
        let reachable: Vec<&str> = m["reachable_peers"]
            .as_array()
            .map(|p| p.iter().filter_map(|p| p["node_id"].as_str()).collect())
            .unwrap_or_default();
        if m["authorized_members"]
            .as_array()
            .is_some_and(|v| v.len() == 2)
            && reachable.contains(&b_id.as_str())
            && m["replication_peers"]
                .as_array()
                .is_some_and(|v| v.len() == 2)
            && m["database_members"].as_u64().unwrap_or(0) >= 1
        {
            assert_eq!(m["authority"], true);
            assert!(m["api_replicas"].as_array().unwrap().is_empty());
            break;
        }
        assert!(Instant::now() < deadline, "{view}\n{}", a.logs());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // A node cannot revoke itself; another node can be revoked.
    let own = http()
        .post(format!("{}/api/v1/mesh/nodes/{a_id}/revoke", a.base()))
        .bearer_auth(BOOTSTRAP_TOKEN)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(own.status(), 409);
    assert_eq!(
        own.json::<Value>().await.unwrap()["code"],
        "self-revocation"
    );
    let revoked = http()
        .post(format!("{}/api/v1/mesh/nodes/{b_id}/revoke", a.base()))
        .bearer_auth(BOOTSTRAP_TOKEN)
        .json(&json!({"reason": "test"}))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204);
    let deadline = Instant::now() + SLOW;
    loop {
        let view = mesh_view(&a).await;
        let m = &view["membership"];
        let revoked_ids: Vec<&str> = m["revoked"]
            .as_array()
            .map(|v| v.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if revoked_ids.contains(&b_id.as_str())
            && m["authorized_members"]
                .as_array()
                .is_some_and(|v| v.len() == 1)
        {
            break;
        }
        assert!(Instant::now() < deadline, "{view}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn api(
    node: &Node,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    api_as(node, BOOTSTRAP_TOKEN, method, path, body).await
}

async fn api_as(
    node: &Node,
    bearer: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = http()
        .request(method, format!("{}{path}", node.base()))
        .bearer_auth(bearer);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// Waits until every node reports `state` for the monitor with `counted` verdicts or more.
/// Waits until every node counts `probes` failing verdicts for `monitor`.
async fn every_probe_fails(nodes: &[&Node], monitor: &str, probes: u64, within: Duration) {
    let deadline = Instant::now() + within;
    loop {
        let mut views = Vec::new();
        for node in nodes {
            let (_, body) = api(
                node,
                reqwest::Method::GET,
                &format!("/api/v1/monitors/{monitor}/health"),
                None,
            )
            .await;
            views.push(body);
        }
        if views
            .iter()
            .all(|v| v["failing"].as_u64().unwrap_or(0) >= probes)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "not every probe saw the target fail: {}",
            serde_json::to_string_pretty(&views).unwrap()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn health_converges(
    nodes: &[&Node],
    monitor: &str,
    state: &str,
    counted: u64,
    within: Duration,
) {
    let deadline = Instant::now() + within;
    loop {
        let mut views = Vec::new();
        for node in nodes {
            let (_, body) = api(
                node,
                reqwest::Method::GET,
                &format!("/api/v1/monitors/{monitor}/health"),
                None,
            )
            .await;
            views.push(body);
        }
        let agreed = views.iter().all(|v| {
            v["state"].as_str() == Some(state) && v["counted"].as_u64().unwrap_or(0) >= counted
        });
        if agreed {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "health did not converge on {state}: {}\n{}",
            serde_json::to_string_pretty(&views).unwrap(),
            nodes
                .iter()
                .map(|n| n.logs())
                .collect::<Vec<_>>()
                .join("\n")
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Spec §13/§16 end to end on real processes: every node checks a target, publishes its
/// verdict, and every node computes the same health from all of them.
#[tokio::test]
async fn three_nodes_check_a_target_and_agree_on_health() {
    use std::sync::atomic::Ordering;
    let (target_addr, up) = switchable_target().await;

    let (a, b, mut c, _packages) = three_nodes_with(Node::with_monitoring).await;
    let (status, created) = api(
        &a,
        reqwest::Method::POST,
        "/api/v1/monitors",
        Some(json!({
            "name": "target",
            "interval_seconds": 10,
            "timeout_ms": 2000,
            "policy": {"mode": "all_eligible"},
            "check": {"type": "http", "url": format!("http://{target_addr}/health")}
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    let nodes = [&a, &b, &c];
    health_converges(&nodes, &id, "operational", 3, Duration::from_secs(120)).await;

    // The target fails: two consecutive failures per node, then every node sees it down.
    // A majority already makes it down, so wait until every probe's own verdict is down
    // (each has then recorded at least `fail_after` failures) before it recovers.
    up.store(false, Ordering::SeqCst);
    health_converges(&nodes, &id, "down", 3, Duration::from_secs(120)).await;
    every_probe_fails(&nodes, &id, 3, Duration::from_secs(120)).await;
    up.store(true, Ordering::SeqCst);
    health_converges(&nodes, &id, "operational", 3, Duration::from_secs(120)).await;

    // Each node keeps its own history.
    let (status, history) = api(
        &b,
        reqwest::Method::GET,
        &format!("/api/v1/monitors/{id}/observations?limit=5"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{history}");
    assert_eq!(history["node_id"], b.state()["node_id"]);
    assert!(!history["items"].as_array().unwrap().is_empty());
    let (status, uptime) = api(
        &b,
        reqwest::Method::GET,
        &format!("/api/v1/monitors/{id}/uptime?hours=1"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{uptime}");
    assert!(uptime["down"].as_u64().unwrap() >= 2, "{uptime}");

    // A heartbeat pinged through C is seen as alive from B.
    let (_, heartbeat) = api(
        &a,
        reqwest::Method::POST,
        "/api/v1/monitors",
        Some(json!({
            "name": "job",
            "interval_seconds": 60,
            "timeout_ms": 1000,
            "policy": {"mode": "all_eligible"},
            "check": {"type": "heartbeat", "grace_seconds": 60}
        })),
    )
    .await;
    let hb = heartbeat["id"].as_str().unwrap().to_string();
    // B must see the monitor before it can issue its token.
    b.sees(&hb, SLOW).await.unwrap();
    let (status, token) = api(
        &b,
        reqwest::Method::POST,
        &format!("/api/v1/monitors/{hb}/heartbeat-token"),
        None,
    )
    .await;
    assert_eq!(status, 201, "{token}");
    let ping_path = token["ping_path"].as_str().unwrap().to_string();
    let deadline = Instant::now() + SLOW;
    loop {
        // C accepts the ping once the token has replicated to it.
        let response = http()
            .post(format!("{}{ping_path}", c.base()))
            .send()
            .await
            .unwrap();
        if response.status() == 200 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "C never accepted the ping: {}",
            response.status()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    health_converges(&[&b], &hb, "operational", 0, SLOW).await;

    // A probe node goes away: once the others see it gone, its verdict stops counting and the
    // remaining two still decide (never "down" because a probe disappeared).
    let c_id = c.state()["node_id"].as_str().unwrap().to_string();
    c.stop();
    let deadline = Instant::now() + SLOW;
    loop {
        let mut settled = true;
        let mut views = Vec::new();
        for node in [&a, &b] {
            let (_, h) = api(
                node,
                reqwest::Method::GET,
                &format!("/api/v1/monitors/{id}/health"),
                None,
            )
            .await;
            let c_excluded = h["probes"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["node_id"].as_str() == Some(c_id.as_str()))
                .is_none_or(|p| matches!(p["excluded"].as_str(), Some("partitioned" | "stale")));
            settled &= h["state"].as_str() == Some("operational")
                && h["counted"].as_u64() == Some(2)
                && c_excluded;
            views.push(h);
        }
        if settled {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "A and B did not settle without C: {}",
            serde_json::to_string_pretty(&views).unwrap()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Milliseconds since the Unix epoch: the nodes run on this machine, so this is their clock.
fn now_ms() -> i64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(since.as_millis()).unwrap()
}

/// A time as the API writes it (RFC 3339, milliseconds, UTC): string order is time order.
fn rfc3339(ms: i64) -> String {
    meshuptime_domain::time::TimestampMs(ms).to_rfc3339()
}

/// The check windows of a one-runner monitor: window k starts at `phase + k·interval` on
/// every node.
#[derive(Clone, Copy, Debug)]
struct Windows {
    phase_ms: i64,
    interval_ms: i64,
}

impl Windows {
    fn of(monitor: &str, interval_ms: i64) -> Windows {
        let id =
            meshuptime_domain::ids::MonitorId::from_uuid(uuid::Uuid::parse_str(monitor).unwrap());
        Windows {
            phase_ms: meshuptime_domain::monitor::monitor_phase_ms(id, interval_ms),
            interval_ms,
        }
    }

    /// The number of the window that contains `t_ms`.
    fn at(&self, t_ms: i64) -> i64 {
        meshuptime_domain::monitor::window_index(self.phase_ms, self.interval_ms, t_ms)
    }

    fn start(&self, k: i64) -> String {
        rfc3339(self.phase_ms + k * self.interval_ms)
    }

    /// The number of the window starting at `start` (an API timestamp near now).
    fn number(&self, start: &str) -> i64 {
        let now = self.at(now_ms());
        (now - 100..=now + 100)
            .find(|k| self.start(*k) == start)
            .unwrap_or_else(|| panic!("{start} is not a window start of this monitor"))
    }
}

/// A period of one-runner checking, as the target and every watched node's `/schedule` saw
/// it.
#[derive(Debug)]
struct Rotation {
    /// Requests the target received.
    hits: usize,
    /// Check windows that opened during the period: `first..=last`.
    first: i64,
    last: i64,
    /// Window -> the nodes named by `last_run` for it (windows that opened in the period).
    ran: std::collections::BTreeMap<i64, std::collections::BTreeSet<String>>,
    /// Window -> the owner every watched node named for it.
    owners: std::collections::BTreeMap<i64, String>,
}

impl Rotation {
    fn windows(&self) -> i64 {
        self.last - self.first + 1
    }

    /// The node that ran each window, in window order.
    fn runners(&self) -> Vec<(i64, &str)> {
        self.ran
            .iter()
            .map(|(k, nodes)| (*k, nodes.first().unwrap().as_str()))
            .collect()
    }
}

/// Watches a one-runner monitor for `period`: every second each node's `/schedule` must be
/// settled and name the same owner for each window as the other nodes do, and its health
/// must be `operational`.
async fn watch_rotation(
    nodes: &[&Node],
    monitor: &str,
    windows: Windows,
    hits: &std::sync::atomic::AtomicUsize,
    period: Duration,
) -> Rotation {
    use std::sync::atomic::Ordering;
    let t0 = now_ms();
    let hits_before = hits.load(Ordering::SeqCst);
    let started = Instant::now();
    let mut ran = std::collections::BTreeMap::<i64, std::collections::BTreeSet<String>>::new();
    let mut owners = std::collections::BTreeMap::<i64, String>::new();
    while started.elapsed() < period {
        for node in nodes {
            let (status, schedule) = api(
                node,
                reqwest::Method::GET,
                &format!("/api/v1/monitors/{monitor}/schedule"),
                None,
            )
            .await;
            assert_eq!(status, 200, "{} {schedule}", node.name);
            assert_eq!(schedule["settled"], true, "{} {schedule}", node.name);
            for w in schedule["windows"].as_array().unwrap() {
                let k = windows.number(w["start"].as_str().unwrap());
                let owner = w["owner"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{} names no owner: {schedule}", node.name));
                let named = owners.entry(k).or_insert_with(|| owner.to_string());
                assert_eq!(
                    named.as_str(),
                    owner,
                    "the nodes disagree on who owns window {k}; {} says: {schedule}",
                    node.name
                );
            }
            if let Some(run) = schedule["last_run"].as_object() {
                ran.entry(windows.number(run["window_start"].as_str().unwrap()))
                    .or_default()
                    .insert(run["node_id"].as_str().unwrap().to_string());
            }
            let (_, health) = api(
                node,
                reqwest::Method::GET,
                &format!("/api/v1/monitors/{monitor}/health"),
                None,
            )
            .await;
            assert_eq!(health["state"], "operational", "{} {health}", node.name);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let t1 = now_ms();
    let (first, last) = (windows.at(t0) + 1, windows.at(t1));
    ran.retain(|k, _| (first..=last).contains(k));
    Rotation {
        hits: hits.load(Ordering::SeqCst) - hits_before,
        first,
        last,
        ran,
        owners,
    }
}

/// About one check per window across the mesh (`all_eligible` makes one per node), each by
/// the window's agreed owner, consecutive windows on different nodes, all among `runners`.
///
/// These bounds are strict on purpose: in a steady mesh every node has the same view, so a
/// failure here is a real gap (a window nobody ran) or duplicate (one run twice), or a run on
/// a node that did not own the window. Investigate it before loosening anything.
fn assert_one_check_per_window(r: &Rotation, runners: &std::collections::BTreeSet<String>) {
    let hits = i64::try_from(r.hits).unwrap();
    assert!(
        hits <= r.windows() + 2,
        "more than one check per window: {r:?}"
    );
    assert!(hits + 1 >= r.windows(), "windows went unchecked: {r:?}");
    // The chain head of every window (but perhaps the last, still replicating) was seen.
    assert!(
        i64::try_from(r.ran.len()).unwrap() + 1 >= r.windows(),
        "windows without a published run: {r:?}"
    );
    for (k, nodes) in &r.ran {
        assert_eq!(nodes.len(), 1, "window {k} ran on several nodes: {r:?}");
        let node = nodes.first().unwrap();
        assert!(runners.contains(node), "window {k} ran on {node}: {r:?}");
        if let Some(owner) = r.owners.get(k) {
            assert_eq!(owner, node, "window {k} did not run on its owner: {r:?}");
        }
    }
    for pair in r.runners().windows(2) {
        if pair[1].0 == pair[0].0 + 1 {
            assert_ne!(
                pair[0].1, pair[1].1,
                "consecutive windows on one node: {r:?}"
            );
        }
    }
}

/// Waits until every node's `/schedule` is settled and ranks exactly `rank` (in any order).
/// With `operational`, every node's health must be `operational` at every poll meanwhile.
async fn rank_converges(
    nodes: &[&Node],
    monitor: &str,
    rank: &std::collections::BTreeSet<String>,
    operational: bool,
    within: Duration,
) {
    let deadline = Instant::now() + within;
    loop {
        let mut views = Vec::new();
        for node in nodes {
            let (_, schedule) = api(
                node,
                reqwest::Method::GET,
                &format!("/api/v1/monitors/{monitor}/schedule"),
                None,
            )
            .await;
            views.push(schedule);
            if operational {
                let (_, health) = api(
                    node,
                    reqwest::Method::GET,
                    &format!("/api/v1/monitors/{monitor}/health"),
                    None,
                )
                .await;
                assert_eq!(health["state"], "operational", "{} {health}", node.name);
            }
        }
        let agreed = views.iter().all(|s| {
            let ranked: std::collections::BTreeSet<String> = s["rank"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n["node_id"].as_str().map(str::to_string))
                .collect();
            s["settled"] == true && ranked == *rank
        });
        if agreed {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the rank did not converge on {rank:?}: {}",
            serde_json::to_string_pretty(&views).unwrap()
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// One `probe_states` row's streak.
#[derive(Debug)]
struct Streak {
    node: String,
    verdict: String,
    failures: i64,
    window_start_ms: i64,
}

/// The streaks of a monitor's rows observed at or after `since_ms`, oldest window first, read
/// from `node`'s own Corrosion agent: the API does not expose the streak columns.
async fn streaks_since(node: &Node, monitor: &str, since_ms: i64) -> Vec<Streak> {
    let token = std::fs::read_to_string(
        meshuptime_orchestrator::corrosion::CorrosionFiles::new(&node.data()).api_token(),
    )
    .unwrap();
    let mut cfg = corrosion_client::ClientConfig::new(
        url::Url::parse(&format!("http://127.0.0.1:{}", node.ports.corrosion_api)).unwrap(),
    );
    cfg.bearer_token = Some(token.trim().to_string().into());
    let result = corrosion_client::CorrosionClient::new(cfg)
        .unwrap()
        .query(
            &corrosion_client::Statement::new(
                "SELECT node_id, verdict, failures, window_start_ms FROM probe_states \
                 WHERE monitor_id = ? AND observed_at_ms >= ? ORDER BY window_start_ms",
            )
            .bind(monitor)
            .bind(since_ms),
        )
        .await
        .unwrap();
    result
        .rows
        .iter()
        .map(|r| Streak {
            node: r.get("node_id").unwrap(),
            verdict: r.get("verdict").unwrap(),
            failures: r.get("failures").unwrap(),
            window_start_ms: r.get("window_start_ms").unwrap(),
        })
        .collect()
}

/// `meshuptime_checks_skipped_total{reason="not_owner"}` on a node.
async fn not_owner_skips(node: &Node) -> u64 {
    let text = http()
        .get(format!("http://127.0.0.1:{}/metrics", node.ports.metrics))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    text.lines()
        .find(|l| {
            l.starts_with("meshuptime_checks_skipped_total{") && l.contains("reason=\"not_owner\"")
        })
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|v| v.parse::<f64>().ok())
        .map_or(0, |v| v as u64)
}

/// Design Part B end to end on real processes: a monitor created without a policy is
/// `round_robin`; the mesh checks it about once per window (not once per node), each window
/// on the owner every node agrees on, rotating; "down" takes failing runs on two different
/// nodes; and when a node stops, the others carry the chain on.
#[tokio::test]
async fn three_nodes_round_robin_one_check_per_window() {
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let up = Arc::new(AtomicBool::new(true));
    let hits = Arc::new(AtomicUsize::new(0));
    let broken_hits = Arc::new(AtomicUsize::new(0));
    let target = {
        let (up, hits, broken_hits) = (up.clone(), hits.clone(), broken_hits.clone());
        axum::Router::new()
            .route(
                "/health",
                axum::routing::get(move || {
                    let up = up.clone();
                    hits.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if up.load(Ordering::SeqCst) {
                            (axum::http::StatusCode::OK, "ok")
                        } else {
                            (axum::http::StatusCode::SERVICE_UNAVAILABLE, "maintenance")
                        }
                    }
                }),
            )
            .route(
                "/broken",
                axum::routing::get(move || {
                    broken_hits.fetch_add(1, Ordering::SeqCst);
                    async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "broken") }
                }),
            )
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, target).await.unwrap() });

    let (a, b, mut c, _packages) = three_nodes_with(Node::with_monitoring).await;
    let id_of = |n: &Node| n.state()["node_id"].as_str().unwrap().to_string();
    let (a_id, b_id, c_id) = (id_of(&a), id_of(&b), id_of(&c));
    let name = |id: &str| {
        [(&a_id, "a"), (&b_id, "b"), (&c_id, "c")]
            .into_iter()
            .find(|(n, _)| n.as_str() == id)
            .map_or("?", |(_, name)| name)
    };

    // No policy: the API default, round robin.
    let (status, created) = api(
        &a,
        reqwest::Method::POST,
        "/api/v1/monitors",
        Some(json!({
            "name": "target",
            "interval_seconds": 10,
            "timeout_ms": 2000,
            "check": {"type": "http", "url": format!("http://{target_addr}/health")}
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["policy"]["mode"], "round_robin", "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    let windows = Windows::of(&id, 10_000);
    let nodes = [&a, &b, &c];
    let everyone: BTreeSet<String> = [&a_id, &b_id, &c_id].into_iter().cloned().collect();
    rank_converges(&nodes, &id, &everyone, false, SLOW).await;
    health_converges(&nodes, &id, "operational", 1, SLOW).await;
    let before = windows.at(now_ms());
    let (_, schedule) = api(
        &b,
        reqwest::Method::GET,
        &format!("/api/v1/monitors/{id}/schedule"),
        None,
    )
    .await;
    let current = [before, windows.at(now_ms())].map(|k| windows.start(k));
    assert_eq!(schedule["mode"], "round_robin", "{schedule}");
    assert!(
        current
            .iter()
            .any(|s| schedule["windows"][0]["start"] == *s.as_str()),
        "the current window is not the monitor's: {schedule}"
    );

    // A minute of checking: about one check per window, rotating over the three nodes, and
    // every node skipping the windows it does not own.
    let mut skips_before = Vec::new();
    for node in nodes {
        skips_before.push(not_owner_skips(node).await);
    }
    let steady = watch_rotation(&nodes, &id, windows, &hits, Duration::from_secs(60)).await;
    assert_one_check_per_window(&steady, &everyone);
    let ran_on: BTreeSet<&str> = steady.runners().into_iter().map(|(_, n)| n).collect();
    assert!(ran_on.len() >= 2, "no rotation: {steady:?}");
    let mut skips = Vec::new();
    for (node, before) in nodes.into_iter().zip(skips_before) {
        let skipped = not_owner_skips(node).await - before;
        assert!(
            skipped > 0,
            "{} skipped no window it does not own in a minute",
            node.name
        );
        skips.push((node.name.clone(), skipped));
    }
    eprintln!(
        "steady: {} hits in {} windows ({}..={}); runs {:?}; not_owner skips {skips:?}",
        steady.hits,
        steady.windows(),
        steady.first,
        steady.last,
        steady
            .runners()
            .into_iter()
            .map(|(k, n)| (k, name(n)))
            .collect::<Vec<_>>()
    );

    // The target fails. It flips a second after a check reached it, between two runs, so
    // every run observed from then on failed.
    let before = hits.load(Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(30);
    while hits.load(Ordering::SeqCst) == before {
        assert!(Instant::now() < deadline, "no check reached the target");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let failed_at = now_ms();
    let hits_before_failure = hits.load(Ordering::SeqCst);
    up.store(false, Ordering::SeqCst);
    let failing = Instant::now();
    // The moment the first node sees it down, before a third run.
    let (first, health) = 'seen: loop {
        for node in nodes {
            let (_, health) = api(
                node,
                reqwest::Method::GET,
                &format!("/api/v1/monitors/{id}/health"),
                None,
            )
            .await;
            if health["state"] == "down" {
                break 'seen (node, health);
            }
        }
        assert!(
            failing.elapsed() < Duration::from_secs(60),
            "no node saw the target down"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let took = failing.elapsed();
    let failure_hits = hits.load(Ordering::SeqCst) - hits_before_failure;
    let streaks = streaks_since(first, &id, failed_at).await;
    let chain: Vec<(&str, &str, i64)> = streaks
        .iter()
        .map(|s| (name(&s.node), s.verdict.as_str(), s.failures))
        .collect();
    // Down takes exactly `fail_after` (2) failing runs, on two nodes in consecutive windows:
    // the first run's owner published `up` with one failure (hysteresis keeps the verdict until
    // the streak decides), and the next window's owner continued that streak to two failures
    // and `down`. With a streak per node, `down` would wait for one node's second run, four
    // windows in. A failure here is a real gap, duplicate or broken chain: investigate it
    // before loosening anything.
    assert_eq!(
        failure_hits, 2,
        "down did not follow exactly two failing runs: {chain:?} {health}"
    );
    assert_eq!(chain.len(), 2, "{chain:?}");
    assert_eq!(
        (chain[0].1, chain[0].2),
        ("up", 1),
        "the first failing run: {chain:?}"
    );
    assert_eq!(
        (chain[1].1, chain[1].2),
        ("down", 2),
        "the second failing run did not continue the first one's streak: {chain:?}"
    );
    assert_ne!(chain[0].0, chain[1].0, "one node failed twice: {chain:?}");
    assert_eq!(
        streaks[1].window_start_ms,
        streaks[0].window_start_ms + 10_000,
        "not consecutive windows: {streaks:?}"
    );
    // The API agrees: the `down` row is the chain head and counts, the `up` one is superseded.
    let since = rfc3339(failed_at);
    let mut failed_rows: Vec<(&str, &str, &str)> = health["probes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["observed_at"].as_str().unwrap() >= since.as_str())
        .map(|p| {
            (
                p["verdict"].as_str().unwrap(),
                p["excluded"].as_str().unwrap_or("counted"),
                name(p["node_id"].as_str().unwrap()),
            )
        })
        .collect();
    failed_rows.sort_unstable();
    assert_eq!(
        failed_rows
            .iter()
            .map(|(v, e, _)| (*v, *e))
            .collect::<Vec<_>>(),
        [("down", "counted"), ("up", "superseded")],
        "{health}"
    );
    assert_eq!(health["last_run"]["verdict"], "down", "{health}");
    assert_eq!(health["last_run"]["node_id"], streaks[1].node, "{health}");
    health_converges(
        &nodes,
        &id,
        "down",
        1,
        Duration::from_secs(60).saturating_sub(took),
    )
    .await;
    eprintln!(
        "down after {took:?}, first seen on {}: {failure_hits} failing runs; streaks since the \
         failure (node, verdict, failures) {chain:?}",
        first.name
    );
    up.store(true, Ordering::SeqCst);
    health_converges(&nodes, &id, "operational", 1, Duration::from_secs(60)).await;

    // A monitor that fails from creation: its first run has no verdict to keep, so it
    // publishes `pending` (which never counts), and the next window's owner, another node,
    // continues the streak to `down`.
    let (status, created) = api(
        &a,
        reqwest::Method::POST,
        "/api/v1/monitors",
        Some(json!({
            "name": "broken",
            "interval_seconds": 10,
            "timeout_ms": 2000,
            "check": {"type": "http", "url": format!("http://{target_addr}/broken")}
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let broken = created["id"].as_str().unwrap().to_string();
    let mut heads: Vec<(String, String, String, String)> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let (_, health) = api(
            &a,
            reqwest::Method::GET,
            &format!("/api/v1/monitors/{broken}/health"),
            None,
        )
        .await;
        if let Some(run) = health["last_run"].as_object() {
            let head = (
                run["window_start"].as_str().unwrap().to_string(),
                name(run["node_id"].as_str().unwrap()).to_string(),
                run["verdict"].as_str().unwrap().to_string(),
                health["state"].as_str().unwrap().to_string(),
            );
            if run["verdict"] == "pending" {
                assert_eq!(
                    health["state"], "unknown",
                    "a pending run counted: {health}"
                );
                assert_eq!(health["reason"], "insufficient_data", "{health}");
            }
            if heads.last().is_none_or(|h| h.0 != head.0) {
                heads.push(head);
            }
        }
        if health["state"] == "down" {
            break;
        }
        assert!(Instant::now() < deadline, "never down: {health} {heads:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let broken_checks = broken_hits.load(Ordering::SeqCst);
    let streaks = streaks_since(&a, &broken, 0).await;
    let chain: Vec<(&str, &str, i64)> = streaks
        .iter()
        .map(|s| (name(&s.node), s.verdict.as_str(), s.failures))
        .collect();
    // Exactly two runs, on two nodes: `pending` with one failure, then `down` with two. A
    // failure here is a real gap, duplicate or broken chain: investigate it before loosening.
    assert_eq!(heads.len(), 2, "not pending then down: {heads:?} {chain:?}");
    assert_eq!(
        (heads[0].2.as_str(), heads[1].2.as_str()),
        ("pending", "down"),
        "{heads:?}"
    );
    assert_ne!(
        heads[0].1, heads[1].1,
        "one node decided the streak alone: {heads:?}"
    );
    assert_eq!(broken_checks, 2, "{heads:?} {chain:?}");
    assert_eq!(
        chain
            .iter()
            .map(|(n, v, f)| (n.to_string(), *v, *f))
            .collect::<Vec<_>>(),
        [
            (heads[0].1.clone(), "pending", 1),
            (heads[1].1.clone(), "down", 2)
        ],
        "{chain:?}"
    );
    assert_eq!(
        streaks[1].window_start_ms,
        streaks[0].window_start_ms + 10_000,
        "not consecutive windows: {streaks:?}"
    );
    health_converges(&nodes, &broken, "down", 1, Duration::from_secs(30)).await;
    eprintln!(
        "failing from creation: heads (window, node, verdict, state) {heads:?}; streaks \
         (node, verdict, failures) {chain:?}; {broken_checks} checks"
    );
    let (status, deleted) = api(
        &a,
        reqwest::Method::DELETE,
        &format!("/api/v1/monitors/{broken}"),
        None,
    )
    .await;
    assert_eq!(status, 204, "{deleted}");

    // C stops (gracefully: the others see it leave). Health never wavers, and the chain goes
    // on over A and B, about one check per window.
    // (Off the runtime: stopping blocks, and the target is served on this runtime.)
    let _c = tokio::task::spawn_blocking(move || {
        c.stop();
        c
    })
    .await
    .unwrap();
    let survivors: BTreeSet<String> = [&a_id, &b_id].into_iter().cloned().collect();
    rank_converges(&[&a, &b], &id, &survivors, true, SLOW).await;
    // The scheduler picks up the new view at its next assignment (every 2 s here).
    let settling = watch_rotation(&[&a, &b], &id, windows, &hits, Duration::from_secs(3)).await;
    let after = watch_rotation(&[&a, &b], &id, windows, &hits, Duration::from_secs(60)).await;
    assert_one_check_per_window(&after, &survivors);
    let ran_on: BTreeSet<&str> = after.runners().into_iter().map(|(_, n)| n).collect();
    assert_eq!(ran_on.len(), 2, "not rotating over A and B: {after:?}");
    eprintln!(
        "after C stopped: {} hits in {} windows ({}..={}); runs {:?} (settling: {} hits)",
        after.hits,
        after.windows(),
        after.first,
        after.last,
        after
            .runners()
            .into_iter()
            .map(|(k, n)| (k, name(n)))
            .collect::<Vec<_>>(),
        settling.hits
    );
}

/// A local HTTP target whose `/health` answers 200 while `up`, else 503.
async fn switchable_target() -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let up = Arc::new(AtomicBool::new(true));
    let target = {
        let up = up.clone();
        axum::Router::new().route(
            "/health",
            axum::routing::get(move || {
                let up = up.clone();
                async move {
                    if up.load(Ordering::SeqCst) {
                        (axum::http::StatusCode::OK, "ok")
                    } else {
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "maintenance")
                    }
                }
            }),
        )
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, target).await.unwrap() });
    (addr, up)
}

/// One POST a webhook receiver got: its `Idempotency-Key` and JSON body.
#[derive(Clone, Debug)]
struct Delivered {
    key: Option<String>,
    body: Value,
}

/// A webhook receiver on 127.0.0.1 that records every POST and answers 200.
async fn webhook_receiver() -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::Mutex<Vec<Delivered>>>,
) {
    use std::sync::{Arc, Mutex};
    let got: Arc<Mutex<Vec<Delivered>>> = Arc::default();
    let app = {
        let got = got.clone();
        axum::Router::new().route(
            "/hook",
            axum::routing::post(
                move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let got = got.clone();
                    async move {
                        got.lock().unwrap().push(Delivered {
                            key: headers
                                .get("idempotency-key")
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_string),
                            body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                        });
                        axum::http::StatusCode::OK
                    }
                },
            ),
        )
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, got)
}

/// The monitor's automatic incidents on `node` that were not merged into another.
async fn automatic_incidents(node: &Node, monitor: &str) -> Vec<Value> {
    let (status, page) = api(
        node,
        reqwest::Method::GET,
        &format!("/api/v1/incidents?monitor={monitor}&kind=auto&state=all"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{}: {page}", node.name);
    page["items"].as_array().cloned().unwrap_or_default()
}

/// Waits until every node lists exactly one non-merged automatic incident for `monitor`, the
/// same one, in `lifecycle`; returns its id.
async fn one_incident(nodes: &[&Node], monitor: &str, lifecycle: &str, within: Duration) -> String {
    let deadline = Instant::now() + within;
    loop {
        let mut lists = Vec::new();
        for node in nodes {
            lists.push(automatic_incidents(node, monitor).await);
        }
        let agreed = lists.iter().all(|l| {
            l.len() == 1
                && l[0]["lifecycle"].as_str() == Some(lifecycle)
                && l[0]["id"] == lists[0][0]["id"]
        });
        if agreed {
            return lists[0][0]["id"].as_str().unwrap().to_string();
        }
        assert!(
            Instant::now() < deadline,
            "the nodes do not list one {lifecycle} incident: {}\n{}",
            serde_json::to_string_pretty(&lists).unwrap(),
            nodes
                .iter()
                .map(|n| n.logs())
                .collect::<Vec<_>>()
                .join("\n")
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Waits for a delivered `event` about `incident`; returns every copy received (at least once:
/// a copy can arrive twice, always with the same key).
async fn delivered(
    got: &std::sync::Mutex<Vec<Delivered>>,
    event: &str,
    incident: &str,
    within: Duration,
    nodes: &[&Node],
) -> Vec<Delivered> {
    let deadline = Instant::now() + within;
    loop {
        let copies: Vec<Delivered> = got
            .lock()
            .unwrap()
            .iter()
            .filter(|d| d.body["event"] == event && d.body["incident_id"] == incident)
            .cloned()
            .collect();
        if !copies.is_empty() {
            return copies;
        }
        assert!(
            Instant::now() < deadline,
            "no {event} notification for {incident}; received: {:?}\n{}",
            got.lock().unwrap(),
            nodes
                .iter()
                .map(|n| n.logs())
                .collect::<Vec<_>>()
                .join("\n")
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Spec §17/§18 end to end on real processes: an outage seen by three nodes opens exactly
/// one incident, the same everywhere, and one notification; losing the node that owned the
/// monitor mid-outage opens no second incident; the recovery resolves it and notifies.
#[tokio::test]
async fn three_nodes_open_one_incident_and_notify() {
    use std::sync::atomic::Ordering;
    let (target_addr, up) = switchable_target().await;
    let (hook_addr, got) = webhook_receiver().await;
    let (a, b, c, _packages) = three_nodes_with(Node::with_monitoring).await;
    let mut nodes = vec![a, b, c];
    let all: Vec<&Node> = nodes.iter().collect();

    // A webhook channel without a signing secret: every node can deliver it, and says so.
    let (status, channel) = api(
        all[0],
        reqwest::Method::POST,
        "/api/v1/notification-channels",
        Some(json!({
            "name": "ops",
            "target": {"type": "webhook", "url": format!("http://{hook_addr}/hook")},
            "monitors": "all"
        })),
    )
    .await;
    assert_eq!(status, 201, "{channel}");
    let channel_id = channel["id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + SLOW;
    loop {
        let (_, view) = api(
            all[0],
            reqwest::Method::GET,
            &format!("/api/v1/notification-channels/{channel_id}"),
            None,
        )
        .await;
        if view["deliverable_by"].as_array().map_or(0, Vec::len) == 3 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "not every node can deliver: {view}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let (status, created) = api(
        all[0],
        reqwest::Method::POST,
        "/api/v1/monitors",
        Some(json!({
            "name": "target",
            "interval_seconds": 10,
            "timeout_ms": 2000,
            // Every node checks, so health counts three verdicts (round robin counts one).
            "policy": {"mode": "all_eligible"},
            "check": {"type": "http", "url": format!("http://{target_addr}/health")}
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let monitor = created["id"].as_str().unwrap().to_string();
    health_converges(&all, &monitor, "operational", 3, SLOW).await;
    assert!(automatic_incidents(all[0], &monitor).await.is_empty());

    // The outage: one confirmed incident, the same on every node, and its notification.
    up.store(false, Ordering::SeqCst);
    let incident = one_incident(&all, &monitor, "open", SLOW).await;
    let opened = delivered(&got, "incident.opened", &incident, SLOW, &all).await;
    let key = opened[0].key.clone().expect("an Idempotency-Key");
    for copy in &opened {
        assert_eq!(copy.key.as_ref(), Some(&key), "every copy carries one key");
        assert_eq!(
            copy.body["id"],
            key.as_str(),
            "the key is the notification id"
        );
        assert_eq!(copy.body["monitor_ids"], json!([monitor]));
        let text = copy.body.to_string();
        assert!(
            !text.contains(&target_addr.to_string()),
            "a payload never shows the target: {text}"
        );
    }

    // The node that owns the monitor's incidents stops mid-outage: another takes over and
    // carries on with the same incident.
    let ids: Vec<meshuptime_domain::ids::NodeId> = nodes
        .iter()
        .map(|n| n.state()["node_id"].as_str().unwrap().parse().unwrap())
        .collect();
    let key_bytes = uuid::Uuid::parse_str(&monitor).unwrap();
    let owner = meshuptime_domain::rendezvous::owner(key_bytes.as_bytes(), &ids).unwrap();
    let owner_at = ids.iter().position(|id| *id == owner).unwrap();
    let mut stopped = nodes.remove(owner_at);
    let owner_id = owner.to_string();
    stopped.stop();
    let rest: Vec<&Node> = nodes.iter().collect();
    let deadline = Instant::now() + SLOW;
    loop {
        let mut left = true;
        for node in &rest {
            let view = mesh_view(node).await;
            left &= view["peers"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["id"].as_str() == Some(owner_id.as_str()))
                .is_some_and(|p| p["liveness"] == "left" || p["liveness"] == "down");
        }
        if left {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{} is still seen as a member",
            stopped.name
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    // Many evaluations (every 500 ms) by the new owner: still the one incident.
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(
        one_incident(&rest, &monitor, "open", Duration::ZERO).await,
        incident,
        "{} stopped: no second incident",
        stopped.name
    );

    // The recovery resolves it, and the recovery is notified.
    up.store(true, Ordering::SeqCst);
    assert_eq!(
        one_incident(&rest, &monitor, "resolved", SLOW).await,
        incident
    );
    let resolved = delivered(&got, "incident.resolved", &incident, SLOW, &rest).await;
    assert!(
        resolved
            .iter()
            .all(|d| d.key.is_some() && d.key != Some(key.clone()))
    );
    let opened_keys: std::collections::BTreeSet<Option<String>> = got
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d.body["event"] == "incident.opened")
        .map(|d| d.key.clone())
        .collect();
    assert_eq!(opened_keys.len(), 1, "one outage, one opened notification");
}

/// Exercise both public routing modes, without a bearer token: two replicas must return
/// identical bytes and validators, not just eventually agree on the overall state.
async fn same_public_summary(
    nodes: &[&Node; 3],
    client: &reqwest::Client,
    stage: &str,
    accept: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + SLOW;
    loop {
        let mut answers = Vec::new();
        for (node, host, path) in [
            (nodes[1], "pages.test", "/services/summary.json"),
            (nodes[2], "status.test", "/summary.json"),
        ] {
            let r = client
                .get(format!("http://127.0.0.1:{}{path}", node.ports.public))
                .header("host", host)
                .send()
                .await
                .unwrap();
            let tag = r.headers().get("etag").cloned();
            answers.push((r.status().as_u16(), tag, r.bytes().await.unwrap()));
        }
        if answers[0] == answers[1] && answers[0].0 == 200 && answers[0].1.is_some() {
            let summary = serde_json::from_slice(&answers[0].2).unwrap();
            if accept(&summary) {
                return summary;
            }
        }
        assert!(
            Instant::now() < deadline,
            "no convergence at {stage}: {answers:?}\n{}",
            nodes
                .iter()
                .map(|n| n.logs())
                .collect::<Vec<_>>()
                .join("\n")
        );
        tokio::time::sleep(Duration::from_millis(750)).await;
    }
}

#[tokio::test]
async fn three_nodes_serve_one_status_page() {
    use std::sync::atomic::Ordering;
    let (target, up) = switchable_target().await;
    let (hook, deliveries) = webhook_receiver().await;
    let (a, b, c, _packages) = three_nodes_with(Node::with_status_pages).await;
    let nodes = [&a, &b, &c];
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let (code, channel) = api(&a, reqwest::Method::POST, "/api/v1/notification-channels", Some(json!({
        "name":"bulletins","target":{"type":"webhook","url":format!("http://{hook}/hook")},"events":["announcement"],"monitors":"all"
    }))).await;
    assert_eq!(code, 201, "{channel}");
    let (code, monitor) = api(&a, reqwest::Method::POST, "/api/v1/monitors", Some(json!({
        "name":"target","interval_seconds":10,"timeout_ms":2000,"policy":{"mode":"all_eligible"},
        "check":{"type":"http","url":format!("http://{target}/health")}
    }))).await;
    assert_eq!(code, 201, "{monitor}");
    for (slug, domain, public) in [
        ("services", "status.test", true),
        ("staging", "draft.test", false),
    ] {
        let (code, page) = api(&a,reqwest::Method::POST,"/api/v1/status-pages",Some(json!({
            "slug":slug,"domains":[domain],"public":public,"title":"Services","uptime_days":7,
            "sections":[{"name":"Region","components":[{"name":"API","monitor_id":monitor["id"]}]}]
        }))).await;
        assert_eq!(code, 201, "{page}");
    }
    same_public_summary(&nodes, &client, "healthy", |s| {
        s["overall"] == "operational"
    })
    .await;
    let domain_check = format!(
        "http://127.0.0.1:{}/api/v1/public/domains/check",
        b.ports.public
    );
    for (domain, expected) in [
        ("status.test", 200),
        ("draft.test", 404),
        ("unknown.test", 404),
    ] {
        assert_eq!(
            client
                .get(format!("{domain_check}?domain={domain}"))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            expected,
            "{domain}"
        );
    }
    up.store(false, Ordering::SeqCst);
    let down = same_public_summary(&nodes, &client, "confirmed outage", |s| {
        s["sections"][0]["components"][0]["state"] == "outage"
            && s["incidents"]["active"][0]["id"].is_string()
    })
    .await;
    assert!(down["sections"][0]["components"][0]["uptime"].is_object());
    let (code,announcement) = api(&a,reqwest::Method::POST,"/api/v1/announcements",Some(json!({
        "title":"Repair underway","body":"An engineer is on site.","severity":"warning","pages":"all","published":true,"notify":true
    }))).await;
    assert_eq!(code, 201, "{announcement}");
    let with_notice = same_public_summary(&nodes, &client, "announcement", |s| {
        s["announcements"][0]["id"] == announcement["id"]
    })
    .await;
    let response = client
        .get(format!("http://127.0.0.1:{}/events", c.ports.public))
        .header("host", "status.test")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let mut stream = EventStream {
        response,
        buf: Vec::new(),
    };
    let first = stream.next(SLOW).await.unwrap();
    assert_eq!(first.data["status_etag"], with_notice["status_etag"]);
    assert!(first.id.is_none());
    up.store(true, Ordering::SeqCst);
    let recovered = same_public_summary(&nodes, &client, "recovery", |s| {
        s["overall"] == "operational"
            && s["incidents"]["recent"][0]["id"] == down["incidents"]["active"][0]["id"]
    })
    .await;
    stream
        .until("public recovery", SLOW, &nodes, |s| {
            s.event == "status"
                && s.id.is_none()
                && s.data["status_etag"] == recovered["status_etag"]
        })
        .await;
    let deadline = Instant::now() + SLOW;
    loop {
        let matches: Vec<_> = deliveries
            .lock()
            .unwrap()
            .iter()
            .filter(|d| {
                d.body["announcement_id"] == announcement["id"]
                    && d.body["event"] == "announcement.published"
            })
            .cloned()
            .collect();
        if !matches.is_empty() {
            assert_eq!(matches.len(), 1, "duplicate delivery");
            assert_eq!(matches[0].key.as_deref(), matches[0].body["id"].as_str());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no announcement delivery\n{}",
            nodes
                .iter()
                .map(|n| n.logs())
                .collect::<Vec<_>>()
                .join("\n")
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

/// One frame of `GET /api/v1/events`: an event (`id`, `event`, `data`) or a control event (no
/// id).
#[derive(Clone, Debug)]
struct Sse {
    id: Option<String>,
    event: String,
    data: Value,
}

/// A Server-Sent Events client over reqwest streaming with a bearer token, as the SDK reads the
/// stream.
struct EventStream {
    response: reqwest::Response,
    buf: Vec<u8>,
}

impl EventStream {
    async fn open(node: &Node, topics: &str, last_event_id: Option<&str>) -> EventStream {
        // No overall timeout: the stream lasts; each read below has its own.
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let mut request = client
            .get(format!("{}/api/v1/events?topics={topics}", node.base()))
            .bearer_auth(BOOTSTRAP_TOKEN);
        if let Some(id) = last_event_id {
            request = request.header("Last-Event-ID", id);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200, "{}\n{}", node.name, node.logs());
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        EventStream {
            response,
            buf: Vec::new(),
        }
    }

    /// The next event or control event (keep-alive comments are skipped); `None` if the stream
    /// ended or nothing came within `within`.
    async fn next(&mut self, within: Duration) -> Option<Sse> {
        let deadline = Instant::now() + within;
        loop {
            while let Some(end) = self.buf.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<u8> = self.buf.drain(..end + 2).collect();
                let text = String::from_utf8(frame).unwrap();
                let mut sse = Sse {
                    id: None,
                    event: String::new(),
                    data: Value::Null,
                };
                for line in text.lines() {
                    if let Some(id) = line.strip_prefix("id: ") {
                        sse.id = Some(id.to_string());
                    } else if let Some(event) = line.strip_prefix("event: ") {
                        sse.event = event.to_string();
                    } else if let Some(data) = line.strip_prefix("data: ") {
                        sse.data = serde_json::from_str(data).unwrap();
                    }
                }
                if !sse.event.is_empty() {
                    return Some(sse);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, self.response.chunk()).await {
                Ok(Ok(Some(bytes))) => self.buf.extend_from_slice(&bytes),
                _ => return None,
            }
        }
    }

    /// Reads until `done` holds for an event; every event read (that one included), in order.
    async fn until(
        &mut self,
        what: &str,
        within: Duration,
        nodes: &[&Node],
        done: impl Fn(&Sse) -> bool,
    ) -> Vec<Sse> {
        let deadline = Instant::now() + within;
        let mut seen = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next(left).await {
                Some(sse) => {
                    let finished = done(&sse);
                    seen.push(sse);
                    if finished {
                        return seen;
                    }
                }
                None => panic!(
                    "no {what} within {within:?}; events: {seen:#?}\n{}",
                    nodes
                        .iter()
                        .map(|n| n.logs())
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
            }
        }
    }
}

/// ADR-0020 end to end on real processes: an event stream on B follows a monitor going down,
/// its incident opening and confirming, and, after a reconnect with `Last-Event-ID`, gets what
/// it missed meanwhile first, each event once.
#[tokio::test]
async fn an_event_stream_follows_health_and_incidents() {
    use std::sync::atomic::Ordering;
    let (target_addr, up) = switchable_target().await;
    let (a, b, c, _packages) = three_nodes_with(Node::with_monitoring).await;
    let all = [&a, &b, &c];
    let (status, created) = api(
        &a,
        reqwest::Method::POST,
        "/api/v1/monitors",
        Some(json!({
            "name": "target",
            "interval_seconds": 10,
            "timeout_ms": 2000,
            // Every node checks, so health counts three verdicts (round robin counts one).
            "policy": {"mode": "all_eligible"},
            "check": {"type": "http", "url": format!("http://{target_addr}/health")}
        })),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    let monitor = created["id"].as_str().unwrap().to_string();
    health_converges(&all, &monitor, "operational", 3, SLOW).await;

    let started = Instant::now();
    let mut stream = EventStream::open(&b, "health,incidents", None).await;
    let of_monitor = |e: &Sse| e.data["monitor_id"] == monitor.as_str();

    // The outage: health goes down, then the incident opens and is confirmed.
    up.store(false, Ordering::SeqCst);
    let mut first = stream
        .until("monitor.health down", SLOW, &all, |e| {
            e.event == "monitor.health" && of_monitor(e) && e.data["state"] == "down"
        })
        .await;
    first.extend(
        stream
            .until("a confirmed incident", SLOW, &all, |e| {
                e.event == "incident.changed" && of_monitor(e) && e.data["lifecycle"] == "open"
            })
            .await,
    );
    let incident = first.last().unwrap().data["incident_id"]
        .as_str()
        .unwrap()
        .to_string();
    let kinds: std::collections::BTreeSet<&str> = first
        .iter()
        .filter(|e| e.event == "incident.changed" && e.data["incident_id"] == incident.as_str())
        .flat_map(|e| e.data["new_event_kinds"].as_array().unwrap())
        .filter_map(Value::as_str)
        .collect();
    assert!(
        kinds.contains("detected") && kinds.contains("confirmed"),
        "{kinds:?}: {first:#?}"
    );
    assert!(
        first
            .iter()
            .all(|e| e.id.is_some()
                && matches!(e.event.as_str(), "monitor.health" | "incident.changed")),
        "only events of the topics asked for, no control event: {first:#?}"
    );
    let outage_took = started.elapsed();

    // The client goes away; meanwhile the target recovers and the incident resolves.
    let last = first.last().unwrap().id.clone().unwrap();
    drop(stream);
    up.store(true, Ordering::SeqCst);
    assert_eq!(
        one_incident(&[&b], &monitor, "resolved", SLOW).await,
        incident
    );

    // Reconnecting with the last id replays what was missed first, in order, each once.
    let mut resumed = EventStream::open(&b, "health,incidents", Some(&last)).await;
    let missed = resumed
        .until("the replayed resolve", Duration::from_secs(5), &all, |e| {
            e.event == "incident.changed"
                && e.data["incident_id"] == incident.as_str()
                && e.data["lifecycle"] == "resolved"
        })
        .await;
    assert!(
        missed.iter().all(|e| e.event != "resync"),
        "the id is still in the ring: {missed:#?}"
    );
    assert!(
        missed.iter().any(|e| e.event == "monitor.health"
            && of_monitor(e)
            && e.data["state"] == "operational"),
        "{missed:#?}"
    );
    let seq = |e: &Sse| -> u64 {
        e.id.as_ref()
            .and_then(|id| id.rsplit_once('-'))
            .and_then(|(_, seq)| seq.parse().ok())
            .unwrap()
    };
    let last_seq = seq(first.last().unwrap());
    let replayed: Vec<u64> = missed.iter().map(seq).collect();
    assert!(
        replayed.windows(2).all(|w| w[0] < w[1]) && replayed[0] > last_seq,
        "after {last_seq}, in order: {replayed:?}"
    );
    let before: std::collections::BTreeSet<&Option<String>> = first.iter().map(|e| &e.id).collect();
    assert!(
        missed.iter().all(|e| !before.contains(&e.id)),
        "nothing is sent twice: {missed:#?}"
    );
    println!(
        "event stream on b: outage seen in {outage_took:?}; {} events before the reconnect, {} replayed",
        first.len(),
        missed.len()
    );
}

/// The join token auto-joining nodes present to their sponsors.
const JOIN_TOKEN: &str = "orchestration-test-join-token-0123456789abcdef";

/// What every auto-joining node of one mesh is given: the authority bundle (`meshuptime
/// authority create`, offline) and the join token, as files.
struct Secrets {
    dir: tempfile::TempDir,
    cluster_id: String,
}

impl Secrets {
    fn new() -> Secrets {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("authority.json");
        let run = Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .args(["authority", "create", "--out"])
            .arg(&bundle)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(run.status.success(), "{run:?}");
        std::fs::write(dir.path().join("join.token"), JOIN_TOKEN).unwrap();
        let cluster_id = meshuptime_orchestrator::authority::AuthorityBundle::read(&bundle)
            .unwrap()
            .cluster_id
            .to_string();
        Secrets { dir, cluster_id }
    }

    fn bundle(&self) -> PathBuf {
        self.dir.path().join("authority.json")
    }

    fn token(&self) -> PathBuf {
        self.dir.path().join("join.token")
    }

    /// The `[orchestration]` keys of a node that auto-joins through `sponsors`' enrollment
    /// listeners, presenting the token in `token`; `may_init` lets it found the mesh.
    fn auto_join(&self, token: &Path, sponsors: &[&Node], may_init: bool) -> String {
        let sponsors: Vec<String> = sponsors
            .iter()
            .map(|n| format!("\"127.0.0.1:{}\"", n.ports.enroll))
            .collect();
        format!(
            "authority_bundle_file = \"{bundle}\"\njoin_token_file = \"{token}\"\n\n[orchestration.auto_join]\nsponsors = [{sponsors}]\nmay_init = {may_init}\nretry_ms = 250\n",
            bundle = self.bundle().display(),
            token = token.display(),
            sponsors = sponsors.join(", "),
        )
    }
}

/// A founds the mesh from the bundle: its one sponsor, `absent`, is not running, so no member
/// answers.
async fn found(secrets: &Secrets, absent: &Node) -> Node {
    found_as(Node::new("a"), secrets, absent).await
}

/// `a` founds the mesh from the bundle, as [`found`] describes.
async fn found_as(mut a: Node, secrets: &Secrets, absent: &Node) -> Node {
    a.set_orchestration(secrets.auto_join(&secrets.token(), &[absent], true));
    a.start();
    a.ready(SLOW).await;
    let log = a.serve_log();
    assert!(log.contains("initialized mesh"), "{}", a.logs());
    assert_eq!(a.state()["cluster_id"], secrets.cluster_id.as_str());
    a
}

/// A founded from the bundle; B, which may not found a mesh, auto-joined through A.
async fn auto_mesh() -> (Node, Node, Secrets) {
    let secrets = Secrets::new();
    let mut b = Node::new("b");
    let a = found(&secrets, &b).await;
    b.set_orchestration(secrets.auto_join(&secrets.token(), &[&a], false));
    b.start();
    b.ready(SLOW).await;
    let joined = format!("via 127.0.0.1:{}", a.ports.enroll);
    let log = b.serve_log();
    assert!(
        log.contains("joined mesh") && log.contains(&joined),
        "{}",
        b.logs()
    );
    (a, b, secrets)
}

#[tokio::test]
async fn auto_join_founds_joins_and_spreads_the_authority() {
    let (a, b, secrets) = auto_mesh().await;
    // A founded the bundle's mesh and holds its authority. (`GET /api/v1/mesh` names no
    // cluster: A's state does.)
    assert_eq!(a.state()["cluster_id"], secrets.cluster_id.as_str());
    assert_eq!(mesh_view(&a).await["membership"]["authority"], true);
    // B joined that mesh, and serve gave it the authority from the bundle it mounts.
    assert_eq!(b.state()["cluster_id"], secrets.cluster_id.as_str());
    let view = mesh_view(&b).await;
    assert_eq!(view["local_node_id"], b.state()["node_id"], "{view}");
    assert_eq!(view["membership"]["authority"], true, "{view}");
    // And they replicate.
    let id = a.create_monitor("from-a").await;
    b.sees(&id, SLOW).await.unwrap();
}

#[tokio::test]
async fn auto_join_with_a_wrong_token_fails_fast_and_never_inits() {
    let secrets = Secrets::new();
    let mut c = Node::new("c");
    let a = found(&secrets, &c).await;
    let wrong_token = "not-the-join-token-0123456789abcdefghij";
    let wrong = secrets.dir.path().join("wrong.token");
    std::fs::write(&wrong, wrong_token).unwrap();
    // C may found a mesh, but a member answered: it must stop, not found a second one.
    c.set_orchestration(secrets.auto_join(&wrong, &[&a], true));
    let (status, stderr) = c.serve_until_exit(Duration::from_secs(10));
    assert!(!status.success(), "{stderr}");
    assert!(stderr.contains("invalid-join-token"), "{stderr}");
    let log = c.serve_log();
    assert!(
        !log.contains(wrong_token) && !stderr.contains(wrong_token),
        "the token was printed"
    );
    assert!(!c.data().join("mesh/state.json").exists(), "{}", c.logs());
}

#[tokio::test]
async fn a_member_restarting_alone_never_reinitialises() {
    let (mut a, mut b, _secrets) = auto_mesh().await;
    let before = a.state();
    b.stop();
    a.stop();
    // A may found a mesh and its only sponsor (B) is down, but A is a member: it continues.
    a.start();
    a.ready(SLOW).await;
    let after = a.state();
    assert_eq!(after["node_id"], before["node_id"]);
    assert_eq!(after["cluster_id"], before["cluster_id"]);
    let log = a.serve_log();
    assert!(log.contains("already a member"), "{}", a.logs());
    assert_eq!(log.matches("initialized mesh").count(), 1, "{}", a.logs());
}

/// A join-mode first member (Kubernetes: `mesh.bootstrap.mode: join`, ordinal 0) joins once
/// with its package, then loses its volume. Its package is spent: with no sponsor that refusal
/// stands, and with one it rejoins through the sponsor as a new node.
#[tokio::test]
async fn a_spent_package_falls_back_to_the_sponsors() {
    spent_package_recovery(false).await;
}

#[tokio::test]
async fn a_spent_bound_package_does_not_rekey_its_old_member_on_a_new_volume() {
    spent_package_recovery(true).await;
}

/// Model kube-proxy's UDP Service: each source socket remains mapped to the
/// first backend it saw even after the replacement is published. No timer or
/// manual flush rescues an agent that keeps dialing from that same socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_actor_at_a_stable_service_syncs_without_restarting_healthy_members() {
    use std::collections::HashMap;
    use std::sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    };
    use tokio::net::UdpSocket as Socket;
    let (a, b, secrets) = auto_mesh().await;
    let mut c = Node::new("c");
    let port = free_udp();
    let vip = Arc::new(Socket::bind(("127.0.0.1", port)).await.unwrap());
    let active = Arc::new(AtomicU16::new(c.ports.gossip));
    let backend = active.clone();
    let relay = tokio::spawn(async move {
        let mut flows = HashMap::new();
        let mut replies = tokio::task::JoinSet::new();
        let mut data = vec![0; 65536];
        loop {
            let (len, client) = vip.recv_from(&mut data).await.unwrap();
            let socket = match flows.entry(client) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let socket = Arc::new(Socket::bind(("127.0.0.1", 0)).await.unwrap());
                    socket
                        .connect(("127.0.0.1", backend.load(Ordering::SeqCst)))
                        .await
                        .unwrap();
                    let from = socket.clone();
                    let vip = vip.clone();
                    replies.spawn(async move {
                        let mut data = vec![0; 65536];
                        loop {
                            if let Ok(n) = from.recv(&mut data).await {
                                let _ = vip.send_to(&data[..n], client).await;
                            }
                        }
                    });
                    entry.insert(socket)
                }
            };
            let _ = socket.send(&data[..len]).await;
        }
    });
    let config = format!(
        "gossip_advertise = \"127.0.0.1:{port}\"\n{}",
        secrets.auto_join(&secrets.token(), &[&a], false)
    );
    c.set_orchestration(config.clone());
    c.start();
    c.ready(SLOW).await;
    let before = c.create_monitor("before-replacement").await;
    b.sees(&before, SLOW).await.unwrap();
    let old_id = c.state()["node_id"].clone();
    let pids = (a.agent_pid().unwrap(), b.agent_pid().unwrap());
    let mut replacement = Node::new("c");
    replacement.ports.peer = c.ports.peer;
    replacement.ports.enroll = c.ports.enroll;
    drop(c);
    active.store(replacement.ports.gossip, Ordering::SeqCst);
    replacement.set_orchestration(config);
    let start = Instant::now();
    replacement.start();
    replacement.ready(Duration::from_secs(110)).await;
    assert!(
        replacement
            .serve_log()
            .contains("warm-up complete: initial sync observed")
    );
    assert!(!replacement.serve_log().contains("warm-up timed out"));
    assert_ne!(replacement.state()["node_id"], old_id);
    replacement.sees(&before, SLOW).await.unwrap();
    let after = replacement.create_monitor("after-replacement").await;
    a.sees(&after, SLOW).await.unwrap();
    b.sees(&after, SLOW).await.unwrap();
    assert_eq!(pids, (a.agent_pid().unwrap(), b.agent_pid().unwrap()));
    println!(
        "replacement verified sync and replicated in {:?}",
        start.elapsed()
    );
    relay.abort();
}

async fn spent_package_recovery(bound: bool) {
    let secrets = Secrets::new();
    let mut c = Node::new("c");
    let a = found(&secrets, &c).await;
    let package = secrets.dir.path().join("c.package");
    if bound {
        a.cli(&[
            "node",
            "enroll",
            "--name",
            "c",
            "--node-id",
            &uuid::Uuid::now_v7().to_string(),
            "--out",
            package.to_str().unwrap(),
        ]);
    } else {
        a.enroll("c", &package);
    }
    let with_package = |sponsors: &[&Node]| {
        format!(
            "{}package_file = \"{}\"\n",
            secrets.auto_join(&secrets.token(), sponsors, false),
            package.display()
        )
    };
    c.set_orchestration(with_package(&[]));
    c.start();
    c.ready(SLOW).await;
    let via_package = format!("via {}", package.display());
    assert!(c.serve_log().contains(&via_package), "{}", c.logs());
    let before = c.state();

    // The volume is lost: the package it holds is spent.
    c.stop();
    std::fs::remove_dir_all(c.data()).unwrap();
    let (status, stderr) = c.serve_until_exit(Duration::from_secs(30));
    assert!(!status.success(), "{stderr}");
    assert!(stderr.contains("enrollment-invalid"), "{stderr}");
    assert!(!c.data().join("mesh/state.json").exists(), "{}", c.logs());

    c.set_orchestration(with_package(&[&a]));
    c.start();
    c.ready(SLOW).await;
    let log = c.serve_log();
    assert!(
        log.contains("the enrollment package is spent"),
        "{}",
        c.logs()
    );
    assert!(
        log.contains(&format!("via 127.0.0.1:{}", a.ports.enroll)),
        "{}",
        c.logs()
    );
    let after = c.state();
    assert_eq!(after["cluster_id"], secrets.cluster_id.as_str());
    assert_ne!(after["node_id"], before["node_id"], "a new node");
    let id = a.create_monitor("after-the-rejoin").await;
    c.sees(&id, SLOW).await.unwrap();
    let (status, system) = api(&c, reqwest::Method::GET, "/api/v1/system", None).await;
    assert_eq!(status, 200, "{system}");
    assert_eq!(system["cluster_id"], after["cluster_id"]);
}

/// The bootstrap token across a live mesh (first-run setup, design §§ 2–3): the token the
/// founder generates and logs, `/setup` through a joiner, and a revoked file token across a
/// restart.
mod bootstrap {
    use super::*;
    use reqwest::Method;

    /// How long a credential write may take to reach every node.
    const REPLICATION: Duration = Duration::from_secs(60);
    /// What a node with the file mounted logs once it finds the file's row revoked.
    const IGNORED: &str = "the configured bootstrap token was revoked; it is ignored";
    /// What it logs once it finds the file's row live.
    const ENABLED: &str = "the bootstrap admin token from auth.bootstrap_token_file is enabled";

    async fn session(node: &Node, bearer: &str) -> (u16, Value) {
        api_as(node, bearer, Method::GET, "/api/v1/auth/session", None).await
    }

    /// Waits until `bearer` gets `status` from `node`'s session endpoint (one try when
    /// `within` is zero): the body.
    async fn session_until(node: &Node, bearer: &str, status: u16, within: Duration) -> Value {
        let deadline = Instant::now() + within;
        loop {
            let (got, body) = session(node, bearer).await;
            if got == status {
                return body;
            }
            assert!(
                Instant::now() < deadline,
                "{}: {got} {body}, not {status}\n{}",
                node.name,
                node.logs()
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// The session describes the bootstrap credential `id`.
    fn assert_bootstrap(session: &Value, id: &str) {
        assert_eq!(session["via"], "bootstrap_token", "{session}");
        assert_eq!(session["principal"]["kind"], "bootstrap", "{session}");
        assert_eq!(session["credential_id"], id, "{session}");
    }

    /// A founds the mesh with no bootstrap file and logs the token it generates; then each of
    /// `joiners`, without a file either, auto-joins through A. A's token: plaintext and id.
    async fn generated_mesh(joiners: &[&str]) -> (Node, Vec<Node>, Secrets, (String, String)) {
        let secrets = Secrets::new();
        let mut joined: Vec<Node> = joiners
            .iter()
            .map(|name| Node::without_bootstrap_file(name))
            .collect();
        let a = found_as(Node::without_bootstrap_file("a"), &secrets, &joined[0]).await;
        let generated = a.generated_bootstrap_token(SLOW).await;
        for node in &mut joined {
            node.set_orchestration(secrets.auto_join(&secrets.token(), &[&a], false));
            node.start();
            node.ready(SLOW).await;
        }
        (a, joined, secrets, generated)
    }

    #[tokio::test]
    async fn generated_bootstrap_token_is_logged_on_founder_and_accepted_by_joiner() {
        let (a, joined, _secrets, (token, id)) = generated_mesh(&["b", "c"]).await;
        let [b, c] = joined.as_slice() else {
            unreachable!()
        };
        assert!(token.starts_with("mub_"), "{token}");
        assert!(
            a.serve_log()
                .contains(&format!("DELETE /api/v1/tokens/{id}")),
            "{}",
            a.logs()
        );
        // The founder stored it before logging it; the joiners receive the row.
        assert_bootstrap(&session_until(&a, &token, 200, Duration::ZERO).await, &id);
        assert_bootstrap(&session_until(b, &token, 200, REPLICATION).await, &id);
        assert_bootstrap(&session_until(c, &token, 200, REPLICATION).await, &id);
        // Logged once, by the founder alone.
        assert_eq!(a.serve_log().matches(&token).count(), 1, "{}", a.logs());
        for node in [b, c] {
            let logs = node.all_logs();
            assert!(
                !logs.contains(&token) && !logs.contains("mub_"),
                "{} logged a bootstrap token\n{}",
                node.name,
                node.logs()
            );
            assert!(node.logged_bootstrap_tokens().is_empty());
        }
    }

    #[tokio::test]
    async fn setup_via_joiner_revokes_mesh_wide() {
        let (a, joined, _secrets, (token, id)) = generated_mesh(&["b"]).await;
        let b = &joined[0];
        session_until(b, &token, 200, REPLICATION).await;

        // The operator runs setup on B's console.
        let created = http()
            .post(format!("{}/api/v1/setup", b.base()))
            .bearer_auth(&token)
            .json(&json!({"username": "root", "display_name": "Root Admin"}))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), 201);
        assert_eq!(created.headers()["cache-control"], "no-store");
        let body: Value = created.json().await.unwrap();
        assert_eq!(body["user"]["role"], "admin", "{body}");
        let root = body["user"]["id"].as_str().unwrap().to_string();
        let link = body["enrollment"]["token"].as_str().unwrap();
        assert!(link.starts_with("mue_"), "{body}");

        // No passkey is enrolled yet, so the token still works on every node.
        for node in [&a, b] {
            assert_bootstrap(&session_until(node, &token, 200, Duration::ZERO).await, &id);
        }
        // The administrator reaches A, where setup resumes it (a reloaded tab on another node).
        let deadline = Instant::now() + REPLICATION;
        loop {
            let (status, users) = api_as(&a, &token, Method::GET, "/api/v1/users", None).await;
            assert_eq!(status, 200, "{users}");
            if users["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|u| u["id"] == root.as_str())
            {
                break;
            }
            assert!(Instant::now() < deadline, "{users}\n{}", a.logs());
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let resume = json!({"username": "root"});
        let (status, resumed) = api_as(
            &a,
            &token,
            Method::POST,
            "/api/v1/setup",
            Some(resume.clone()),
        )
        .await;
        assert_eq!(status, 201, "{resumed}");
        assert_eq!(resumed["user"]["id"], root.as_str(), "{resumed}");

        // Finishing the passkey ceremony needs a browser: revoke the token on B instead, the
        // way headless setup ends.
        let (status, body) = api_as(
            b,
            &token,
            Method::DELETE,
            &format!("/api/v1/tokens/{id}"),
            None,
        )
        .await;
        assert_eq!(status, 204, "{body}");
        session_until(b, &token, 401, Duration::ZERO).await;
        // The revocation replicates: A refuses the token too, setup included.
        session_until(&a, &token, 401, REPLICATION).await;
        let (status, refused) =
            api_as(&a, &token, Method::POST, "/api/v1/setup", Some(resume)).await;
        assert_eq!(status, 401, "{refused}");
        assert_eq!(refused["code"], "bootstrap-invalid", "{refused}");
    }

    #[tokio::test]
    async fn file_token_stays_revoked_after_restart() {
        // Both nodes mount the file: A stored its row at once, B after its sync.
        let (mut a, b, _secrets) = auto_mesh().await;
        let live = session_until(&b, BOOTSTRAP_TOKEN, 200, REPLICATION).await;
        let id = live["credential_id"].as_str().unwrap().to_string();
        assert_bootstrap(
            &session_until(&a, BOOTSTRAP_TOKEN, 200, Duration::ZERO).await,
            &id,
        );

        let (status, body) = api_as(
            &b,
            BOOTSTRAP_TOKEN,
            Method::DELETE,
            &format!("/api/v1/tokens/{id}"),
            None,
        )
        .await;
        assert_eq!(status, 204, "{body}");
        session_until(&a, BOOTSTRAP_TOKEN, 401, REPLICATION).await;
        assert!(!a.serve_log().contains(IGNORED), "{}", a.logs());
        // A stored the row while it was live, and said once that the token is enabled.
        assert_eq!(a.serve_log().matches(ENABLED).count(), 1, "{}", a.logs());

        // A restarts with the file still mounted and its database intact: it finds the revoked
        // row, says it ignores the file, and stores nothing over it. The token is refused
        // throughout, and the restart no longer says it is enabled.
        a.stop();
        let earlier = a.serve_log().len();
        a.start();
        a.ready(SLOW).await;
        let deadline = Instant::now() + SLOW;
        while !a.serve_log().contains(IGNORED) {
            let (status, body) = session(&a, BOOTSTRAP_TOKEN).await;
            assert_eq!(status, 401, "the restart revived it: {body}\n{}", a.logs());
            assert!(Instant::now() < deadline, "{}", a.logs());
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let restart = a.serve_log().split_off(earlier);
        assert!(!restart.contains(ENABLED), "{restart}");
        for node in [&a, &b] {
            let (status, body) = session(node, BOOTSTRAP_TOKEN).await;
            assert_eq!(status, 401, "{}: {body}\n{}", node.name, node.logs());
        }
    }
}
