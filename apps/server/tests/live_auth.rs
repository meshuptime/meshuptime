#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Authentication end to end over a real Corrosion node: the `meshuptime users` CLI (the real
//! binary), passkey enrollment and sign-in over HTTP, sessions and API tokens.

use meshuptime_config::Config;
use meshuptime_server::wiring::{self, Running};
use meshuptime_testkit::{CorrosionBinary, CorrosionNode, NodeOptions, VirtualAuthenticator};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const ORIGIN: &str = "http://localhost";

struct Node {
    corrosion: CorrosionNode,
    dir: tempfile::TempDir,
}

impl Node {
    async fn start() -> Node {
        let corrosion =
            CorrosionNode::start(&CorrosionBinary::locate().unwrap(), NodeOptions::default())
                .await
                .unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("corrosion.token"),
            format!("{}\n", corrosion.token()),
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        // Passkeys for http://localhost, development cookies, and no bootstrap token.
        let config = format!(
            r#"
[node]
name = "live-auth"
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
            data = dir.path().join("data").display(),
            api = corrosion.api_url(),
            token = dir.path().join("corrosion.token").display(),
        );
        std::fs::write(dir.path().join("meshuptime.toml"), config).unwrap();
        Node { corrosion, dir }
    }

    fn config_path(&self) -> PathBuf {
        self.dir.path().join("meshuptime.toml")
    }

