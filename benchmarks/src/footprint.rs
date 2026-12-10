//! Resource and interface counters at exact monitor counts. All targets are isolated fixtures.

use super::{create, docker::DockerMesh, save_measurement};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

pub async fn run(
    root: &Path,
    label: &str,
    image: &str,
    subnet: u8,
    single_node_only: bool,
) -> Result<()> {
    let output = if single_node_only {
        "single-node.json"
    } else {
        "footprint.json"
    };
    ensure!(
        !root
            .join("benchmarks/results")
            .join(label)
            .join(output)
            .exists(),
        "choose a new label"
    );
    let solo = DockerMesh::with_members(root, image, subnet, 5000, 1)?;
    let single = measure(&solo, &[0, 1_000]).await?;
    if single_node_only {
        return save_measurement(
            root,
            label,
            output,
            &json!({
                "environment":solo.environment(image)?, "heartbeat_ms":5000, "single_node":single
            }),
        );
    }
    drop(solo);
    let mesh = DockerMesh::new(root, image, subnet + 1, 5000)?;
    let phases = measure(&mesh, &[0, 1_000, 10_000]).await?;
    save_measurement(
        root,
        label,
        output,
        &json!({
            "environment": mesh.environment(image)?, "heartbeat_ms":5000, "single_node": single, "three_nodes": phases
        }),
    )
}

async fn measure(mesh: &DockerMesh, targets: &[usize]) -> Result<Vec<Value>> {
    let http = mesh.client().await?;
    let start = Instant::now();
    let mut phases = Vec::new();
    let mut previous = 0;
    for &target in targets {
        stream::iter(previous..target)
            .map(|i| {
                let (http, base) = (&http, &mesh.bases[0]);
                async move {
                    create(http, base, &format!("footprint-{i}"))
                        .await
                        .map_err(anyhow::Error::msg)
                }
            })
            .buffer_unordered(8)
            .try_for_each(|_| async { Ok(()) })
            .await?;
        tokio::time::timeout(Duration::from_secs(180), async {
            loop {
                let mut all = true;
                for base in &mesh.bases {
                    let summary: Value = http
                        .get(format!("{base}/api/v1/monitors/summary"))
                        .send()
                        .await?
                        .error_for_status()?
                        .json()
                        .await?;
                    all &= summary["total"].as_u64().context("summary missing total")?
                        == target as u64;
                }
                if all {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            anyhow::Ok(())
        })
        .await
        .context("not every replica reached the requested size")??;
        // Same quiet interval at each size. Leave heartbeats and periodic maintenance running.
        tokio::time::sleep(Duration::from_secs(15)).await;
        let resources = mesh.samples("settled")?;
        let mut network = Vec::new();
        for node in ['a', 'b', 'c'].into_iter().take(mesh.bases.len()) {
            let (rx, tx) = mesh.network_bytes(node)?;
            network.push(json!({"node":node,"elapsed_s":start.elapsed().as_secs_f64(),"rx_bytes":rx,"tx_bytes":tx}));
        }
        phases.push(json!({"monitors_per_replica":target,"resources":resources,"network":network}));
        eprintln!("{} replica(s): {target} monitors each", mesh.bases.len());
        previous = target;
    }
    Ok(phases)
}
