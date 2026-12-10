//! The approved supervisor for a managed Corrosion agent: the meshuptime process itself.
//!
//! It starts `corrosion agent` as a child in its own process group, with a clean environment
//! (Corrosion reads unprefixed environment variables as configuration overrides), and records a
//! pidfile holding the hash of the configuration the agent started with. When the Rust process
//! restarts while the agent keeps running, the agent is adopted, never duplicated, provided it
//! is our agent (its command line names our configuration file) and still runs the configuration
//! we want. Restart policy (backoff, rate limits) belongs to the controller; the supervisor only
//! starts, stops and reports.

use crate::corrosion::CorrosionFiles;
use crate::state::write_atomic;
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, watch};

const LOG_ROTATE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("starting {bin}: {message}")]
    Spawn { bin: String, message: String },
    #[error("{0}")]
    Io(String),
    #[error("the agent (pid {0}) did not stop")]
    Stuck(u32),
}

/// What the supervisor last knew about the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentStatus {
    Stopped,
    Running {
        pid: u32,
        adopted: bool,
    },
    /// The agent exited on its own (crash, or killed from outside).
    Exited {
        code: Option<i32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    Spawned(u32),
    Adopted(u32),
    AlreadyRunning(u32),
}

impl Started {
    pub fn pid(self) -> u32 {
        match self {
            Started::Spawned(p) | Started::Adopted(p) | Started::AlreadyRunning(p) => p,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PidFile {
    pid: u32,
    config_sha256: String,
}

struct Inner {
    pid: Option<u32>,
    config_sha256: Option<String>,
    /// Incremented on every start and stop, so a stale monitor never reports.
    generation: u64,
}

pub struct Supervisor {
    bin: PathBuf,
    files: CorrosionFiles,
    inner: Arc<Mutex<Inner>>,
    status: Arc<watch::Sender<AgentStatus>>,
}

fn alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|p| kill(Pid::from_raw(p), None).is_ok())
}

/// The process's command line, when the platform lets us read it.
fn command_line(pid: u32) -> Option<String> {
    if let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        return Some(
            raw.split(|b| *b == 0)
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl Supervisor {
    pub fn new(bin: PathBuf, files: CorrosionFiles) -> Supervisor {
        let (status, _) = watch::channel(AgentStatus::Stopped);
        Supervisor {
            bin,
            files,
            inner: Arc::new(Mutex::new(Inner {
                pid: None,
                config_sha256: None,
                generation: 0,
            })),
            status: Arc::new(status),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<AgentStatus> {
        self.status.subscribe()
    }

    pub fn status(&self) -> AgentStatus {
        self.status.borrow().clone()
    }

    pub async fn pid(&self) -> Option<u32> {
        self.inner.lock().await.pid
    }

    fn read_pidfile(&self) -> Option<PidFile> {
        serde_json::from_slice(&std::fs::read(self.files.pidfile()).ok()?).ok()
    }

    /// Whether `pid` is a Corrosion agent running our configuration file.
    fn is_our_agent(&self, pid: u32) -> bool {
        let config = self.files.config();
        alive(pid)
            && command_line(pid).is_some_and(|c| {
                c.contains("agent") && c.contains(config.to_string_lossy().as_ref())
            })
    }

    /// Ensures an agent runs `config_sha256`: keeps or adopts a matching one, replaces a
    /// mismatching one of ours, or starts a new one.
    pub async fn start(&self, config_sha256: &str) -> Result<Started, SupervisorError> {
        let mut inner = self.inner.lock().await;
        if let Some(pid) = inner.pid
            && alive(pid)
        {
            if inner.config_sha256.as_deref() == Some(config_sha256) {
                return Ok(Started::AlreadyRunning(pid));
            }
            drop(inner);
            self.stop(Duration::from_secs(15)).await?;
            inner = self.inner.lock().await;
        }
        if let Some(previous) = self.read_pidfile()
            && self.is_our_agent(previous.pid)
        {
            if previous.config_sha256 == config_sha256 {
                inner.pid = Some(previous.pid);
                inner.config_sha256 = Some(previous.config_sha256);
                inner.generation += 1;
                self.monitor_adopted(previous.pid, inner.generation);
                self.status.send_replace(AgentStatus::Running {
                    pid: previous.pid,
                    adopted: true,
                });
                tracing::info!(pid = previous.pid, "adopted the running Corrosion agent");
                return Ok(Started::Adopted(previous.pid));
            }
            tracing::info!(
                pid = previous.pid,
                "a previous Corrosion agent runs an older configuration; replacing it"
            );
            terminate(previous.pid, Duration::from_secs(15)).await?;
        }
        let pid = self.spawn(config_sha256, &mut inner)?;
        Ok(Started::Spawned(pid))
    }

    fn spawn(&self, config_sha256: &str, inner: &mut Inner) -> Result<u32, SupervisorError> {
        let io = |e: std::io::Error| SupervisorError::Io(e.to_string());
        let tmp = self.files.dir().join("tmp");
        std::fs::create_dir_all(&tmp).map_err(io)?;
        if let Some(db_dir) = self.files.db().parent() {
            std::fs::create_dir_all(db_dir).map_err(io)?;
        }
        if let Some(parent) = self.files.admin_socket().parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_file(self.files.admin_socket());
        let log_path = self.files.log();
        if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
            let _ = std::fs::rename(&log_path, log_path.with_extension("log.1"));
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(io)?;
        let mut command = tokio::process::Command::new(&self.bin);
        command
            .arg("agent")
            .arg("-c")
            .arg(self.files.config())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", &tmp)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(io)?)
            .stderr(log)
            .process_group(0)
            .kill_on_drop(false);
        if let Some(home) = std::env::var_os("HOME") {
            command.env("HOME", home);
        }
        let mut child = command.spawn().map_err(|e| SupervisorError::Spawn {
            bin: self.bin.display().to_string(),
            message: e.to_string(),
        })?;
        let pid = child.id().ok_or_else(|| SupervisorError::Spawn {
            bin: self.bin.display().to_string(),
            message: "exited at once".into(),
        })?;
        let pidfile = PidFile {
            pid,
            config_sha256: config_sha256.to_string(),
        };
        write_atomic(
            &self.files.pidfile(),
            &serde_json::to_vec(&pidfile).unwrap_or_default(),
            0o600,
        )
        .map_err(io)?;
        inner.pid = Some(pid);
        inner.config_sha256 = Some(config_sha256.to_string());
        inner.generation += 1;
        let generation = inner.generation;
        self.status.send_replace(AgentStatus::Running {
            pid,
            adopted: false,
        });
        let (state, status) = (self.inner.clone(), self.status.clone());
        tokio::spawn(async move {
            let code = child.wait().await.ok().and_then(|s| s.code());
            exited(&state, &status, generation, code).await;
        });
        tracing::info!(pid, "started the Corrosion agent");
        Ok(pid)
    }

    fn monitor_adopted(&self, pid: u32, generation: u64) {
        let (state, status) = (self.inner.clone(), self.status.clone());
        tokio::spawn(async move {
            while alive(pid) {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            exited(&state, &status, generation, None).await;
        });
    }

    /// Stops the agent: SIGTERM to its process group, SIGKILL after `grace`.
    pub async fn stop(&self, grace: Duration) -> Result<(), SupervisorError> {
        let pid = {
            let mut inner = self.inner.lock().await;
            inner.generation += 1;
            inner.config_sha256 = None;
            inner.pid.take()
        };
        if let Some(pid) = pid {
            terminate(pid, grace).await?;
        }
        let _ = std::fs::remove_file(self.files.pidfile());
        self.status.send_replace(AgentStatus::Stopped);
        Ok(())
    }

    /// Restarts with the current configuration (`config_sha256` names it).
    pub async fn restart(&self, config_sha256: &str) -> Result<Started, SupervisorError> {
        self.stop(Duration::from_secs(15)).await?;
        self.start(config_sha256).await
    }

    /// The binary this supervisor runs.
    pub fn binary(&self) -> &Path {
        &self.bin
    }
}

async fn exited(
    state: &Mutex<Inner>,
    status: &watch::Sender<AgentStatus>,
    generation: u64,
    code: Option<i32>,
) {
    let mut inner = state.lock().await;
    if inner.generation != generation {
        return;
    }
    inner.pid = None;
    inner.config_sha256 = None;
    status.send_replace(AgentStatus::Exited { code });
    tracing::warn!(?code, "the Corrosion agent exited");
}

async fn terminate(pid: u32, grace: Duration) -> Result<(), SupervisorError> {
    let Ok(raw) = i32::try_from(pid) else {
        return Ok(());
    };
    let target = Pid::from_raw(raw);
    if killpg(target, Signal::SIGTERM).is_err() {
        let _ = kill(target, Signal::SIGTERM);
    }
    let deadline = Instant::now() + grace;
    while alive(pid) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if alive(pid) {
        if killpg(target, Signal::SIGKILL).is_err() {
            let _ = kill(target, Signal::SIGKILL);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        if alive(pid) {
            return Err(SupervisorError::Stuck(pid));
        }
    }
    Ok(())
}
