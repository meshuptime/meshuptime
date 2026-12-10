#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The harness itself, against the real pinned Corrosion binary.

use meshuptime_testkit::{
    CorrosionBinary, CorrosionCluster, CorrosionNode, NodeOptions, eventually, repo_root,
};
use std::time::Duration;

fn kv_options() -> NodeOptions {
    NodeOptions {
        schema_dirs: vec![repo_root().join("crates/testkit/fixtures/kv-schema")],
        ..NodeOptions::default()
    }
}

async fn post(node: &CorrosionNode, path: &str, body: serde_json::Value) -> (u16, String) {
    let resp = reqwest::Client::new()
        .post(node.api_url().join(path).unwrap())
        .bearer_auth(node.token())
        .json(&body)
        .send()
        .await
        .unwrap();
    (resp.status().as_u16(), resp.text().await.unwrap())
}

async fn put_kv(node: &CorrosionNode, k: &str, v: &str) {
    let (status, body) = post(
        node,
        "v1/transactions",
        serde_json::json!([{"query":"INSERT INTO kv (k, v) VALUES (?, ?)","params":[k, v]}]),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

async fn get_kv(node: &CorrosionNode, k: &str) -> Option<String> {
    let (status, body) = post(
        node,
        "v1/queries",
        serde_json::json!({"query":"SELECT v FROM kv WHERE k = ?","params":[k]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|ev| {
            ev.get("row")
                .and_then(|r| r[1][0].as_str().map(str::to_string))
        })
}

#[tokio::test]
async fn node_starts_and_answers_query() {
    let bin = CorrosionBinary::locate().unwrap();
    let node = CorrosionNode::start(&bin, kv_options()).await.unwrap();
    let (status, body) = post(&node, "v1/queries", serde_json::json!("SELECT 1")).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"eoq\""));
}

#[tokio::test]
async fn wrong_token_is_rejected() {
    let bin = CorrosionBinary::locate().unwrap();
    let node = CorrosionNode::start(&bin, kv_options()).await.unwrap();
    let status = reqwest::Client::new()
        .post(node.api_url().join("v1/queries").unwrap())
        .bearer_auth("wrong")
        .json(&serde_json::json!("SELECT 1"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status.as_u16(), 401);
}

#[tokio::test]
async fn node_restart_keeps_data() {
    let bin = CorrosionBinary::locate().unwrap();
    let mut node = CorrosionNode::start(&bin, kv_options()).await.unwrap();
    put_kv(&node, "a", "1").await;
    node.stop().await.unwrap();
    node.start_again().await.unwrap();
    assert_eq!(get_kv(&node, "a").await.as_deref(), Some("1"));
}

#[tokio::test]
async fn two_node_cluster_replicates() {
    let bin = CorrosionBinary::locate().unwrap();
    let cluster = CorrosionCluster::start(2, &bin, kv_options())
        .await
        .unwrap();
    put_kv(&cluster.nodes[0], "k", "from-0").await;
    let seen = eventually(
        Duration::from_secs(30),
        Duration::from_millis(200),
        || async {
            get_kv(&cluster.nodes[1], "k")
                .await
                .ok_or_else(|| "not replicated yet".to_string())
        },
    )
    .await
    .unwrap();
    assert_eq!(seen, "from-0");
}

#[tokio::test]
async fn drop_kills_process() {
    let bin = CorrosionBinary::locate().unwrap();
    let node = CorrosionNode::start(&bin, kv_options()).await.unwrap();
    let pid = node.pid();
    drop(node);
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(!alive, "corrosion pid {pid} still alive after drop");
}

#[tokio::test]
async fn mtls_material_is_generated_by_corrosion() {
    let bin = CorrosionBinary::locate().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ips = ["127.0.0.1".parse().unwrap()];
    let tls = meshuptime_testkit::tls::generate(&bin, &ips, dir.path()).unwrap();
    assert!(tls.ca_cert.exists() && tls.client_cert.exists() && tls.servers[0].cert.exists());
}