    async fn serve(&self) -> (Running, CancellationToken, String) {
        let config = Config::load(Some(&self.config_path()), &[]).unwrap();
        let shutdown = CancellationToken::new();
        let running = wiring::start(config, None, shutdown.clone()).await.unwrap();
        let base = format!("http://{}", running.api_addr);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let ready = http()
                .get(format!("{base}/readyz"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ready {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "not ready:\n{}",
                self.corrosion.logs()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        (running, shutdown, base)
    }

    /// Runs `meshuptime users <args>` against this node's configuration.
    fn users(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .arg("users")
            .args(args)
            .arg("--config")
            .arg(self.config_path())
            .env_clear()
            .output()
            .unwrap()
    }
}

impl Node {
    /// Runs `meshuptime tokens <args>` against this node's configuration.
    fn tokens(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_meshuptime"))
            .arg("tokens")
            .args(args)
            .arg("--config")
            .arg(self.config_path())
            .env_clear()
            .output()
            .unwrap()
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

/// The enrollment token and expiry the CLI printed.
fn printed_token(out: &std::process::Output) -> (String, String) {
    let stdout = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let token = stdout
        .lines()
        .find_map(|l| l.strip_prefix("enrollment token: "))
        .unwrap_or_else(|| panic!("no token in {stdout:?}"))
        .to_string();
    let expires = stdout
        .lines()
        .find_map(|l| l.strip_prefix("expires: "))
        .unwrap_or_else(|| panic!("no expiry in {stdout:?}"))
        .to_string();
    (token, expires)
}

struct Session {
    cookie: String,
    csrf: String,
}

/// Registers a passkey with `token` over HTTP; returns the session it creates.
async fn enroll(base: &str, token: &str) -> (Session, VirtualAuthenticator) {
    let start: Value = http()
        .post(format!("{base}/api/v1/auth/enrollment/start"))
        .json(&json!({"token": token}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut va = VirtualAuthenticator::new();
    let credential = va.register(&start["options"], ORIGIN).unwrap();
    let finish = http()
        .post(format!("{base}/api/v1/auth/enrollment/finish"))
        .json(&json!({"ceremony_id": start["ceremony_id"], "credential": credential, "passkey_name": "laptop"}))
        .send()
        .await
        .unwrap();
    assert_eq!(finish.status(), 201);
    let set_cookie = finish
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let body: Value = finish.json().await.unwrap();
    (
        Session {
            cookie: set_cookie.split(';').next().unwrap().to_string(),
            csrf: body["csrf_token"].as_str().unwrap().to_string(),
        },
        va,
    )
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
async fn cli_create_admin_then_enroll_and_sign_in_over_http() {
    let node = Node::start().await;
    let (token, expires) = printed_token(&node.users(&[
        "create-admin",
        "--username",
        "root",
        "--display-name",
        "Root",
    ]));
    assert!(token.starts_with("mue_"), "{token}");
    assert!(expires.ends_with('Z'), "{expires}");

    let (_running, shutdown, base) = node.serve().await;
    let (session, mut va) = enroll(&base, &token).await;
    assert!(
        session.cookie.starts_with("meshuptime-session=mus_"),
        "{}",
        session.cookie
    );
    let created = http()
        .post(format!("{base}/api/v1/monitors"))
        .header("cookie", &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .json(&monitor("from-cli-admin"))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201, "{}", created.text().await.unwrap());

    // The passkey signs in again.
    let start: Value = http()
        .post(format!("{base}/api/v1/auth/passkey/login/start"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let assertion = va.authenticate(&start["options"], ORIGIN).unwrap();
    let signed_in = http()
        .post(format!("{base}/api/v1/auth/passkey/login/finish"))
        .json(&json!({"ceremony_id": start["ceremony_id"], "credential": assertion}))
        .send()
        .await
        .unwrap();
    assert_eq!(signed_in.status(), 200);
    let body: Value = signed_in.json().await.unwrap();
    assert_eq!(body["principal"]["user"]["username"], "root");
    assert_eq!(body["principal"]["user"]["role"], "admin");

    // A second link for the same user, and the CLI's errors.
    let (again, _) = printed_token(&node.users(&["enroll", "--username", "root"]));
    assert_ne!(again, token);
    for (args, message) in [
        (
            &["create-admin", "--username", "root"][..],
            "username already exists",
        ),
        (&["enroll", "--username", "nobody"][..], "no such user"),
    ] {
        let out = node.users(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        assert!(out.stdout.is_empty());
    }
    shutdown.cancel();
}

#[tokio::test]
async fn server_starts_without_bootstrap_token() {
    let node = Node::start().await;
    let (_running, shutdown, base) = node.serve().await;
    let config: Value = http()
        .get(format!("{base}/api/v1/auth/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(config["setup_required"], true, "{config}");
    let r = http()
        .get(format!("{base}/api/v1/monitors"))
        .bearer_auth("live-auth-guessed-token-0123456789abcdef")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    shutdown.cancel();
}

#[tokio::test]
async fn api_token_flow_over_real_corrosion() {
    let node = Node::start().await;
    let (token, _) = printed_token(&node.users(&["create-admin", "--username", "ops"]));
    let (_running, shutdown, base) = node.serve().await;
    let (session, _) = enroll(&base, &token).await;
    let created = http()
        .post(format!("{base}/api/v1/account/tokens"))
        .header("cookie", &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .json(&json!({"name": "reader", "scopes": ["monitors:read"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let created: Value = created.json().await.unwrap();
    let api_token = created["token"].as_str().unwrap().to_string();
    let id = created["id"].as_str().unwrap().to_string();

    let read = http()
        .get(format!("{base}/api/v1/monitors"))
        .bearer_auth(&api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), 200);
    let write = http()
        .post(format!("{base}/api/v1/monitors"))
        .bearer_auth(&api_token)
        .json(&monitor("by-reader"))
        .send()
        .await
        .unwrap();
    assert_eq!(write.status(), 403, "a read token cannot write");

    let revoked = http()
        .delete(format!("{base}/api/v1/account/tokens/{id}"))
        .header("cookie", &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 204);
    let after = http()
        .get(format!("{base}/api/v1/monitors"))
        .bearer_auth(&api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), 401);
    shutdown.cancel();
}

#[tokio::test]
async fn cli_mints_a_cluster_token_that_works() {
    let node = Node::start().await;
    let out = node.tokens(&["create", "--name", "tf", "--scope", "monitors:write"]);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{stderr}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let line = stdout
        .strip_suffix('\n')
        .expect("one newline-terminated line");
    // `muc_<32 lowercase hex>_<43 base64url>`; the secret may itself contain `_`.
    let rest = line
        .strip_prefix("muc_")
        .unwrap_or_else(|| panic!("{stdout:?}"));
    let (cred, secret) = rest.split_at(32);
    assert!(
        cred.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{stdout:?}"
    );
    let secret = secret
        .strip_prefix('_')
        .unwrap_or_else(|| panic!("{stdout:?}"));
    assert!(
        secret.len() == 43
            && secret
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "{stdout:?}"
    );
    assert_eq!(line.matches('\n').count(), 0);
    let token = stdout.trim();
    let id = stderr
        .lines()
        .find_map(|l| l.strip_prefix("id: "))
        .unwrap_or_else(|| panic!("no id in {stderr:?}"))
        .to_string();

    let list = node.tokens(&["list", "--kind", "cluster"]);
    let table = String::from_utf8_lossy(&list.stdout);
    assert!(list.status.success(), "{table}");
    assert!(
        table.contains(&id) && table.contains("tf") && table.contains("monitors:write"),
        "{table}"
    );

    let (_running, shutdown, base) = node.serve().await;
    let get = |t: String| {
        let url = format!("{base}/api/v1/monitors");
        async move {
            http()
                .get(url)
                .bearer_auth(t)
                .send()
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(get(token.to_string()).await, 200);

    let revoked = node.tokens(&["revoke", &id]);
    assert!(
        revoked.status.success(),
        "{}",
        String::from_utf8_lossy(&revoked.stderr)
    );
    assert_eq!(get(token.to_string()).await, 401);

    let again = node.tokens(&["revoke", &id]);
    assert_eq!(again.status.code(), Some(1));
    shutdown.cancel();
}
