#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auth state between two nodes (ADR-0015, Consistency): two Corrosion agents in one cluster,
//! each with its own in-process meshuptime server. What is minted on A works on B, and what A
//! revokes, disables or consumes stops working on B once it has replicated.

use meshuptime_config::Config;
use meshuptime_server::wiring::{self, Running};
use meshuptime_testkit::{
    CorrosionBinary, CorrosionCluster, NodeOptions, VirtualAuthenticator, eventually,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const ORIGIN: &str = "http://localhost";
/// Replication normally takes well under a second; this bounds a slow machine.
const REPLICATION: Duration = Duration::from_secs(60);

/// Two clustered Corrosion agents and a server configuration for each.
struct Pair {
    cluster: CorrosionCluster,
    dirs: Vec<tempfile::TempDir>,
}

/// A running in-process server; dropping it shuts the server down.
struct Server {
    base: String,
    shutdown: CancellationToken,
    _running: Running,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Pair {
    async fn start() -> Pair {
        let bin = CorrosionBinary::locate().unwrap();
        let cluster = CorrosionCluster::start(2, &bin, NodeOptions::default())
            .await
            .unwrap();
        let mut dirs = Vec::new();
        for (i, node) in cluster.nodes.iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("corrosion.token"),
                format!("{}\n", node.token()),
            )
            .unwrap();
            std::fs::create_dir_all(dir.path().join("data")).unwrap();
            let config = format!(
                r#"
[node]
name = "live-auth-{name}"
data_dir = "{data}"

[http]
listen = "127.0.0.1:0"

[corrosion]
api_url = "{api}"
bearer_token_file = "{token}"

[monitoring]
enabled = false

[auth.session]
cookie_secure = false

[auth.passkeys]
rp_id = "localhost"
origins = ["{ORIGIN}"]
"#,
                name = ["a", "b"][i],
                data = dir.path().join("data").display(),
                api = node.api_url(),
                token = dir.path().join("corrosion.token").display(),
            );
            std::fs::write(dir.path().join("meshuptime.toml"), config).unwrap();
            dirs.push(dir);
        }
        Pair { cluster, dirs }
    }

    fn config_path(&self, node: usize) -> PathBuf {
        self.dirs[node].path().join("meshuptime.toml")
    }

    async fn serve(&self, node: usize) -> Server {
        let config = Config::load(Some(&self.config_path(node)), &[]).unwrap();
        let shutdown = CancellationToken::new();
        let running = wiring::start(config, None, shutdown.clone()).await.unwrap();
        let base = format!("http://{}", running.api_addr);
        let ready = eventually(Duration::from_secs(60), Duration::from_millis(200), || {
            let url = format!("{base}/readyz");
            async move {
                match http().get(url).send().await {
                    Ok(r) if r.status().is_success() => Ok(()),
                    Ok(r) => Err(format!("readyz {}", r.status())),
                    Err(e) => Err(e.to_string()),
                }
            }
        })
        .await;
        if let Err(e) = ready {
            panic!("node {node}: {e}\n{}", self.cluster.nodes[node].logs());
        }
        Server {
            base,
            shutdown,
            _running: running,
        }
    }

    /// `meshuptime users create-admin` against node A; returns the enrollment token.
    fn create_admin(&self, username: &str) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .args(["users", "create-admin", "--username", username, "--config"])
            .arg(self.config_path(0))
            .env_clear()
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            out.status.success(),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
            .lines()
            .find_map(|l| l.strip_prefix("enrollment token: "))
            .unwrap_or_else(|| panic!("no token in {stdout:?}"))
            .to_string()
    }

    /// Two servers sharing the cluster, and an administrator signed in on A.
    async fn with_admin() -> (Pair, Server, Server, Session, VirtualAuthenticator) {
        let pair = Pair::start().await;
        let token = pair.create_admin("root");
        let a = pair.serve(0).await;
        let b = pair.serve(1).await;
        let (admin, va) = enroll(&a.base, &token).await;
        (pair, a, b, admin, va)
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

struct Session {
    cookie: String,
    csrf: String,
}

impl Session {
    fn post(&self, url: String, body: &Value) -> reqwest::RequestBuilder {
        http()
            .post(url)
            .header("cookie", &self.cookie)
            .header("x-csrf-token", &self.csrf)
            .json(body)
    }
}

/// Registers a passkey with an enrollment `token` on `base`; returns the new session.
async fn enroll(base: &str, token: &str) -> (Session, VirtualAuthenticator) {
    let start = http()
        .post(format!("{base}/api/v1/auth/enrollment/start"))
        .json(&json!({"token": token}))
        .send()
        .await
        .unwrap();
    assert_eq!(start.status(), 200, "{}", start.text().await.unwrap());
    let start: Value = start.json().await.unwrap();
    let mut va = VirtualAuthenticator::new();
    let credential = va.register(&start["options"], ORIGIN).unwrap();
    let finish = http()
        .post(format!("{base}/api/v1/auth/enrollment/finish"))
        .json(&json!({"ceremony_id": start["ceremony_id"], "credential": credential, "passkey_name": "laptop"}))
        .send()
        .await
        .unwrap();
    assert_eq!(finish.status(), 201);
    let cookie = finish.headers()["set-cookie"].to_str().unwrap().to_string();
    let body: Value = finish.json().await.unwrap();
    (
        Session {
            cookie: cookie.split(';').next().unwrap().to_string(),
            csrf: body["csrf_token"].as_str().unwrap().to_string(),
        },
        va,
    )
}

/// Creates an API token on `base` for the signed-in user; returns `(token, id)`.
async fn mint_token(base: &str, session: &Session, scopes: &[&str]) -> (String, String) {
    let created = session
        .post(
            format!("{base}/api/v1/account/tokens"),
            &json!({"name": "ops", "scopes": scopes}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201, "{}", created.text().await.unwrap());
    let created: Value = created.json().await.unwrap();
    (
        created["token"].as_str().unwrap().to_string(),
        created["id"].as_str().unwrap().to_string(),
    )
}

/// The status of `GET {base}{path}` with `auth` applied.
async fn status_of(
    base: &str,
    path: &str,
    auth: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> StatusCode {
    auth(http().get(format!("{base}{path}")))
        .send()
        .await
        .map(|r| r.status())
        .unwrap_or(StatusCode::BAD_GATEWAY)
}

/// Waits until `GET {base}{path}` answers `want`; returns how long that took.
async fn until_status(
    base: &str,
    path: &str,
    want: StatusCode,
    auth: impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder + Clone,
) -> Duration {
    let started = Instant::now();
    eventually(REPLICATION, Duration::from_millis(50), || {
        let auth = auth.clone();
        async move {
            match status_of(base, path, auth).await {
                s if s == want => Ok(()),
                s => Err(format!("{path} answered {s}, want {want}")),
            }
        }
    })
    .await
    .unwrap();
    started.elapsed()
}

fn bearer(token: &str) -> impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder + Clone {
    let token = token.to_string();
    move |r| r.bearer_auth(&token)
}

fn cookie(
    session: &Session,
) -> impl Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder + Clone {
    let cookie = session.cookie.clone();
    move |r| r.header("cookie", &cookie)
}

fn monitor(name: &str) -> Value {
    json!({
        "name": name,
        "interval_seconds": 60,
        "timeout_ms": 5000,
        "check": {"type": "http", "url": "https://example.com/health"}
    })
}

#[tokio::test]
async fn user_and_token_created_on_a_work_on_b() {
    let (_pair, a, b, admin, mut va) = Pair::with_admin().await;
    let (token, _) = mint_token(
        &a.base,
        &admin,
        &["monitors:read", "monitors:write", "users:read"],
    )
    .await;

    until_status(&b.base, "/api/v1/monitors", StatusCode::OK, bearer(&token)).await;
    let users: Value = http()
        .get(format!("{}/api/v1/users", b.base))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(users["items"][0]["username"], "root", "{users}");
    assert_eq!(users["items"][0]["role"], "admin", "{users}");

    // A write through B with the token minted on A replicates back to A.
    let created = http()
        .post(format!("{}/api/v1/monitors", b.base))
        .bearer_auth(&token)
        .json(&monitor("written-on-b"))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201, "{}", created.text().await.unwrap());
    let id = created.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    until_status(
        &a.base,
        &format!("/api/v1/monitors/{id}"),
        StatusCode::OK,
        bearer(&token),
    )
    .await;

    // The passkey registered on A signs in on B.
    let start: Value = http()
        .post(format!("{}/api/v1/auth/passkey/login/start", b.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let assertion = va.authenticate(&start["options"], ORIGIN).unwrap();
    let signed_in = http()
        .post(format!("{}/api/v1/auth/passkey/login/finish", b.base))
        .json(&json!({"ceremony_id": start["ceremony_id"], "credential": assertion}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        signed_in.status(),
        200,
        "{}",
        signed_in.text().await.unwrap()
    );
    let body: Value = signed_in.json().await.unwrap();
    assert_eq!(body["principal"]["user"]["username"], "root");
}

#[tokio::test]
async fn revocation_on_a_is_rejected_on_b_after_replication() {
    let (_pair, a, b, admin, _va) = Pair::with_admin().await;
    let (token, id) = mint_token(&a.base, &admin, &["monitors:read"]).await;
    until_status(&b.base, "/api/v1/monitors", StatusCode::OK, bearer(&token)).await;

    let revoked = http()
        .delete(format!("{}/api/v1/account/tokens/{id}", a.base))
        .header("cookie", &admin.cookie)
        .header("x-csrf-token", &admin.csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204);
    assert_eq!(
        status_of(&a.base, "/api/v1/monitors", bearer(&token)).await,
        StatusCode::UNAUTHORIZED,
        "immediate on the node that revoked it"
    );
    let latency = until_status(
        &b.base,
        "/api/v1/monitors",
        StatusCode::UNAUTHORIZED,
        bearer(&token),
    )
    .await;
    println!("token revocation reached B after {latency:?}");
}

#[tokio::test]
async fn disable_on_a_blocks_sessions_on_b() {
    let (_pair, a, b, admin, _va) = Pair::with_admin().await;
    let created = admin
        .post(
            format!("{}/api/v1/users", a.base),
            &json!({"username": "dana", "role": "editor"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201, "{}", created.text().await.unwrap());
    let created: Value = created.json().await.unwrap();
    let dana = created["user"]["id"].as_str().unwrap().to_string();
    let link = created["enrollment"]["token"].as_str().unwrap().to_string();

    // The user and the link replicate together (one transaction); wait for the user on B.
    let (reader, _) = mint_token(&a.base, &admin, &["users:read"]).await;
    until_status(
        &b.base,
        &format!("/api/v1/users/{dana}"),
        StatusCode::OK,
        bearer(&reader),
    )
    .await;
    let (session, _) = enroll(&b.base, &link).await;
    assert_eq!(
        status_of(&b.base, "/api/v1/monitors", cookie(&session)).await,
        StatusCode::OK
    );

    let disabled = http()
        .patch(format!("{}/api/v1/users/{dana}", a.base))
        .header("cookie", &admin.cookie)
        .header("x-csrf-token", &admin.csrf)
        .json(&json!({"status": "disabled"}))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled.status(), 200, "{}", disabled.text().await.unwrap());
    let latency = until_status(
        &b.base,
        "/api/v1/monitors",
        StatusCode::UNAUTHORIZED,
        cookie(&session),
    )
    .await;
    println!("disabling reached B's session after {latency:?}");
}

#[tokio::test]
async fn enrollment_consumed_on_a_is_invalid_on_b_after_replication() {
    let pair = Pair::start().await;
    let link = pair.create_admin("root");
    let a = pair.serve(0).await;
    let b = pair.serve(1).await;
    let (admin, _) = enroll(&a.base, &link).await;

    // A later write from A reaching B shows replication has caught up; the start endpoint is
    // rate-limited (5 at once, then 10 a minute), so B is asked sparingly after that.
    let (token, _) = mint_token(&a.base, &admin, &["monitors:read"]).await;
    until_status(&b.base, "/api/v1/monitors", StatusCode::OK, bearer(&token)).await;
    let mut last = String::new();
    for _ in 0..5 {
        let start = http()
            .post(format!("{}/api/v1/auth/enrollment/start", b.base))
            .json(&json!({"token": link}))
            .send()
            .await
            .unwrap();
        if start.status() == StatusCode::BAD_REQUEST {
            let problem: Value = start.json().await.unwrap();
            assert_eq!(problem["code"], "enrollment-invalid", "{problem}");
            return;
        }
        last = format!("{}: {}", start.status(), start.text().await.unwrap());
        tokio::time::sleep(Duration::from_secs(7)).await;
    }
    panic!("B still accepts the consumed enrollment link: {last}");
}
