use crate::ports::{free_tcp_port, free_udp_port};
use crate::{CorrosionBinary, TestkitError, repo_root};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use rand::RngExt;
use std::net::SocketAddr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use url::Url;

/// At most this many native Corrosion processes per test binary.
const MAX_CONCURRENT_NODES: usize = 6;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);

fn permits() -> Arc<Semaphore> {
    static PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    PERMITS
        .get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_NODES)))
        .clone()
}

#[derive(Clone, Debug)]
pub struct NodeTls {
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
    pub ca_file: PathBuf,
    /// Client certificate and key; when set, peers must present CA-signed client certs too.
    pub client: Option<(PathBuf, PathBuf)>,
    /// `gossip.tls` settings of the post-quantum build; each is written only when set.
    pub policy: TlsPolicySettings,
}

/// The patched Corrosion's `gossip.tls` policy settings (stock Corrosion ignores them).
#[derive(Clone, Debug, Default)]
pub struct TlsPolicySettings {
    pub kx_groups: Option<Vec<String>>,
    pub signature_schemes: Option<Vec<String>>,
    pub session_resumption: Option<bool>,
    /// Revocation lists (PEM) issued by the CA (`crl_file`).
    pub crl_file: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct NodeOptions {
    pub schema_dirs: Vec<PathBuf>,
    pub bootstrap: Vec<SocketAddr>,
    pub tls: Option<NodeTls>,
    pub bearer_token: String,
    pub external_addr_override: Option<SocketAddr>,
}

impl Default for NodeOptions {
    fn default() -> Self {
        let token: String = rand::rng()
            .sample_iter(rand::distr::Alphanumeric)
            .take(48)
            .map(char::from)
            .collect();
        NodeOptions {
            schema_dirs: vec![repo_root().join("schemas/corrosion")],
            bootstrap: vec![],
            tls: None,
            bearer_token: token,
            external_addr_override: None,
        }
    }
}

/// One native Corrosion agent. Dropping it kills the process and removes its directory.
pub struct CorrosionNode {
    bin: PathBuf,
    opts: NodeOptions,
    dir: tempfile::TempDir,
    api_port: u16,
    gossip_port: u16,
    child: Option<Child>,
    pidfile: Option<PathBuf>,
    _permit: OwnedSemaphorePermit,
}

fn quote(p: &Path) -> String {
    format!("\"{}\"", p.display())
}

impl CorrosionNode {
    pub async fn start(
        bin: &CorrosionBinary,
        opts: NodeOptions,
    ) -> Result<CorrosionNode, TestkitError> {
        let permit = permits()
            .acquire_owned()
            .await
            .map_err(|e| TestkitError::Startup {
                reason: e.to_string(),
                log: String::new(),
            })?;
        let dir = tempfile::Builder::new().prefix("mu-").tempdir_in("/tmp")?;
        let mut node = CorrosionNode {
            bin: bin.path().to_path_buf(),
            opts,
            dir,
            api_port: 0,
            gossip_port: 0,
            child: None,
            pidfile: None,
            _permit: permit,
        };
        let mut last_err = None;
        for _ in 0..5 {
            node.api_port = free_tcp_port()?;
            node.gossip_port = free_udp_port()?;
            match node.spawn_and_wait().await {
                Ok(()) => return Ok(node),
                Err(TestkitError::Startup { reason, log })
                    if log.contains("Address already in use") || log.contains("address in use") =>
                {
                    last_err = Some(TestkitError::Startup { reason, log });
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or(TestkitError::Startup {
            reason: "no free ports".into(),
            log: String::new(),
        }))
    }

    fn config(&self) -> String {
        let d = self.dir.path();
        let gossip = SocketAddr::from(([127, 0, 0, 1], self.gossip_port));
        let external = self.opts.external_addr_override.unwrap_or(gossip);
        let bootstrap = self
            .opts
            .bootstrap
            .iter()
            .map(|a| format!("\"{a}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let schemas = self
            .opts
            .schema_dirs
            .iter()
            .map(|p| quote(p))
            .collect::<Vec<_>>()
            .join(", ");
        let mut c = format!(
            "[db]\npath = {db}\nschema_paths = [{schemas}]\n\n[gossip]\naddr = \"{gossip}\"\nexternal_addr = \"{external}\"\nclient_addr = \"127.0.0.1:0\"\nbootstrap = [{bootstrap}]\nplaintext = {plaintext}\n",
            db = quote(&d.join("corrosion.db")),
            plaintext = self.opts.tls.is_none(),
        );
        if let Some(tls) = &self.opts.tls {
            c.push_str(&format!(
                "\n[gossip.tls]\ncert_file = {}\nkey_file = {}\nca_file = {}\n",
                quote(&tls.cert_file),
                quote(&tls.key_file),
                quote(&tls.ca_file)
            ));
            let list = |names: &[String]| {
                names
                    .iter()
                    .map(|n| format!("\"{n}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if let Some(groups) = &tls.policy.kx_groups {
                c.push_str(&format!("kx_groups = [{}]\n", list(groups)));
            }
            if let Some(schemes) = &tls.policy.signature_schemes {
                c.push_str(&format!("signature_schemes = [{}]\n", list(schemes)));
            }
            if let Some(resumption) = tls.policy.session_resumption {
                c.push_str(&format!("session_resumption = {resumption}\n"));
            }
            if let Some(crl) = &tls.policy.crl_file {
                c.push_str(&format!("crl_file = {}\n", quote(crl)));
            }
            if let Some((cert, key)) = &tls.client {
                c.push_str(&format!(
                    "\n[gossip.tls.client]\ncert_file = {}\nkey_file = {}\n",
                    quote(cert),
                    quote(key)
                ));
            }
        }
        c.push_str(&format!(
            "\n[api]\naddr = \"127.0.0.1:{api}\"\nauthz.bearer-token = \"{token}\"\n\n[admin]\npath = {admin}\n\n[log]\ncolors = false\n",
            api = self.api_port,
            token = self.opts.bearer_token,
            admin = quote(&d.join("admin.sock")),
        ));
        c
    }

    async fn spawn_and_wait(&mut self) -> Result<(), TestkitError> {
        let dir = self.dir.path().to_path_buf();
        std::fs::write(dir.join("config.toml"), self.config())?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("agent.log"))?;
        let child = Command::new(&self.bin)
            .args(["agent", "-c"])
            .arg(dir.join("config.toml"))
            .env_clear()
            .env("TMPDIR", &dir)
            .env("HOME", &dir)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0)
            .spawn()?;
        self.write_pidfile(child.id())?;
        self.child = Some(child);
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| TestkitError::Startup {
                reason: e.to_string(),
                log: String::new(),
            })?;
        loop {
            if let Some(child) = self.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                self.child = None;
                self.remove_pidfile();
                return Err(TestkitError::Startup {
                    reason: format!("agent exited: {status}"),
                    log: self.logs(),
                });
            }
            let ready = http
                .post(format!("http://127.0.0.1:{}/v1/queries", self.api_port))
                .bearer_auth(&self.opts.bearer_token)
                .json(&serde_json::json!("SELECT 1"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ready {
                return Ok(());
            }
            if Instant::now() > deadline {
                self.kill();
                return Err(TestkitError::Startup {
                    reason: "API not ready in time".into(),
                    log: self.logs(),
                });
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn pid_dir() -> PathBuf {
        repo_root().join("target/testkit-pids")
    }

    fn write_pidfile(&mut self, pid: u32) -> std::io::Result<()> {
        let dir = Self::pid_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(pid.to_string());
        std::fs::write(&path, self.dir.path().display().to_string())?;
        self.pidfile = Some(path);
        Ok(())
    }

    fn remove_pidfile(&mut self) {
        if let Some(p) = self.pidfile.take() {
            let _ = std::fs::remove_file(p);
        }
    }

    pub fn api_url(&self) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}/", self.api_port))
            .unwrap_or_else(|e| panic!("static URL: {e}"))
    }

    pub fn token(&self) -> &str {
        &self.opts.bearer_token
    }

    pub fn gossip_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.gossip_port))
    }

    /// The agent's configuration file, as written at its last start.
    pub fn config_path(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    pub fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn options(&self) -> &NodeOptions {
        &self.opts
    }

    /// Process id of the running agent (0 when stopped).
    pub fn pid(&self) -> u32 {
        self.child.as_ref().map_or(0, Child::id)
    }

    /// Graceful stop: SIGTERM, then SIGKILL after 3 s.
    pub async fn stop(&mut self) -> Result<(), TestkitError> {
        if let Some(mut child) = self.child.take() {
            if let Ok(pid) = i32::try_from(child.id()) {
                let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        self.remove_pidfile();
        Ok(())
    }

    /// Start again on the same ports and data directory.
    pub async fn start_again(&mut self) -> Result<(), TestkitError> {
        if self.child.is_some() {
            return Ok(());
        }
        self.spawn_and_wait().await
    }

    /// Options used by the next `start_again` (change them while stopped: schema dirs,
    /// TLS, bootstrap peers, `external_addr`).
    pub fn options_mut(&mut self) -> &mut NodeOptions {
        &mut self.opts
    }

    /// While stopped: move gossip to a fresh loopback port, as when an operator changes the
    /// gossip address between restarts (e.g. standalone to mesh). Returns the new address.
    pub fn move_gossip_port(&mut self) -> Result<SocketAddr, TestkitError> {
        if self.child.is_some() {
            return Err(TestkitError::Startup {
                reason: "stop the node before moving its gossip port".into(),
                log: String::new(),
            });
        }
        self.gossip_port = free_udp_port()?;
        Ok(self.gossip_addr())
    }

    /// Crash: SIGKILL immediately.
    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.remove_pidfile();
    }

    pub fn logs(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("agent.log")).unwrap_or_default()
    }
}

impl Drop for CorrosionNode {
    fn drop(&mut self) {
        self.kill();
        if std::env::var_os("MESHUPTIME_KEEP_TEST_DIRS").is_some() {
            let dir = std::mem::replace(
                &mut self.dir,
                tempfile::TempDir::new_in("/tmp").unwrap_or_else(|e| panic!("{e}")),
            );
            let _ = dir.keep();
        }
    }
}
