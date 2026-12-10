//! `cargo xtask cluster …`: an orchestrated mesh on Docker (deploy/compose/mesh.yml).
//!
//! `up` runs the operator flow the spec asks for: node-a runs `serve --init`; for each later
//! node a package is created on a running member (`meshuptime node enroll`, C's on B so that
//! enrollment is relayed to the authority) and the node runs `serve --join`.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const IMAGE: &str = "meshuptime/node:dev";
pub const NETEM_IMAGE: &str = "meshuptime/netem:dev";
const NODES: [char; 4] = ['a', 'b', 'c', 'd'];

/// One compose project: its name, generated directory and addresses.
#[derive(Clone, Debug)]
pub struct Cluster {
    pub project: String,
    pub dir: PathBuf,
    pub compose_file: PathBuf,
    /// The third octet of the subnet: 10.88.<n>.0/24.
    pub subnet_octet: u8,
}

fn run(command: &mut Command, what: &str) -> Result<String> {
    let out = command
        .output()
        .with_context(|| format!("running {what}"))?;
    if !out.status.success() {
        bail!(
            "{what} failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `bytes` random bytes from the kernel's CSPRNG, hex-encoded.
pub fn random_hex(bytes: usize) -> Result<String> {
    use std::io::Read as _;
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(hex::encode(buf))
}

impl Cluster {
    pub fn new(root: &Path, project: &str, subnet_octet: u8) -> Cluster {
        Cluster {
            project: project.to_string(),
            dir: root.join("target/mesh").join(project),
            compose_file: root.join("deploy/compose/mesh.yml"),
            subnet_octet,
        }
    }

    pub fn ip(&self, node: char) -> String {
        let index = NODES.iter().position(|n| *n == node).unwrap_or(0) as u8;
        format!("10.88.{}.{}", self.subnet_octet, 11 + index)
    }

    fn env_file(&self) -> PathBuf {
        self.dir.join(".env")
    }

    /// `docker compose` for this project, with every profile it needs.
    pub fn compose(&self, profiles: &[char]) -> Command {
        let mut command = Command::new("docker");
        command
            .arg("compose")
            .arg("--project-name")
            .arg(&self.project)
            .arg("--env-file")
            .arg(self.env_file())
            .arg("-f")
            .arg(&self.compose_file);
        for p in profiles {
            command.arg("--profile").arg(p.to_string());
        }
        command
    }

    /// Writes the per-node configurations, the bootstrap token and the compose environment.
    pub fn generate(&self, image: &str) -> Result<()> {
        self.generate_with_workload(image, 2000, true)
    }

    /// Benchmark meshes use the same enrollment flow with probes off and an explicit heartbeat.
    pub fn generate_with_workload(
        &self,
        image: &str,
        heartbeat_ms: u64,
        probes: bool,
    ) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let token_path = self.dir.join("bootstrap.token");
        if !token_path.exists() {
            std::fs::write(&token_path, random_hex(32)?)?;
        }
        let mut env = format!(
            "COMPOSE_PROJECT_NAME={}\nMESH_DIR={}\nMESHUPTIME_NODE_IMAGE={image}\nMESH_SUBNET=10.88.{}.0/24\n",
            self.project,
            self.dir.display(),
            self.subnet_octet
        );
        for node in NODES {
            env.push_str(&format!(
                "NODE_{}_IP={}\n",
                node.to_ascii_uppercase(),
                self.ip(node)
            ));
            let node_dir = self.dir.join(node.to_string());
            std::fs::create_dir_all(&node_dir)?;
            std::fs::write(
                node_dir.join("config.toml"),
                self.config(node, heartbeat_ms, probes),
            )?;
            let package = node_dir.join("enrollment.package");
            if node != 'a' && !package.exists() {
                // A placeholder so the bind mount is a file; replaced before the node starts.
                std::fs::write(&package, "")?;
            }
        }
        std::fs::write(self.env_file(), env)?;
        Ok(())
    }

    fn config(&self, node: char, heartbeat_ms: u64, probes: bool) -> String {
        format!(
            r#"[node]
name = "node-{node}"
region = "local"
data_dir = "/var/lib/meshuptime"

[http]
listen = "0.0.0.0:8080"

[metrics]
listen = "0.0.0.0:9464"

[auth]
bootstrap_token_file = "/run/secrets/bootstrap.token"

[monitoring]
enabled = {probes}

[mesh]
mode = "mesh"
heartbeat_interval_ms = {heartbeat_ms}
warmup_timeout_ms = 30000

[orchestration]
advertise_host = "{ip}"
interval_ms = 3000
isolation_after_ms = 15000
restart_interval_ms = 20000
"#,
            ip = self.ip(node)
        )
    }

    pub fn container(&self, node: char) -> String {
        format!("{}-node-{node}-1", self.project)
    }

    /// The host port publishing `node`'s API.
    pub fn api_port(&self, node: char) -> Result<u16> {
        let out = run(
            self.compose(&NODES)
                .args(["port", &format!("node-{node}"), "8080"]),
            "docker compose port",
        )?;
        out.rsplit(':')
            .next()
            .and_then(|p| p.parse().ok())
            .with_context(|| format!("no published API port for node-{node}: {out:?}"))
    }

    pub fn wait_ready(&self, node: char, within: Duration) -> Result<()> {
        let deadline = Instant::now() + within;
        loop {
            if let Ok(port) = self.api_port(node) {
                let ok = Command::new("curl")
                    .args(["-fsS", "-o", "/dev/null", "--max-time", "2"])
                    .arg(format!("http://127.0.0.1:{port}/readyz"))
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                let logs = Command::new("docker")
                    .args(["logs", "--tail", "60", &self.container(node)])
                    .output()
                    .map(|o| {
                        format!(
                            "{}{}",
                            String::from_utf8_lossy(&o.stdout),
                            String::from_utf8_lossy(&o.stderr)
                        )
                    })
                    .unwrap_or_default();
                bail!("node-{node} not ready within {within:?}\n{logs}");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Creates an enrollment package for `node` on `member` and copies it into place.
    pub fn enroll(&self, member: char, node: char) -> Result<()> {
        let inside = format!("/var/lib/meshuptime/node-{node}.package");
        run(
            self.compose(&NODES).args([
                "exec",
                "-T",
                &format!("node-{member}"),
                "/usr/local/bin/meshuptime",
                "node",
                "enroll",
                "--name",
                &format!("node-{node}"),
                "--out",
                &inside,
                "--config",
                "/etc/meshuptime/config.toml",
            ]),
            "meshuptime node enroll",
        )?;
        let target = self.dir.join(node.to_string()).join("enrollment.package");
        run(
            Command::new("docker")
                .arg("cp")
                .arg(format!("{}:{inside}", self.container(member)))
                .arg(&target),
            "docker cp",
        )?;
        Ok(())
    }

    pub fn start(&self, node: char) -> Result<()> {
        run(
            self.compose(&NODES)
                .args(["up", "-d", &format!("node-{node}")]),
            "docker compose up",
        )
        .map(|_| ())
    }

    /// The whole flow: a initializes; b joins with a package from a; c with one from b.
    pub fn up(&self, image: &str, nodes: usize) -> Result<()> {
        self.generate(image)?;
        self.start_members(nodes)
    }

    pub fn start_members(&self, nodes: usize) -> Result<()> {
        self.start('a')?;
        self.wait_ready('a', Duration::from_secs(180))?;
        let sponsors = [('b', 'a'), ('c', 'b'), ('d', 'a')];
        for (node, member) in sponsors.into_iter().take(nodes.saturating_sub(1)) {
            self.enroll(member, node)?;
            self.start(node)?;
            self.wait_ready(node, Duration::from_secs(180))?;
        }
        Ok(())
    }

    pub fn down(&self, volumes: bool) -> Result<()> {
        let mut command = self.compose(&NODES);
        command.arg("down").arg("--remove-orphans");
        if volumes {
            command.arg("--volumes");
        }
        run(&mut command, "docker compose down").map(|_| ())
    }

    /// Drops this node's database gossip (UDP 8787), peer protocol (TCP 8790–8791), or both, in
    /// its own network namespace. A dedicated chain, so healing removes exactly what was added.
    pub fn partition(&self, node: char, db: bool, app: bool) -> Result<()> {
        let mut rules = vec!["iptables -N MU-PART 2>/dev/null || true".to_string()];
        if db {
            rules.push("iptables -A MU-PART -p udp --dport 8787 -j DROP".into());
            rules.push("iptables -A MU-PART -p udp --sport 8787 -j DROP".into());
        }
        if app {
            for port in [8790, 8791] {
                rules.push(format!("iptables -A MU-PART -p tcp --dport {port} -j DROP"));
                rules.push(format!("iptables -A MU-PART -p tcp --sport {port} -j DROP"));
            }
        }
        rules.push(
            "iptables -C INPUT -j MU-PART 2>/dev/null || iptables -I INPUT -j MU-PART".into(),
        );
        rules.push(
            "iptables -C OUTPUT -j MU-PART 2>/dev/null || iptables -I OUTPUT -j MU-PART".into(),
        );
        self.netem(node, &rules.join(" && "))
    }

    pub fn heal(&self, node: char) -> Result<()> {
        self.netem(
            node,
            "iptables -D INPUT -j MU-PART 2>/dev/null; iptables -D OUTPUT -j MU-PART 2>/dev/null; iptables -F MU-PART 2>/dev/null; iptables -X MU-PART 2>/dev/null; true",
        )
    }

    fn netem(&self, node: char, script: &str) -> Result<()> {
        run(
            Command::new("docker").args([
                "run",
                "--rm",
                "--network",
                &format!("container:{}", self.container(node)),
                "--cap-add",
                "NET_ADMIN",
                NETEM_IMAGE,
                script,
            ]),
            "netem",
        )
        .map(|_| ())
    }
}

pub const NODE_DOCKERFILE: &str = "deploy/docker/node.Dockerfile";
const NETEM_DOCKERFILE: &str = "deploy/docker/netem.Dockerfile";

/// `cargo xtask image`: builds the node and netem images for the host architecture.
pub fn build_images(root: &Path) -> Result<()> {
    for (dockerfile, tag) in [(NODE_DOCKERFILE, IMAGE), (NETEM_DOCKERFILE, NETEM_IMAGE)] {
        let status = build_command(root, dockerfile, tag)
            .status()
            .context("running docker buildx")?;
        if !status.success() {
            bail!("building {tag} failed");
        }
    }
    Ok(())
}

/// Builds one image without printing its progress; the build log is the error on failure.
pub fn build_image_quietly(root: &Path, dockerfile: &str, tag: &str) -> Result<()> {
    let out = build_command(root, dockerfile, tag)
        .output()
        .context("running docker buildx")?;
    if !out.status.success() {
        let log = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = log.lines().rev().take(40).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        bail!("building {tag} failed:\n{}", tail.join("\n"));
    }
    Ok(())
}

fn build_command(root: &Path, dockerfile: &str, tag: &str) -> Command {
    let mut command = Command::new("docker");
    command
        .args([
            "buildx", "build", "--load", "-f", dockerfile, "-t", tag, ".",
        ])
        .current_dir(root);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_configs_follow_the_project() {
        let c = Cluster::new(Path::new("/r"), "mutest", 7);
        assert_eq!(c.ip('a'), "10.88.7.11");
        assert_eq!(c.ip('c'), "10.88.7.13");
        assert_eq!(c.container('b'), "mutest-node-b-1");
        let config = c.config('b', 2000, true);
        assert!(
            config.contains("advertise_host = \"10.88.7.12\""),
            "{config}"
        );
        assert!(config.contains("name = \"node-b\""));
        assert_eq!(c.dir, Path::new("/r/target/mesh/mutest"));
    }

    #[test]
    fn generate_writes_configs_env_and_placeholder_packages() {
        let dir = std::env::temp_dir().join(format!("xtask-cluster-{}", std::process::id()));
        let c = Cluster::new(&dir, "gen", 9);
        c.generate("img:dev").unwrap();
        let env = std::fs::read_to_string(c.dir.join(".env")).unwrap();
        assert!(env.contains("MESH_SUBNET=10.88.9.0/24") && env.contains("NODE_D_IP=10.88.9.14"));
        assert!(env.contains("MESHUPTIME_NODE_IMAGE=img:dev"));
        assert!(c.dir.join("b/enrollment.package").exists());
        assert!(!c.dir.join("a/enrollment.package").exists());
        assert_eq!(
            std::fs::read_to_string(c.dir.join("bootstrap.token"))
                .unwrap()
                .len(),
            64
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
