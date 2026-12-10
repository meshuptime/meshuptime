//! One server and agent per container, using the same enrollment flow as `xtask cluster up`.

use super::{Environment, ResourceSample, client, sha256_file};
use crate::report::Bookkeeping;
use anyhow::{Context, Result, anyhow, ensure};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use xtask::cluster::{Cluster, random_hex};

const HELPER: &str =
    "alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc";

fn docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker").args(args).output()?;
    ensure!(
        output.status.success(),
        "docker {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

pub struct DockerMesh {
    cluster: Cluster,
    pub bases: Vec<String>,
}

impl DockerMesh {
    pub fn new(root: &Path, image: &str, subnet: u8, heartbeat_ms: u64) -> Result<Self> {
        Self::with_members(root, image, subnet, heartbeat_ms, 3)
    }

    pub fn with_members(
        root: &Path,
        image: &str,
        subnet: u8,
        heartbeat_ms: u64,
        members: usize,
    ) -> Result<Self> {
        ensure!(
            (1..=3).contains(&members),
            "footprint supports one to three members"
        );
        let cluster = Cluster::new(root, &format!("mu-bench-{}", random_hex(6)?), subnet);
        eprintln!(
            "Docker benchmark: {} (10.88.{subnet}.0/24)",
            cluster.project
        );
        cluster.generate_with_workload(image, heartbeat_ms, false)?;
        let mut mesh = Self {
            cluster,
            bases: vec![],
        };
        mesh.cluster.start_members(members)?;
        for node in ['a', 'b', 'c'].into_iter().take(members) {
            mesh.bases
                .push(format!("http://127.0.0.1:{}", mesh.cluster.api_port(node)?));
        }
        Ok(mesh)
    }

    pub async fn client(&self) -> Result<reqwest::Client> {
        let token = std::fs::read_to_string(self.cluster.dir.join("bootstrap.token"))?;
        let http = client(token.trim())?;
        for base in &self.bases {
            tokio::time::timeout(Duration::from_secs(120), async {
                loop {
                    if let Ok(r) = http
                        .get(format!("{base}/api/v1/tokens?limit=1"))
                        .send()
                        .await
                        && r.status().is_success()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            })
            .await
            .context("bootstrap credential did not replicate")?;
        }
        Ok(http)
    }

    pub fn environment(&self, image: &str) -> Result<Environment> {
        let hash = |binary: &str| -> Result<String> {
            let tmp = tempfile::tempdir()?;
            let path = tmp.path().join(binary);
            docker(&[
                "cp",
                &format!("{}:/usr/local/bin/{binary}", self.cluster.container('a')),
                path.to_str().context("non-UTF-8 temp path")?,
            ])?;
            Ok(sha256_file(&path))
        };
        let info: serde_json::Value =
            serde_json::from_str(&docker(&["info", "--format", "{{json .}}"])?)?;
        let id = docker(&["inspect", "-f", "{{.Image}}", &self.cluster.container('a')])?;
        Ok(Environment {
            host: format!(
                "{} ({})",
                info["OperatingSystem"].as_str().unwrap_or("Docker"),
                info["Architecture"].as_str().unwrap_or("unknown")
            ),
            cpus: info["NCPU"].to_string(),
            memory_bytes: info["MemTotal"].to_string(),
            os: format!(
                "Linux {}; Docker {}",
                info["KernelVersion"].as_str().unwrap_or("unknown"),
                info["ServerVersion"].as_str().unwrap_or("unknown")
            ),
            rustc: format!("load generator: {}", super::sh("rustc", &["--version"])),
            meshuptime_sha256: hash("meshuptime")?,
            corrosion_sha256: hash("corrosion")?,
            notes: format!(
                "{} node container(s) on a bridge, separate data volumes, probes disabled. The host load generator connects via loopback-published ports. Node image {image} ({id}). CPU is process-lifetime average from docker top.",
                self.bases.len()
            ),
        })
    }

    pub fn samples(&self, phase: &str) -> Result<Vec<ResourceSample>> {
        ['a', 'b', 'c']
            .into_iter()
            .take(self.bases.len())
            .map(|node| self.sample(node, phase))
            .collect()
    }

    /// Counts on node A of the fresh heartbeat-only mesh. The helper sees only the
    /// token file and passes it to curl on stdin; no agent port is exposed to the host.
    pub fn bookkeeping(&self) -> Result<Bookkeeping> {
        let mount = format!(
            "type=volume,src={}_node-a-data,dst=/run/token,volume-subpath=corrosion/api.token,readonly",
            self.cluster.project
        );
        let body = serde_json::json!({"query":Bookkeeping::QUERY}).to_string();
        let response = docker(&[
            "run",
            "--rm",
            "--read-only",
            "--cap-drop=ALL",
            "--user=65532:65532",
            "--network",
            &format!("container:{}", self.cluster.container('a')),
            "--mount",
            &mount,
            "--entrypoint",
            "sh",
            "alpine/helm:4.3.3@sha256:7a67b35df96f2ebc295072d4748a82853224c8ea70eed5aaddc107482d0589ba",
            "-ec",
            r#"printf 'Authorization: Bearer %s\n' "$(cat /run/token)" | curl -fsS --max-time 5 -H @- -H 'Content-Type: application/json' --data-binary "$1" http://127.0.0.1:8788/v1/queries"#,
            "bookkeeping",
            &body,
        ])?;
        Bookkeeping::parse(&response)
    }

    /// Linux byte counters of the node's bridge interface, including API and peer traffic.
    pub fn network_bytes(&self, node: char) -> Result<(u64, u64)> {
        let net = format!("container:{}", self.cluster.container(node));
        let out = docker(&[
            "run",
            "--rm",
            "--network",
            &net,
            "--cap-drop=ALL",
            "--read-only",
            "--user",
            "65532:65532",
            HELPER,
            "cat",
            "/sys/class/net/eth0/statistics/rx_bytes",
            "/sys/class/net/eth0/statistics/tx_bytes",
        ])?;
        let (rx, tx) = out.split_once('\n').context("missing interface counters")?;
        Ok((rx.parse()?, tx.parse()?))
    }

    pub fn sample(&self, node: char, phase: &str) -> Result<ResourceSample> {
        let top = docker(&[
            "top",
            &self.cluster.container(node),
            "-eo",
            "pid,comm,rss,pcpu",
        ])?;
        let process = |name| -> Result<(u64, f64)> {
            let mut line = top
                .lines()
                .map(|l| l.split_whitespace().skip(1))
                .find(|l| l.clone().next() == Some(name))
                .with_context(|| format!("missing {name} in docker top"))?;
            line.next();
            Ok((
                line.next().context("missing RSS")?.parse()?,
                line.next().context("missing CPU")?.parse()?,
            ))
        };
        let (app_rss_kib, app_cpu_percent) = process("meshuptime")?;
        let (agent_rss_kib, agent_cpu_percent) = process("corrosion")?;
        let vol = format!("{}_node-{node}-data:/data:ro", self.cluster.project);
        let sizes = docker(&[
            "run",
            "--rm",
            "--network",
            "none",
            "--cap-drop=ALL",
            "--read-only",
            "--user",
            "65532:65532",
            "-v",
            &vol,
            HELPER,
            "sh",
            "-ec",
            "cd /data/corrosion/db; stat -c %s state.db; if test -f state.db-wal; then stat -c %s state.db-wal; else echo 0; fi",
        ])?;
        let (db, wal) = sizes
            .split_once('\n')
            .ok_or_else(|| anyhow!("missing database sizes"))?;
        Ok(ResourceSample {
            phase: phase.into(),
            node: node.to_string(),
            app_rss_kib,
            agent_rss_kib,
            app_cpu_percent,
            agent_cpu_percent,
            db_bytes: db.parse()?,
            wal_bytes: wal.parse()?,
        })
    }
}

impl Drop for DockerMesh {
    fn drop(&mut self) {
        // Leave the test's volumes intact; stop the nodes so the fresh soak runs in isolation.
        let _ = self.cluster.compose(&['b', 'c']).arg("stop").status();
    }
}
