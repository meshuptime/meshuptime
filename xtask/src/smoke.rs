//! `cargo xtask corrosion smoke`: start one native Corrosion agent, write and read a row.
//!
//! This is an environment check. It proves the pinned binary runs on this host, that
//! cr-sqlite loads (Corrosion extracts it to TMPDIR, which must allow exec), and that the
//! HTTP API accepts our statement format. With `--no-admin-path` it demonstrates that the
//! agent refuses to start when it cannot bind its admin socket.

use anyhow::{Context, Result, bail};
use std::fs;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct SmokeConfig<'a> {
    pub dir: &'a Path,
    pub schema_dir: &'a Path,
    pub gossip_port: u16,
    pub api_port: u16,
    pub token: &'a str,
    pub with_admin_path: bool,
}

pub fn render_config(c: &SmokeConfig<'_>) -> String {
    let mut s = format!(
        "[db]\npath = \"{dir}/corrosion.db\"\nschema_paths = [\"{schema}\"]\n\n\
         [gossip]\naddr = \"127.0.0.1:{gp}\"\nexternal_addr = \"127.0.0.1:{gp}\"\n\
         client_addr = \"127.0.0.1:0\"\nbootstrap = []\nplaintext = true\n\n\
         [api]\naddr = \"127.0.0.1:{ap}\"\nauthz.bearer-token = \"{token}\"\n\n\
         [log]\ncolors = false\n",
        dir = c.dir.display(),
        schema = c.schema_dir.display(),
        gp = c.gossip_port,
        ap = c.api_port,
        token = c.token,
    );
    if c.with_admin_path {
        s.push_str(&format!(
            "\n[admin]\npath = \"{}/admin.sock\"\n",
            c.dir.display()
        ));
    }
    s
}

fn free_tcp_port() -> Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn free_udp_port() -> Result<u16> {
    Ok(UdpSocket::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn unique_suffix() -> u128 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (u128::from(std::process::id()) << 32) ^ (nanos % 1_000_000_007)
}

struct Agent {
    child: Child,
    dir: PathBuf,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// POST `body` to `path` with the bearer token read from a header file; returns the body.
fn post(api_port: u16, path: &str, header_file: &Path, body: &str) -> Result<String> {
    let out = Command::new("curl")
        .args(["-sS", "-w", "\n%{http_code}", "-H"])
        .arg(format!("@{}", header_file.display()))
        .args([
            "-H",
            "content-type: application/json",
            "--data-binary",
            body,
        ])
        .arg(format!("http://127.0.0.1:{api_port}{path}"))
        .output()
        .context("running curl")?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (resp, code) = text.rsplit_once('\n').unwrap_or((text.as_str(), "000"));
    if code != "200" {
        bail!("POST {path} -> HTTP {code}: {resp}");
    }
    Ok(resp.to_string())
}

pub fn run(corrosion_bin: &Path, repo_root: &Path, with_admin_path: bool) -> Result<()> {
    let dir = PathBuf::from(format!("/tmp/mu-smoke-{:x}", unique_suffix() & 0xffff_ffff));
    fs::create_dir_all(&dir)?;
    let schema_dir = repo_root.join("xtask/fixtures/smoke-schema");
    let token = format!("smoke-{:x}", unique_suffix());
    let api_port = free_tcp_port()?;
    let cfg = SmokeConfig {
        dir: &dir,
        schema_dir: &schema_dir,
        gossip_port: free_udp_port()?,
        api_port,
        token: &token,
        with_admin_path,
    };
    fs::write(dir.join("config.toml"), render_config(&cfg))?;
    let header_file = dir.join("auth_header");
    fs::write(&header_file, format!("authorization: Bearer {token}\n"))?;
    let log = fs::File::create(dir.join("agent.log"))?;
    let child = Command::new(corrosion_bin)
        .args(["agent", "-c"])
        .arg(dir.join("config.toml"))
        .env_clear()
        .env("TMPDIR", &dir)
        .env("HOME", &dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .context("spawning corrosion agent")?;
    let mut agent = Agent {
        child,
        dir: dir.clone(),
    };
    let log_path = dir.join("agent.log");
    let read_log = || fs::read_to_string(&log_path).unwrap_or_default();

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = agent.child.try_wait()? {
            bail!(
                "corrosion agent exited early ({status}); log:\n{}",
                read_log()
            );
        }
        if post(api_port, "/v1/queries", &header_file, "\"SELECT 1\"").is_ok() {
            break;
        }
        if Instant::now() > deadline {
            bail!("corrosion API not ready after 20s; log:\n{}", read_log());
        }
        sleep(Duration::from_millis(200));
    }

    let tx = post(
        api_port,
        "/v1/transactions",
        &header_file,
        r#"[{"query":"INSERT INTO smoke (id, v) VALUES (?, ?)","params":["a","b"]}]"#,
    )
    .with_context(|| format!("transaction failed; log:\n{}", read_log()))?;
    let tx: serde_json::Value =
        serde_json::from_str(&tx).context("parsing transaction response")?;
    let version = tx
        .get("version")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    let rows = post(
        api_port,
        "/v1/queries",
        &header_file,
        r#"{"query":"SELECT id, v FROM smoke WHERE id = ?","params":["a"]}"#,
    )?;
    let row = rows
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|ev| ev.get("row").and_then(|r| r.get(1)).cloned())
        .context("query returned no row")?;
    if row != serde_json::json!(["a", "b"]) {
        bail!("unexpected row {row}");
    }
    println!("smoke OK (tx version={version}, row={row})");
    drop(agent);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn params(admin: bool) -> SmokeConfig<'static> {
        SmokeConfig {
            dir: Path::new("/tmp/mu-smoke-x"),
            schema_dir: Path::new("/repo/xtask/fixtures/smoke-schema"),
            gossip_port: 4001,
            api_port: 4002,
            token: "tok",
            with_admin_path: admin,
        }
    }

    #[test]
    fn rendered_config_sets_admin_socket_only_when_asked() {
        let with = render_config(&params(true));
        assert!(
            with.contains("[admin]\npath = \"/tmp/mu-smoke-x/admin.sock\""),
            "{with}"
        );
        let without = render_config(&params(false));
        assert!(!without.contains("[admin]"), "{without}");
    }

    #[test]
    fn rendered_config_binds_loopback_only() {
        let c = render_config(&params(true));
        assert!(c.contains("addr = \"127.0.0.1:4001\""));
        assert!(c.contains("external_addr = \"127.0.0.1:4001\""));
        assert!(c.contains("client_addr = \"127.0.0.1:0\""));
        assert!(c.contains("[api]\naddr = \"127.0.0.1:4002\""));
        assert!(c.contains("authz.bearer-token = \"tok\""));
        assert!(!c.contains("0.0.0.0"));
    }
}
