//! Separate the database's HTTP API from meshuptime. Writes are single-row transactions with
//! no retry; remote reads poll the primary key and check its value.

use super::{latency, native_host, save_measurement, sha256_file};
use anyhow::{Context, Result, ensure};
use corrosion_client::{
    ClientConfig, CorrosionClient, Error, Idempotency, Statement, WriteDisposition,
};
use futures::{StreamExt, stream};
use meshuptime_pqtls::{
    pki::{CertificateAuthority, KeyKind, Validity},
    policy::TransportPolicy,
};
use meshuptime_testkit::{CorrosionBinary, CorrosionNode, NodeOptions, NodeTls, TlsPolicySettings};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::Path,
    time::{Duration, Instant},
};

const VALUE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn client(node: &CorrosionNode) -> Result<CorrosionClient> {
    let mut config = ClientConfig::new(node.api_url());
    config.bearer_token = Some(node.token().to_owned().into());
    config.retry.max_attempts = 1;
    Ok(CorrosionClient::new(config)?)
}

async fn insert(client: &CorrosionClient, key: String) -> Result<(), Error> {
    client
        .transaction(
            &[Statement::new("INSERT INTO kv (k,v) VALUES (?,?)")
                .bind(key)
                .bind(VALUE)],
            Idempotency::NotIdempotent,
        )
        .await?;
    Ok(())
}

