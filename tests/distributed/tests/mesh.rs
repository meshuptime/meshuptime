#![allow(clippy::unwrap_used, clippy::expect_used)]
//! D-tests on an orchestrated Docker mesh (`cargo xtask image`, then
//! `cargo xtask test distributed`). One mesh at a time: run with `--test-threads 1`.

use meshuptime_distributed_tests::{Mesh, create_monitor, ready, sees};
use std::time::Duration;

#[path = "mesh/partition.rs"]
mod partition;
#[path = "mesh/recovery.rs"]
mod recovery;

const CONVERGE: Duration = Duration::from_secs(240);

#[tokio::test]
async fn lossy_delayed_link_converges_before_and_after_healing() {
    let mesh = Mesh::up(3).await.unwrap();
    let token = mesh.token();
    let (a, b, c) = (
        mesh.base('a').unwrap(),
        mesh.base('b').unwrap(),
        mesh.base('c').unwrap(),
    );
    mesh.shape_link('c', true).unwrap();
    let impaired = async {
        let left = create_monitor(&a, &token, "from-healthy-node").await?;
        let right = create_monitor(&c, &token, "from-impaired-node").await?;
        for (reader, id) in [(&c, &left), (&a, &right), (&b, &right)] {
            sees(reader, &token, id, CONVERGE).await?;
        }
        anyhow::Ok(())
    }
    .await;
    mesh.shape_link('c', false).unwrap();
    impaired.unwrap();
    let fresh = create_monitor(&c, &token, "after-link-recovery")
        .await
        .unwrap();
    sees(&a, &token, &fresh, CONVERGE).await.unwrap();
}

#[tokio::test]
async fn d1_d2_writes_replicate_from_any_node() {
    let mesh = Mesh::up(3).await.unwrap();
    let token = mesh.token();
    for writer in ['a', 'b'] {
        let id = create_monitor(
            &mesh.base(writer).unwrap(),
            &token,
            &format!("from-{writer}"),
        )
        .await
        .unwrap();
        for reader in ['a', 'b', 'c'] {
            let took = sees(&mesh.base(reader).unwrap(), &token, &id, CONVERGE)
                .await
                .unwrap();
            println!("{writer} -> {reader}: {took:?}");
        }
    }
}

#[tokio::test]
async fn d3_a_lost_node_does_not_block_the_others_and_catches_up() {
    let mesh = Mesh::up(3).await.unwrap();
    let token = mesh.token();
    mesh.stop('c').unwrap();
    let id = create_monitor(&mesh.base('a').unwrap(), &token, "while-c-is-down")
        .await
        .unwrap();
    sees(&mesh.base('b').unwrap(), &token, &id, CONVERGE)
        .await
        .unwrap();
    let restart = std::time::Instant::now();
    mesh.start('c').unwrap();
    ready(&mesh.base('c').unwrap(), CONVERGE).await.unwrap();
    sees(&mesh.base('c').unwrap(), &token, &id, CONVERGE)
        .await
        .unwrap();
    println!(
        "member restart through readiness and the missed write: {:.2?}",
        restart.elapsed()
    );
}

#[tokio::test]
async fn application_partition_leaves_corrosion_alone() {
    let mesh = Mesh::up(3).await.unwrap();
    let token = mesh.token();
    let before = mesh.agent_pid('c');
    assert!(before.is_some(), "{}", mesh.logs('c'));
    mesh.partition('c', false, true).unwrap();
    let id = create_monitor(&mesh.base('a').unwrap(), &token, "during-app-partition")
        .await
        .unwrap();
    // The database mesh still replicates to C.
    sees(&mesh.base('c').unwrap(), &token, &id, CONVERGE)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(45)).await;
    assert_eq!(
        mesh.agent_pid('c'),
        before,
        "C's agent restarted although only the peer protocol was cut"
    );
    mesh.heal('c').unwrap();
}

#[tokio::test]
async fn d6_a_late_node_joins_and_serves_everything() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    use meshuptime_distributed_tests::http;
    use serde_json::Value;
    let mesh = Mesh::up(3).await?;
    let token = mesh.token();
    let a = mesh.base('a')?;
    let client = http();
    let get = |base: &str, route: &str| {
        client
            .get(format!("{base}/api/v1/{route}"))
            .bearer_auth(&token)
    };
    for i in 0..20 {
        create_monitor(&a, &token, &format!("before-d-{i}")).await?;
    }
    let expected: Value = get(&a, "monitors?limit=100")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(expected["items"].as_array().context("monitor list")?.len() == 20);
    for n in ['a', 'b', 'c'] {
        mesh.partition(n, true, false)?;
    }
    let isolated = async {
        mesh.admit('a', 'd')?;
        let d = mesh.base('d')?;
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                if client
                    .get(format!("{d}/livez"))
                    .send()
                    .await
                    .is_ok_and(|r| r.status() == 200)
                {
                    ensure!(
                        client.get(format!("{d}/readyz")).send().await?.status() == 503,
                        "new replica served before any replication"
                    );
                    return anyhow::Ok(());
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .context("new member never started its HTTP listener")??;
        anyhow::Ok(d)
    }
    .await;
    for n in ['a', 'b', 'c'] {
        mesh.heal(n)?;
    }
    let d = isolated?;
    ready(&d, CONVERGE).await?;
    let sys: Value = get(&d, "system")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let reg = format!("nodes/{}", sys["node_id"].as_str().context("node id")?);
    for n in ['a', 'b', 'c', 'd'] {
        let base = mesh.base(n)?;
        tokio::time::timeout(CONVERGE, async {
            loop {
                let state: Value = get(&base, "monitors?limit=100")
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                if state == expected && get(&base, &reg).send().await?.status() == 200 {
                    return anyhow::Ok(());
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .context("late member's registration or monitor revisions did not converge")??;
    }
    Ok(())
}
