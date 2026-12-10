#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The whole server over a real Corrosion node: in-process on ephemeral ports, and as the
//! real binary for signal handling.

use meshuptime_config::Config;
use meshuptime_observability::Metrics;
use meshuptime_server::wiring::{self, Running};
use meshuptime_testkit::{CorrosionBinary, CorrosionNode, NodeOptions, eventually};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "live-api-bootstrap-token-0123456789abcdef";

/// The process-wide recorder, installed once per test binary.
fn metrics() -> Metrics {
    static METRICS: OnceLock<Metrics> = OnceLock::new();
    METRICS.get_or_init(|| Metrics::install().unwrap()).clone()
}

struct Files {
    dir: tempfile::TempDir,
}

impl Files {
    fn new(node: &CorrosionNode) -> Files {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("corrosion.token"),
            format!("{}\n", node.token()),
        )
        .unwrap();
        std::fs::write(dir.path().join("admin.token"), format!("{TOKEN}\n")).unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        Files { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

fn env(node: &CorrosionNode, files: &Files) -> Vec<(String, String)> {
    let pairs = [
        ("MESHUPTIME__NODE__NAME", "live-api".to_string()),
        (
            "MESHUPTIME__NODE__DATA_DIR",
            files.path("data").display().to_string(),
        ),
        ("MESHUPTIME__HTTP__LISTEN", "127.0.0.1:0".into()),
        ("MESHUPTIME__METRICS__LISTEN", "127.0.0.1:0".into()),
        // These tests are about the API; the monitoring engine has its own.
        ("MESHUPTIME__MONITORING__ENABLED", "false".into()),
        ("MESHUPTIME__CORROSION__API_URL", node.api_url().to_string()),
        (
            "MESHUPTIME__CORROSION__BEARER_TOKEN_FILE",
            files.path("corrosion.token").display().to_string(),
        ),
        (
            "MESHUPTIME__AUTH__BOOTSTRAP_TOKEN_FILE",
            files.path("admin.token").display().to_string(),
        ),
    ];
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

async fn node() -> CorrosionNode {
    CorrosionNode::start(&CorrosionBinary::locate().unwrap(), NodeOptions::default())
        .await
        .unwrap()
}

async fn app(node: &CorrosionNode, files: &Files) -> (Running, CancellationToken) {
    let config = Config::load(None, &env(node, files)).unwrap();
    let shutdown = CancellationToken::new();
    let running = wiring::start(config, Some(metrics()), shutdown.clone())
        .await
        .unwrap();
    (running, shutdown)
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

async fn ready_status(base: &str) -> Option<u16> {
    http()
        .get(format!("{base}/readyz"))
        .send()
        .await
        .ok()
        .map(|r| r.status().as_u16())
}

async fn wait_ready(base: &str, within: Duration) {
    eventually(within, Duration::from_millis(200), || async {
        match ready_status(base).await {
            Some(200) => Ok(()),
            other => Err(format!("{other:?}")),
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn api_create_list_get_over_real_corrosion() {
    let node = node().await;
    let files = Files::new(&node);
    let (running, shutdown) = app(&node, &files).await;
    let base = format!("http://{}", running.api_addr);
    wait_ready(&base, Duration::from_secs(15)).await;
    let body = json!({"name": "real", "check": {"type": "tcp", "host": "db.example.com", "port": 5432}, "interval_seconds": 30, "timeout_ms": 2000});
    let created = http()
        .post(format!("{base}/api/v1/monitors"))
        .bearer_auth(TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let created: Value = created.json().await.unwrap();
    let id = created["id"].as_str().unwrap();
    let list: Value = http()
        .get(format!("{base}/api/v1/monitors"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let one = http()
        .get(format!("{base}/api/v1/monitors/{id}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(one.status(), 200);
    assert_eq!(one.json::<Value>().await.unwrap()["name"], "real");
    let nodes: Value = http()
        .get(format!("{base}/api/v1/nodes"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        nodes["items"][0]["name"], "live-api",
        "the node registered itself"
    );
    assert_eq!(nodes["items"][0]["liveness"], "self");
    shutdown.cancel();
    running.wait().await.unwrap();
}

/// The server runs the status catalog and board: a page written over HTTP gets its live
/// state and a preview from the board, without anything but the running tasks.
#[tokio::test]
async fn status_pages_compute_live_state_over_real_corrosion() {
    let node = node().await;
    let files = Files::new(&node);
    let (running, shutdown) = app(&node, &files).await;
    let base = format!("http://{}", running.api_addr);
    wait_ready(&base, Duration::from_secs(15)).await;
    let monitor = json!({"name": "real", "check": {"type": "tcp", "host": "db.example.com", "port": 5432}, "interval_seconds": 30, "timeout_ms": 2000});
    let created: Value = http()
        .post(format!("{base}/api/v1/monitors"))
        .bearer_auth(TOKEN)
        .json(&monitor)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let page = json!({"slug": "status", "title": "Status", "public": true,
        "sections": [{"name": "Core", "components": [{"monitor_id": created["id"], "name": "Database"}]}]});
    let made = http()
        .post(format!("{base}/api/v1/status-pages"))
        .bearer_auth(TOKEN)
        .json(&page)
        .send()
        .await
        .unwrap();
    assert_eq!(made.status(), 201);
    let id = made.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The board computes the page; the health it reads may change between two requests (a
    // pass in between), so `live` and the preview are read together until they agree.
    let get = |path: String| async move {
        http()
            .get(path)
            .bearer_auth(TOKEN)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json::<Value>()
            .await
            .map_err(|e| e.to_string())
    };
    let (live, preview) = eventually(Duration::from_secs(20), Duration::from_millis(250), || {
        let (page, preview) = (
            get(format!("{base}/api/v1/status-pages/{id}")),
            get(format!("{base}/api/v1/status-pages/{id}/preview")),
        );
        async move {
            let page = page.await?;
            if !page["live"].is_object() {
                return Err(format!("no live state yet: {page}"));
            }
            let preview = preview.await?;
            if preview["status_etag"] == page["live"]["status_etag"] {
                Ok((page["live"].clone(), preview))
            } else {
                Err(format!("live {page} and preview {preview} disagree"))
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(live["components"]["unknown"], 1, "{live}");
    assert_eq!(preview["sections"][0]["components"][0]["name"], "Database");
    shutdown.cancel();
    running.wait().await.unwrap();
}

/// Design D24 and D25: the public listener opens only on a node with `status_pages.enabled`
/// (off by default); it serves published pages without naming the node, answers `/_readyz`
/// once the board has computed, and closes at shutdown. A theme that does not load stops
/// startup, naming the file.
#[tokio::test]
async fn the_public_listener_binds_only_when_enabled() {
    let node = node().await;
    let files = Files::new(&node);
    let (running, shutdown) = app(&node, &files).await;
    assert!(running.public_addr.is_none(), "off by default");
    shutdown.cancel();
    running.wait().await.unwrap();

    let theme = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(theme.path().join("assets")).unwrap();
    std::fs::write(theme.path().join("assets/app.js"), "alert(1)").unwrap();
    let mut vars = env(&node, &files);
    vars.push((
        "MESHUPTIME__STATUS_PAGES__THEME_DIR".into(),
        theme.path().display().to_string(),
    ));
    let error = wiring::start(
        Config::load(None, &vars).unwrap(),
        Some(metrics()),
        CancellationToken::new(),
    )
    .await
    .err()
    .expect("a bad theme stops startup");
    let error = format!("{error:#}");
    assert!(
        error.contains("app.js") && error.contains("JavaScript"),
        "{error}"
    );

    let files = Files::new(&node);
    let mut vars = env(&node, &files);
    vars.push(("MESHUPTIME__STATUS_PAGES__ENABLED".into(), "true".into()));
    vars.push((
        "MESHUPTIME__STATUS_PAGES__LISTEN".into(),
        "127.0.0.1:0".into(),
    ));
    let shutdown = CancellationToken::new();
    let running = wiring::start(
        Config::load(None, &vars).unwrap(),
        Some(metrics()),
        shutdown.clone(),
    )
    .await
    .unwrap();
    let base = format!("http://{}", running.api_addr);
    let public = format!("http://{}", running.public_addr.expect("bound"));
    assert_ne!(running.public_addr.unwrap(), running.api_addr);
    wait_ready(&base, Duration::from_secs(15)).await;
    eventually(
        Duration::from_secs(20),
        Duration::from_millis(200),
        || async {
            let r = http()
                .get(format!("{public}/_readyz"))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if r.status() == 200 {
                Ok(())
            } else {
                Err(r.status().to_string())
            }
        },
    )
    .await
    .unwrap();
    let monitor = json!({"name": "real", "check": {"type": "tcp", "host": "db.example.com", "port": 5432}, "interval_seconds": 30, "timeout_ms": 2000});
    let created: Value = http()
        .post(format!("{base}/api/v1/monitors"))
        .bearer_auth(TOKEN)
        .json(&monitor)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let page = json!({"slug": "live", "title": "Live status", "public": true,
        "sections": [{"name": "Core", "components": [{"monitor_id": created["id"], "name": "Database"}]}]});
    let made = http()
        .post(format!("{base}/api/v1/status-pages"))
        .bearer_auth(TOKEN)
        .json(&page)
        .send()
        .await
        .unwrap();
    assert!(made.headers().contains_key("x-meshuptime-node"));
    let served = eventually(
        Duration::from_secs(20),
        Duration::from_millis(250),
        || async {
            let r = http()
                .get(format!("{public}/live"))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if r.status() == 200 {
                Ok(r)
            } else {
                Err(r.status().to_string())
            }
        },
    )
    .await
    .unwrap();
    assert!(!served.headers().contains_key("x-meshuptime-node"));
    assert!(served.headers().contains_key("content-security-policy"));
    assert!(served.text().await.unwrap().contains("Live status"));
    let json = http()
        .get(format!("{public}/live/summary.json"))
        .send()
        .await
        .unwrap();
    assert_eq!(json.headers()["access-control-allow-origin"], "*");
    let missing = http().get(format!("{public}/nope")).send().await.unwrap();
    assert_eq!(missing.status(), 404);
    // The admin routes are not on the public listener.
    let admin = http()
        .get(format!("{public}/api/v1/status-pages"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(admin.status(), 404);
    shutdown.cancel();
    running.wait().await.unwrap();
    assert!(
        http()
            .get(format!("{public}/_readyz"))
            .send()
            .await
            .is_err(),
        "closed at shutdown"
    );
}

#[tokio::test]
async fn readiness_tracks_corrosion_restart() {
    let mut node = node().await;
    let files = Files::new(&node);
    let (running, shutdown) = app(&node, &files).await;
    let base = format!("http://{}", running.api_addr);
    wait_ready(&base, Duration::from_secs(15)).await;

    node.stop().await.unwrap();
    let stopped = Instant::now();
    eventually(
        Duration::from_secs(10),
        Duration::from_millis(200),
        || async {
            match ready_status(&base).await {
                Some(503) => Ok(()),
                other => Err(format!("{other:?}")),
            }
        },
    )
    .await
    .unwrap();
    println!("not ready {:?} after Corrosion stopped", stopped.elapsed());
    let during = http()
        .get(format!("{base}/api/v1/monitors"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(during.status(), 503);
    assert!(during.headers().get("retry-after").is_some());
    assert_eq!(
        during.json::<Value>().await.unwrap()["code"],
        "storage-unavailable"
    );
    assert_eq!(
        http()
            .get(format!("{base}/livez"))
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "still alive"
    );

    node.start_again().await.unwrap();
    let restarted = Instant::now();
    wait_ready(&base, Duration::from_secs(20)).await;
    println!(
        "ready again {:?} after Corrosion restarted",
        restarted.elapsed()
    );
    shutdown.cancel();
    running.wait().await.unwrap();
}

#[tokio::test]
async fn metrics_endpoint_exposes_core_metrics() {
    let node = node().await;
    let files = Files::new(&node);
    let (running, shutdown) = app(&node, &files).await;
    let base = format!("http://{}", running.api_addr);
    wait_ready(&base, Duration::from_secs(15)).await;
    let metrics_addr = running.metrics_addr.expect("metrics listener");
    let text = http()
        .get(format!("http://{metrics_addr}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for name in [
        "meshuptime_build_info",
        "corrosion_client_requests_total",
        "meshuptime_heartbeat_writes_total",
        "meshuptime_ready",
    ] {
        assert!(text.contains(name), "{name} missing from /metrics");
    }
    assert_eq!(
        http()
            .get(format!("{base}/metrics"))
            .send()
            .await
            .unwrap()
            .status(),
        404,
        "metrics are never served on the API port"
    );
    shutdown.cancel();
    running.wait().await.unwrap();
}

/// The bootstrap tokens stored on `config`'s node, as the CLI lists them.
async fn bootstrap_tokens(config: &Config) -> Vec<meshuptime_application::TokenView> {
    use meshuptime_application::{Principal, TokenKind};
    let (_, users, _) = wiring::auth_admin(config).unwrap();
    let (page, _) = users
        .admin_list_tokens(&Principal::Cli, Some(TokenKind::Bootstrap), None, 100)
        .await
        .unwrap();
    page
}

/// A founder's first start that fails (here its API port is taken) generates no bootstrap
/// token: the provisioner starts only once the listeners are bound. The next start does.
#[tokio::test]
async fn a_failed_first_start_generates_no_bootstrap_token() {
    use meshuptime_orchestrator::state::{MeshPaths, write_atomic};
    let node = node().await;
    let files = Files::new(&node);
    // `init` wrote the founder marker; no bootstrap file is configured.
    let paths = MeshPaths::new(&files.path("data"));
    write_atomic(&paths.founder_marker(), b"cluster\n", 0o644).unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let with_listen = |listen: String| {
        let env: Vec<(String, String)> = env(&node, &files)
            .into_iter()
            .filter(|(k, _)| k != "MESHUPTIME__AUTH__BOOTSTRAP_TOKEN_FILE")
            .map(|(k, v)| match k.as_str() {
                "MESHUPTIME__HTTP__LISTEN" => (k, listen.clone()),
                _ => (k, v),
            })
            .collect();
        Config::load(None, &env).unwrap()
    };
    let config = with_listen(taken.local_addr().unwrap().to_string());
    let Err(error) = wiring::start(config.clone(), None, CancellationToken::new()).await else {
        panic!("started on a port that is taken");
    };
    assert!(
        format!("{error:#}").contains("binding the API listener"),
        "{error:#}"
    );
    // Ample time for a provisioner started anyway to generate, store and settle.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        bootstrap_tokens(&config).await.is_empty(),
        "a failed start generated a token"
    );
    assert!(!paths.founder_settled().exists());

    // The next start binds, generates one, and settles.
    let shutdown = CancellationToken::new();
    let running = wiring::start(with_listen("127.0.0.1:0".into()), None, shutdown.clone())
        .await
        .unwrap();
    wait_ready(
        &format!("http://{}", running.api_addr),
        Duration::from_secs(15),
    )
    .await;
    eventually(
        Duration::from_secs(15),
        Duration::from_millis(200),
        || async {
            match bootstrap_tokens(&config).await.len() {
                1 if paths.founder_settled().exists() => Ok(()),
                n => Err(format!("{n} bootstrap tokens")),
            }
        },
    )
    .await
    .unwrap();
    shutdown.cancel();
    running.wait().await.unwrap();
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn write_config(path: &Path, node: &CorrosionNode, files: &Files, api_port: u16) {
    let toml = format!(
        "[node]\nname = \"sigterm\"\ndata_dir = {data:?}\n\n[http]\nlisten = \"127.0.0.1:{api_port}\"\n\n[metrics]\nlisten = \"127.0.0.1:{metrics}\"\n\n[corrosion]\napi_url = \"{url}\"\nbearer_token_file = {ctoken:?}\n\n[auth]\nbootstrap_token_file = {atoken:?}\n\n[log]\nformat = \"json\"\n",
        data = files.path("data").display().to_string(),
        metrics = free_port(),
        url = node.api_url(),
        ctoken = files.path("corrosion.token").display().to_string(),
        atoken = files.path("admin.token").display().to_string(),
    );
    std::fs::write(path, toml).unwrap();
}

#[tokio::test]
async fn sigterm_writes_stopping_heartbeat() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    let node = node().await;
    let files = Files::new(&node);
    let api_port = free_port();
    let config = files.path("config.toml");
    write_config(&config, &node, &files, api_port);
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_meshuptime"))
        .args(["serve", "--config"])
        .arg(&config)
        .env_remove("RUST_LOG")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{api_port}");
    wait_ready(&base, Duration::from_secs(20)).await;
    kill(
        Pid::from_raw(i32::try_from(child.id()).unwrap()),
        Signal::SIGTERM,
    )
    .unwrap();
    let signalled = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            signalled.elapsed() < Duration::from_secs(5),
            "still running 5 s after SIGTERM"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(status.success(), "exit status {status}");
    let rows = http()
        .post(node.api_url().join("v1/queries").unwrap())
        .bearer_auth(node.token())
        .json(&json!({"query": "SELECT state, ready FROM node_heartbeats", "params": []}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        rows.contains("\"stopping\""),
        "the last heartbeat announced the departure: {rows}"
    );
}
