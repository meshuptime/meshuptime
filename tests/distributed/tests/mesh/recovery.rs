use super::CONVERGE;
use anyhow::{Context, Result, ensure};
use meshuptime_distributed_tests::{Mesh, create_monitor, http, ready, sees};
use serde_json::Value;
use std::time::{Duration, Instant};

async fn view(base: &str, token: &str, path: &str) -> Result<Value> {
    Ok(http()
        .get(format!("{base}/api/v1/{path}"))
        .bearer_auth(token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

async fn actor(base: &str, token: &str, id: &str) -> Result<String> {
    view(base, token, &format!("nodes/{id}")).await?["corrosion_actor_id"]
        .as_str()
        .map(str::to_owned)
        .context("missing actor in node registration")
}

#[tokio::test]
async fn a_backup_restores_the_acknowledged_revision_and_seeds_a_new_member() -> Result<()> {
    let mesh = Mesh::up(1).await?;
    let token = mesh.token();
    let a = mesh.base('a')?;
    let system = view(&a, &token, "system").await?;
    let saved = create_monitor(&a, &token, "in-snapshot").await?;
    let monitor = format!("monitors/{saved}");
    let original = view(&a, &token, &monitor).await?;
    mesh.snapshot('a', false)?;
    let later = create_monitor(&a, &token, "after-snapshot").await?;
    mesh.stop('a')?;
    mesh.snapshot('a', true)?;
    mesh.start('a')?;
    let a = mesh.base('a')?;
    ready(&a, CONVERGE).await?;
    let restored = view(&a, &token, "system").await?;
    ensure!(
        restored["cluster_id"] == system["cluster_id"] && restored["node_id"] == system["node_id"]
    );
    ensure!(
        view(&a, &token, &monitor).await? == original,
        "restored a different revision"
    );
    ensure!(
        http()
            .get(format!("{a}/api/v1/monitors/{later}"))
            .bearer_auth(&token)
            .send()
            .await?
            .status()
            == 404,
        "restore served data newer than its snapshot"
    );
    mesh.admit('a', 'b')?;
    let b = mesh.base('b')?;
    ready(&b, CONVERGE).await?;
    sees(&b, &token, &saved, CONVERGE).await?;
    ensure!(view(&b, &token, &monitor).await? == original);
    let fresh = create_monitor(&b, &token, "from-new-member-after-restore").await?;
    sees(&a, &token, &fresh, CONVERGE).await?;
    Ok(())
}

#[tokio::test]
async fn ip_change_renews_the_certificate_and_keeps_replicating() -> Result<()> {
    let mesh = Mesh::up(3).await?;
    let token = mesh.token();
    let a = mesh.base('a')?;
    let b = mesh.base('b')?;
    let before = mesh.state('c')?;
    let id = before["node_id"].as_str().context("node id")?;
    let generation = before["credential_generation"]
        .as_u64()
        .context("generation")?;
    let old_actor = actor(&mesh.base('c')?, &token, id).await?;
    let changed_at = Instant::now();
    let ip = mesh.move_member('c')?;
    let c = mesh.base('c')?;
    ready(&c, CONVERGE).await?;
    let new_peer = format!("{ip}:8790");
    tokio::time::timeout(CONVERGE, async {
        loop {
            let now = mesh.state('c')?;
            let remote = mesh.state('a')?;
            ensure!(
                now["node_id"] == id && now["cluster_id"] == before["cluster_id"],
                "identity changed"
            );
            if now["credential_generation"]
                .as_u64()
                .is_some_and(|g| g > generation)
                && now["certificate"]["serial_hex"] != before["certificate"]["serial_hex"]
                && now["endpoints"]["peer"] == new_peer
                && remote["peers"].as_array().is_some_and(|peers| {
                    peers
                        .iter()
                        .any(|p| p["node_id"] == id && p["endpoints"]["peer"] == new_peer)
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("certificate renewal or discovery of the moved peer timed out")??;
    ensure!(
        actor(&c, &token, id).await? == old_actor,
        "database actor changed"
    );
    let outgoing = create_monitor(&c, &token, "from-new-address").await?;
    let incoming = create_monitor(&a, &token, "to-new-address").await?;
    for (base, monitor) in [(&b, &outgoing), (&a, &outgoing), (&c, &incoming)] {
        sees(base, &token, monitor, CONVERGE).await?;
    }
    println!(
        "new address, renewed certificate and bidirectional replication in {:.2?}",
        changed_at.elapsed()
    );
    Ok(())
}

#[tokio::test]
async fn d4_stalled_database_drains_only_its_app_and_recovers_after_restart() -> Result<()> {
    let mesh = Mesh::up(3).await?;
    let token = mesh.token();
    let a = mesh.base('a')?;
    let b = mesh.base('b')?;
    let c = mesh.base('c')?;
    let saved = create_monitor(&b, &token, "acknowledged-before-agent-loss").await?;
    sees(&a, &token, &saved, CONVERGE).await?;
    let pid = mesh.agent_pid('b').context("agent pid")?;
    let client = http();
    mesh.signal_agent('b', pid, "STOP")?;
    let failure = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            if client.get(format!("{b}/readyz")).send().await?.status() == 503 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        for (base, probe) in [(&a, "readyz"), (&b, "livez"), (&c, "readyz")] {
            client
                .get(format!("{base}/{probe}"))
                .send()
                .await?
                .error_for_status()?;
        }
        let while_down = create_monitor(&a, &token, "while-agent-is-down").await?;
        sees(&c, &token, &while_down, CONVERGE).await?;
        Ok::<_, anyhow::Error>(while_down)
    })
    .await;
    let restarted = Instant::now();
    mesh.signal_agent('b', pid, "KILL")?;
    let while_down = failure.context("stalled agent did not drain only its app")??;
    ready(&b, CONVERGE).await?;
    ensure!(
        mesh.agent_pid('b').is_some_and(|new| new != pid),
        "agent was not replaced"
    );
    for monitor in [&saved, &while_down] {
        sees(&b, &token, monitor, CONVERGE).await?;
    }
    let fresh = create_monitor(&b, &token, "after-agent-restart").await?;
    sees(&a, &token, &fresh, CONVERGE).await?;
    println!(
        "agent restart, readiness and successful replication in {:.2?}",
        restarted.elapsed()
    );
    Ok(())
}

#[tokio::test]
async fn d8_a_wiped_database_cannot_reuse_its_actors_verified_sync() -> Result<()> {
    let mesh = Mesh::up(3).await?;
    let token = mesh.token();
    let a = mesh.base('a')?;
    let b = mesh.base('b')?;
    let c = mesh.base('c')?;
    let sys = view(&c, &token, "system").await?;
    let id = sys["node_id"].as_str().context("node id")?;
    let old_actor = mesh.verified_actor('c')?;
    ensure!(old_actor == actor(&c, &token, id).await?);
    let saved = create_monitor(&a, &token, "before-database-loss").await?;
    sees(&c, &token, &saved, CONVERGE).await?;
    mesh.stop('c')?;
    mesh.set_database_aside('c')?;
    // Block at the two survivors so the partition already exists when C opens its new database.
    mesh.partition('a', true, false)?;
    mesh.partition('b', true, false)?;
    let withheld = async {
        mesh.start('c')?;
        // Docker can allocate a different ephemeral host port after stop/start.
        let c = mesh.base('c')?;
        let client = http();
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                if client
                    .get(format!("{c}/livez"))
                    .send()
                    .await
                    .is_ok_and(|r| r.status() == 200)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .context("wiped member never became live")?;
        // The Compose fixture sets warmup_timeout_ms=30000. Require an actual response throughout.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(33) {
            ensure!(
                client.get(format!("{c}/readyz")).send().await?.status() == 503,
                "new actor became ready without any replication"
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let heal_a = mesh.heal('a');
    mesh.heal('b')?;
    heal_a?;
    withheld?;
    let healed = Instant::now();
    let c = mesh.base('c')?;
    ready(&c, CONVERGE).await?;
    let now = view(&c, &token, "system").await?;
    ensure!(now["node_id"] == id && now["cluster_id"] == sys["cluster_id"]);
    ensure!(view(&c, &token, "system/health").await?["readiness"]["warmup"] == "complete");
    let new_actor = mesh.verified_actor('c')?;
    ensure!(new_actor != old_actor, "database actor did not change");
    sees(&c, &token, &saved, CONVERGE).await?;
    let fresh = create_monitor(&c, &token, "after-database-loss").await?;
    for base in [&a, &b, &c] {
        sees(base, &token, &fresh, CONVERGE).await?;
        tokio::time::timeout(CONVERGE, async {
            while actor(base, &token, id).await? != new_actor {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("registration never converged to the verified actor")??;
    }
    println!(
        "replacement retained member ID; sync, registration and fresh writes after heal in {:.2?}",
        healed.elapsed()
    );
    Ok(())
}