async fn visible(client: &CorrosionClient, key: &str, since: Instant) -> Result<Duration> {
    let select = Statement::new("SELECT v FROM kv WHERE k = ?").bind(key);
    loop {
        let result = client.query(&select).await?;
        if let Some(row) = result.rows.first() {
            ensure!(row.get::<String>("v")? == VALUE, "wrong replicated value");
            return Ok(since.elapsed());
        }
        ensure!(
            since.elapsed() < Duration::from_secs(60),
            "missing replicated row {key}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn throughput(c: &CorrosionClient, concurrency: usize) -> Result<Value> {
    const ROWS: usize = 2048;
    let mut work = stream::iter(0..ROWS)
        .map(|i| async move {
            let start = Instant::now();
            insert(c, format!("w{concurrency}-{i}"))
                .await
                .map(|()| start.elapsed())
        })
        .buffer_unordered(concurrency);
    let (mut durations, mut errors, mut timeouts, mut ambiguous) = (Vec::new(), 0, 0, 0);
    let start = Instant::now();
    while let Some(result) = work.next().await {
        match result {
            Ok(took) => durations.push(took),
            Err(e) => {
                errors += 1;
                timeouts += usize::from(matches!(e, Error::Timeout { .. }));
                ambiguous += usize::from(e.write_disposition() == WriteDisposition::Unknown);
            }
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let rows = c
        .query(
            &Statement::new("SELECT COUNT(*) AS n FROM kv WHERE k LIKE ?")
                .bind(format!("w{concurrency}-%")),
        )
        .await?;
    let stored = rows
        .rows
        .first()
        .context("missing row count")?
        .get::<i64>("n")?;
    ensure!(
        stored >= i64::try_from(durations.len())?,
        "acknowledged transaction missing"
    );
    Ok(
        json!({"concurrency":concurrency,"attempts":ROWS,"acknowledged":durations.len(),"errors":errors,
        "timeouts":timeouts,"ambiguous":ambiguous,"stored":stored,"elapsed_s":elapsed,
        "acknowledged_per_s":durations.len() as f64/elapsed,"latency":latency(&durations)}),
    )
}

async fn rate(
    a: &CorrosionClient,
    b: &CorrosionClient,
    c: &CorrosionClient,
    rate: u32,
    n: usize,
) -> Result<Value> {
    let mut observers = tokio::task::JoinSet::new();
    let interval = Duration::from_secs_f64(1.0 / f64::from(rate));
    let start = Instant::now();
    for i in 0..n {
        let tick = Instant::now();
        let key = format!("r{rate}-{i}");
        insert(a, key.clone()).await?;
        let ack = Instant::now();
        let (b, c) = (b.clone(), c.clone());
        observers
            .spawn(async move { tokio::try_join!(visible(&b, &key, ack), visible(&c, &key, ack)) });
        tokio::time::sleep(interval.saturating_sub(tick.elapsed())).await;
    }
    let (mut to_b, mut to_c) = (Vec::new(), Vec::new());
    while let Some(result) = observers.join_next().await {
        let (b, c) = result??;
        to_b.push(b);
        to_c.push(c);
    }
    Ok(
        json!({"rate_per_s":rate,"writes":n,"elapsed_s":start.elapsed().as_secs_f64(),
        "to_b":latency(&to_b),"to_c":latency(&to_c)}),
    )
}

pub async fn run(root: &Path, label: &str) -> Result<()> {
    let bin = CorrosionBinary::locate_patched()?;
    let options = NodeOptions {
        schema_dirs: vec![root.join("crates/testkit/fixtures/kv-schema")],
        ..NodeOptions::default()
    };
    let solo = CorrosionNode::start(&bin, options.clone()).await?;
    let raw = client(&solo)?;
    let mut writes = Vec::new();
    for concurrency in [1, 8, 32] {
        writes.push(throughput(&raw, concurrency).await?);
    }
    drop(raw);
    drop(solo);

    let keys = tempfile::tempdir()?;
    let ca = CertificateAuthority::generate("benchmark", KeyKind::MlDsa65, Validity::days(1))?;
    let ca_file = keys.path().join("ca.pem");
    ca.write_certificate(&ca_file)?;
    let policy = TransportPolicy::approved();
    let mut nodes = Vec::new();
    let mut seed: Option<SocketAddr> = None;
    for name in ["a", "b", "c"] {
        let file = |suffix| keys.path().join(format!("{name}-{suffix}"));
        ca.issue_server(
            name,
            &[std::net::Ipv4Addr::LOCALHOST.into()],
            KeyKind::MlDsa65,
            Validity::days(1),
        )?
        .write_files(&file("server.pem"), &file("server.key"))?;
        ca.issue_client(name, KeyKind::MlDsa65, Validity::days(1))?
            .write_files(&file("client.pem"), &file("client.key"))?;
        let tls = NodeTls {
            cert_file: file("server.pem"),
            key_file: file("server.key"),
            ca_file: ca_file.clone(),
            client: Some((file("client.pem"), file("client.key"))),
            policy: TlsPolicySettings {
                kx_groups: Some(policy.corrosion_kx_groups()),
                signature_schemes: Some(policy.corrosion_signature_schemes()),
                session_resumption: Some(false),
                crl_file: None,
            },
        };
        let node = CorrosionNode::start(
            &bin,
            NodeOptions {
                tls: Some(tls),
                bootstrap: seed.into_iter().collect(),
                ..options.clone()
            },
        )
        .await?;
        seed.get_or_insert(node.gossip_addr());
        nodes.push(node);
    }
    let (a, b, c) = (client(&nodes[0])?, client(&nodes[1])?, client(&nodes[2])?);
    insert(&a, "warmup".into()).await?;
    let ack = Instant::now();
    tokio::try_join!(visible(&b, "warmup", ack), visible(&c, "warmup", ack))?;
    let mut replication = Vec::new();
    for (per_s, n) in [(1, 30), (10, 100), (50, 200)] {
        replication.push(rate(&a, &b, &c, per_s, n).await?);
    }
    save_measurement(
        root,
        label,
        "corrosion.json",
        &json!({"host":native_host(),
        "corrosion_sha256":sha256_file(bin.path()), "corrosion_version":"1.0.0 with repository patches",
        "value_bytes":VALUE.len(),"poll_ms":5,"max_attempts":1,"single_agent_writes":writes,
        "three_agent_pq_loopback_replication":replication}),
    )
}
