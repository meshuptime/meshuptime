//! A handle on an orchestrated Docker mesh, driven through `cargo xtask cluster` so the tests
//! exercise exactly the operator flow: init on node-a, enroll and join for the others.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn run(command: &mut Command, what: &str) -> Result<String> {
    let out = command
        .output()
        .with_context(|| format!("running {what}"))?;
    if !out.status.success() {
        bail!(
            "{what}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn xtask(args: &[&str]) -> Result<String> {
    run(
        Command::new("cargo")
            .args(["run", "-q", "-p", "xtask", "--"])
            .args(args)
            .current_dir(repo()),
        &format!("xtask {args:?}"),
    )
}

/// A running mesh; dropping it removes its containers and volumes.
pub struct Mesh {
    pub nodes: usize,
    project: String,
    image: String,
    subnet: String,
}

impl Drop for Mesh {
    fn drop(&mut self) {
        if std::env::var_os("MESHUPTIME_DISTRIBUTED_KEEP").is_none() {
            let _ = xtask(&["cluster", "down", "--volumes", "--project", &self.project]);
        } else {
            eprintln!("Retained Compose project {}", self.project);
        }
    }
}

pub const TOKEN_FILE: &str = "bootstrap.token";

impl Mesh {
    pub async fn up(nodes: usize) -> Result<Mesh> {
        let n = nodes.to_string();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let mesh = Mesh {
            nodes,
            project: format!("mutest-{}-{nonce:x}", std::process::id()),
            subnet: std::env::var("MESHUPTIME_DISTRIBUTED_SUBNET_OCTET")
                .unwrap_or_else(|_| (2 + nonce % 252).to_string()),
            image: std::env::var("MESHUPTIME_DISTRIBUTED_IMAGE")
                .unwrap_or_else(|_| "meshuptime/node:dev".into()),
        };
        xtask(&[
            "cluster",
            "up",
            "--nodes",
            &n,
            "--project",
            &mesh.project,
            "--image",
            &mesh.image,
            "--subnet-octet",
            &mesh.subnet,
        ])?;
        // Ready means the API can serve requests, not that the credential has replicated.
        // Establish this precondition while the mesh is healthy, before any partition scenario.
        let token = mesh.token();
        anyhow::ensure!(!token.is_empty(), "missing distributed-test token");
        let http = http();
        tokio::time::timeout(Duration::from_secs(240), async {
            for node in ('a'..='d').take(nodes) {
                let url = format!("{}/api/v1/auth/session", mesh.base(node)?);
                loop {
                    if let Ok(r) = http.get(&url).bearer_auth(&token).send().await
                        && r.status().is_success()
                        && let Ok(session) = r.json::<Value>().await
                        && session["principal"]["kind"] == "bootstrap"
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            anyhow::Ok(())
        })
        .await
        .context("bootstrap authentication did not converge on every node")??;
        Ok(mesh)
    }

    fn dir(&self) -> PathBuf {
        repo().join("target/mesh").join(&self.project)
    }

    fn compose(&self) -> Command {
        let mut c = Command::new("docker");
        c.arg("compose")
            .args(["--project-name", &self.project, "--env-file"])
            .arg(self.dir().join(".env"))
            .arg("-f")
            .arg(repo().join("deploy/compose/mesh.yml"))
            .args(["--profile", "b", "--profile", "c", "--profile", "d"]);
        c
    }

    pub fn token(&self) -> String {
        std::fs::read_to_string(self.dir().join(TOKEN_FILE))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    pub fn base(&self, node: char) -> Result<String> {
        let out = run(
            self.compose()
                .args(["port", &format!("node-{node}"), "8080"]),
            "compose port",
        )?;
        let port = out.rsplit(':').next().context("no port")?;
        Ok(format!("http://127.0.0.1:{port}"))
    }

    pub fn stop(&self, node: char) -> Result<()> {
        run(
            self.compose().args(["stop", &format!("node-{node}")]),
            "compose stop",
        )
        .map(|_| ())
    }

    pub fn start(&self, node: char) -> Result<()> {
        run(
            self.compose().args(["start", &format!("node-{node}")]),
            "compose start",
        )
        .map(|_| ())
    }

    /// Recreate only this project's member at a new bridge address, keeping its data volume.
    pub fn move_member(&self, node: char) -> Result<String> {
        let var = format!("NODE_{}_IP", node.to_ascii_uppercase());
        let env_file = self.dir().join(".env");
        let env = std::fs::read_to_string(&env_file)?;
        let old = env
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{var}=")))
            .context("member address missing from compose environment")?;
        let new = format!("10.88.{}.113", self.subnet);
        let cfg_file = self.dir().join(node.to_string()).join("config.toml");
        let cfg = std::fs::read_to_string(&cfg_file)?;
        let advertised = format!("advertise_host = \"{old}\"");
        anyhow::ensure!(
            cfg.contains(&advertised) && old != new,
            "unexpected member config"
        );
        self.stop(node)?;
        std::fs::write(
            cfg_file,
            cfg.replace(&advertised, &format!("advertise_host = \"{new}\"")),
        )?;
        std::fs::write(
            env_file,
            env.replace(&format!("{var}={old}\n"), &format!("{var}={new}\n")),
        )?;
        run(
            self.compose()
                .args(["up", "-d", "--no-deps", &format!("node-{node}")]),
            "moving member",
        )?;
        Ok(new)
    }

    fn observe(&self, node: char, file: &str, name: &str) -> Result<String> {
        let path = self.dir().join(node.to_string()).join(name);
        run(
            Command::new("docker")
                .args([
                    "cp",
                    &format!("{}-node-{node}-1:/var/lib/meshuptime/{file}", self.project),
                ])
                .arg(&path),
            "reading member state",
        )?;
        Ok(std::fs::read_to_string(path)?)
    }

    /// Inspect the non-secret controller state and the receipt local to the database itself.
    pub fn state(&self, node: char) -> Result<Value> {
        Ok(serde_json::from_str(&self.observe(
            node,
            "mesh/state.json",
            "observed-state.json",
        )?)?)
    }

    pub fn verified_actor(&self, node: char) -> Result<String> {
        self.observe(node, "verified-sync.actor", "observed-sync.actor")
    }

    /// Simulate loss of just the database. The stopped test member's old database stays intact.
    pub fn set_database_aside(&self, node: char) -> Result<()> {
        let container = format!("{}-node-{node}-1", self.project);
        let running = run(
            Command::new("docker").args(["inspect", "-f", "{{.State.Running}}", &container]),
            "checking stopped member",
        )?;
        anyhow::ensure!(
            running == "false",
            "must stop the member before setting its database aside"
        );
        run(
            Command::new("docker").args([
                "run", "--rm", "--network", "none", "--cap-drop=ALL", "--user", "65532:65532",
                "--volumes-from", &container, "meshuptime/netem:dev",
                "set -eu; cd /var/lib/meshuptime/corrosion; test -f db/state.db; test ! -e db.before-wipe; mv db db.before-wipe; mkdir -m 700 db",
            ]),
            "setting aside the stopped database",
        )?;
        Ok(())
    }

    /// Exercise the pinned agent's snapshot tools on this member. The restore targets a
    /// fresh database directory; set_database_aside first preserves the stopped original.
    pub fn snapshot(&self, node: char, restore: bool) -> Result<()> {
        const CONFIG: &str = "/var/lib/meshuptime/corrosion/config.toml";
        const BACKUP: &str = "/var/lib/meshuptime/recovery-check.snapshot";
        const TMPDIR: &str = "TMPDIR=/var/lib/meshuptime/corrosion/tmp";
        let container = format!("{}-node-{node}-1", self.project);
        if restore {
            self.set_database_aside(node)?;
            run(
                Command::new("docker").args([
                    "run",
                    "--rm",
                    "--network",
                    "none",
                    "--read-only",
                    "--cap-drop=ALL",
                    "--env",
                    TMPDIR,
                    "--volumes-from",
                    &container,
                    "--entrypoint",
                    "/usr/local/bin/corrosion",
                    &self.image,
                    "-c",
                    CONFIG,
                    "restore",
                    BACKUP,
                ]),
                "restoring the snapshot with the agent offline",
            )?;
        } else {
            run(
                Command::new("docker").args([
                    "exec",
                    "--env",
                    TMPDIR,
                    &container,
                    "/usr/local/bin/corrosion",
                    "-c",
                    CONFIG,
                    "backup",
                    BACKUP,
                ]),
                "backing up the live agent",
            )?;
        }
        Ok(())
    }

    /// Suspend or terminate only the agent in this test container, leaving its app process alive.
    pub fn signal_agent(&self, node: char, pid: u64, signal: &str) -> Result<()> {
        anyhow::ensure!(matches!(signal, "STOP" | "KILL"));
        run(
            Command::new("docker").args([
                "run",
                "--rm",
                "--network",
                "none",
                "--cap-drop=ALL",
                "--user",
                "65532:65532",
                "--pid",
                &format!("container:{}-node-{node}-1", self.project),
                "meshuptime/netem:dev",
                "test \"$(cat /proc/$1/comm)\" = corrosion && kill -$2 \"$1\"",
                "signal-agent",
                &pid.to_string(),
                signal,
            ]),
            "signalling the test agent",
        )?;
        Ok(())
    }

    /// Admit only the new member. Do not regenerate healthy members' packages or wait for
    /// readiness here: the caller can observe the warm-up gate.
    pub fn admit(&self, member: char, node: char) -> Result<()> {
        let cluster = xtask::cluster::Cluster::new(&repo(), &self.project, self.subnet.parse()?);
        cluster.enroll(member, node)?;
        cluster.start(node)
    }

    pub fn partition(&self, node: char, db: bool, app: bool) -> Result<()> {
        let n = node.to_string();
        let mut args = vec![
            "cluster",
            "partition",
            n.as_str(),
            "--project",
            &self.project,
        ];
        if db {
            args.push("--db");
        }
        if app {
            args.push("--app");
        }
        xtask(&args).map(|_| ())
    }

    pub fn heal(&self, node: char) -> Result<()> {
        let n = node.to_string();
        xtask(&["cluster", "heal", &n, "--project", &self.project]).map(|_| ())
    }

    /// Shape traffic in a single test node's namespace. `add` fails if another
    /// qdisc owns eth0; cleanup addresses only the handle installed by the test.
    pub fn shape_link(&self, node: char, impaired: bool) -> Result<()> {
        let script = if impaired {
            "tc qdisc add dev eth0 root handle 4711: netem delay 80ms 10ms loss 5% && tc qdisc show dev eth0 | grep -F 'netem 4711:'"
        } else {
            "tc qdisc del dev eth0 root handle 4711:"
        };
        run(
            Command::new("docker").args([
                "run",
                "--rm",
                "--cap-add=NET_ADMIN",
                "--network",
                &format!("container:{}-node-{node}-1", self.project),
                "meshuptime/netem:dev",
                script,
            ]),
            "shaping the isolated node link",
        )?;
        Ok(())
    }

    /// The pid of the node's Corrosion agent, from its pidfile.
    pub fn agent_pid(&self, node: char) -> Option<u64> {
        let out = Command::new("docker")
            .args([
                "cp",
                &format!(
                    "{}-node-{node}-1:/var/lib/meshuptime/corrosion/corrosion.pid",
                    self.project
                ),
                "-",
            ])
            .output()
            .ok()?;
        // `docker cp … -` writes a tar stream; the JSON sits inside it.
        let text = String::from_utf8_lossy(&out.stdout);
        let start = text.find("{\"pid\"")?;
        let end = text[start..].find('}')? + start + 1;
        serde_json::from_str::<Value>(&text[start..end]).ok()?["pid"].as_u64()
    }

    pub fn logs(&self, node: char) -> String {
        Command::new("docker")
            .args([
                "logs",
                "--tail",
                "80",
                &format!("{}-node-{node}-1", self.project),
            ])
            .output()
            .map(|o| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
            })
            .unwrap_or_default()
    }
}

pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default()
}

pub async fn create_monitor(base: &str, token: &str, name: &str) -> Result<String> {
    let response = http()
        .post(format!("{base}/api/v1/monitors"))
        .bearer_auth(token)
        .json(&json!({
            "name": name,
            "interval_seconds": 60,
            "timeout_ms": 5000,
            "check": {"type": "http", "url": "https://example.com/health"}
        }))
        .send()
        .await?;
    if response.status() != 201 {
        bail!(
            "create on {base}: {}",
            response.text().await.unwrap_or_default()
        );
    }
    let body: Value = response.json().await?;
    Ok(body["id"].as_str().unwrap_or_default().to_string())
}

/// Waits until `base` serves monitor `id`; how long it took.
pub async fn sees(base: &str, token: &str, id: &str, within: Duration) -> Result<Duration> {
    let started = Instant::now();
    while started.elapsed() < within {
        let ok = http()
            .get(format!("{base}/api/v1/monitors/{id}"))
            .bearer_auth(token)
            .send()
            .await
            .is_ok_and(|r| r.status() == 200);
        if ok {
            return Ok(started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("{base} never served {id} within {within:?}")
}

pub async fn ready(base: &str, within: Duration) -> Result<()> {
    let started = Instant::now();
    while started.elapsed() < within {
        if http()
            .get(format!("{base}/readyz"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("{base} not ready within {within:?}")
}
