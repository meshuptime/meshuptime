//! The target is an actual HTTP server on loopback. It counts concurrent requests, not just
//! scheduled work. meshuptime's own check counters independently count the observed outcomes.

use super::{Node, TOKEN, client, native_host, save_measurement, sha256_file};
use anyhow::{Context, Result, ensure};
use axum::{Router, extract::State, routing::get};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const HOLD_MS: u64 = 250;
#[derive(Default)]
struct Counts {
    active: usize,
    peak: usize,
    completed: u64,
}
type Shared = Arc<Mutex<Counts>>;
async fn target(State(counts): State<Shared>) -> &'static str {
    {
        let mut s = counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.active += 1;
        s.peak = s.peak.max(s.active);
    }
    tokio::time::sleep(Duration::from_millis(HOLD_MS)).await;
    let mut s = counts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    s.active -= 1;
    s.completed += 1;
    "ok"
}

fn counter(text: &str, name: &str, labels: &[&str]) -> Result<u64> {
    let mut total = 0;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        if key.split('{').next() == Some(name) && labels.iter().all(|label| key.contains(label)) {
            total += value
                .trim()
                .parse::<u64>()
                .context("invalid metric count")?;
        }
    }
    Ok(total)
}

async fn profile(bin: &Path, monitors: u32, interval: u32) -> Result<Value> {
    let counts = Shared::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = Router::new()
        .route("/probe", get(target))
        .with_state(counts.clone());
    let serve = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut node = Node::with_probes(bin, "probe-bench", 5000, true)?;
    node.cli(&["init"])?;
    node.start()?;
    let http = client(TOKEN)?;
    node.ready(&http).await?;
    let metrics_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let read = || async {
        anyhow::Ok(
            metrics_client
                .get(format!("http://127.0.0.1:{}/metrics", node.metrics))
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?,
        )
    };
    for i in 0..monitors {
        http.post(format!("{}/api/v1/monitors", node.base()))
            .json(&json!({
                "name":format!("probe-{i}"), "interval_seconds":interval, "timeout_ms":2000,
                "check":{"type":"http","url":format!("http://{addr}/probe")}
            }))
            .send()
            .await?
            .error_for_status()?;
    }
    let completed = |text: &str| counter(text, "meshuptime_checks_total", &["type=\"http\""]);
    let ok = |text: &str| {
        counter(
            text,
            "meshuptime_checks_total",
            &["type=\"http\"", "outcome=\"up\""],
        )
    };
    let before = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let text = read().await?;
            if counter(&text, "meshuptime_monitors_assigned", &[])? == u64::from(monitors)
                && ok(&text)? >= u64::from(monitors)
            {
                return anyhow::Ok(text);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .context("workers never reached the requested healthy workload")??;
    let initial = {
        let mut s = counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.peak = s.active;
        s.completed
    };
    let start = Instant::now();
    tokio::time::sleep(Duration::from_secs(2 * u64::from(interval))).await;
    let after = read().await?;
    let elapsed = start.elapsed().as_secs_f64();
    let (responses, peak) = {
        let s = counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (s.completed - initial, s.peak)
    };
    let checks = completed(&after)? - completed(&before)?;
    let successful = ok(&after)? - ok(&before)?;
    ensure!(
        checks > 0 && peak > 0 && peak <= 8,
        "unexpected fixture or scheduler measurements"
    );
    let resources = node.resources("end of probe window");
    drop(node);
    serve.abort();
    Ok(
        json!({"monitors":monitors,"interval_s":interval,"elapsed_s":elapsed,"completed":checks,
        "successful":successful,"non_up":checks-successful,"checks_per_s":checks as f64/elapsed,
        "fixture_responses":responses,"peak_concurrent_at_target":peak,"resources":resources}),
    )
}

pub async fn run(root: &Path, label: &str, bin: Option<PathBuf>) -> Result<()> {
    let bin = bin.unwrap_or_else(|| root.join("target/release/meshuptime"));
    let agent = meshuptime_testkit::CorrosionBinary::locate_patched()?;
    let mut runs = Vec::new();
    for (monitors, interval) in [(20, 10), (100, 10), (100, 20)] {
        runs.push(profile(&bin, monitors, interval).await?);
    }
    save_measurement(
        root,
        label,
        "probes.json",
        &json!({"host":native_host(),
        "server_sha256":sha256_file(&bin),"corrosion_sha256":sha256_file(agent.path()),
        "topology":"one orchestrated node and one loopback HTTP target per profile",
        "hold_ms":HOLD_MS,"global_limit":16,"target_limit":8,"runs":runs}),
    )
}
