#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Multi-node loopback clusters of the real pinned Corrosion binary: replication, concurrent
//! revisions, CRDT merge characterization, compaction, mTLS, standalone→mesh, an additive
//! schema upgrade, and the mixed-version writes for schemas 6, 7 and 8.

use corrosion_client::{ClientConfig, CorrosionClient, Idempotency, SqlValue, Statement};
use meshuptime_domain::ids::{MonitorId, RevisionId};
use meshuptime_domain::monitor::{
    CompactionPolicy, MonitorRevision, ProbeState, ProbeVerdict, RevisionMeta, leaves_of,
    plan_compaction, select_head,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::contract::{identity, monitor_id, revision, revision_id, spec_body};
use meshuptime_storage::{MonitorRepository, MonitorRevisionRepository, StorageHealth};
use meshuptime_storage_corrosion::map::revision_params;
use meshuptime_storage_corrosion::schema::FILES;
use meshuptime_storage_corrosion::{CorrosionStore, sql};
use meshuptime_testkit::{
    CorrosionBinary, CorrosionCluster, CorrosionNode, NodeOptions, eventually, repo_root, tls,
};
use std::collections::{BTreeSet, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const CONVERGE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(250);
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// The tests in this file start up to four agents each; the testkit caps a test binary at six,
/// so running them concurrently could deadlock on that cap. Run them one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn bin() -> CorrosionBinary {
    CorrosionBinary::locate().unwrap()
}

fn raw(node: &CorrosionNode) -> CorrosionClient {
    let mut cfg = ClientConfig::new(node.api_url());
    cfg.bearer_token = Some(node.token().to_string().into());
    CorrosionClient::new(cfg).unwrap()
}

fn store(node: &CorrosionNode) -> CorrosionStore {
    CorrosionStore::new(raw(node))
}

/// Valid revisions of `m` on one node, and the head and conflicts the domain rule selects.
#[derive(Debug, PartialEq, Eq)]
struct View {
    revisions: BTreeSet<RevisionId>,
    head: RevisionId,
    conflicts: Vec<RevisionId>,
}

async fn view(s: &CorrosionStore, m: MonitorId) -> Result<View, String> {
    let revs: Vec<MonitorRevision> = s
        .revisions_for(&[m])
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|r| r.map_err(|bad| format!("{bad:?}")))
        .collect::<Result<_, _>>()?;
    let leaves = leaves_of(&revs);
    let hv =
        select_head(&leaves).ok_or_else(|| format!("no head among {} revisions", revs.len()))?;
    Ok(View {
        revisions: revs.iter().map(|r| r.revision_id).collect(),
        head: hv.head.revision_id,
        conflicts: hv.conflicts.iter().map(|r| r.revision_id).collect(),
    })
}

/// Wait until every store shows `want` for monitor `m`.
async fn converge(stores: &[&CorrosionStore], m: MonitorId, want: &View, within: Duration) {
    eventually(within, POLL, || async {
        for (i, s) in stores.iter().enumerate() {
            let got = view(s, m).await?;
            if &got != want {
                return Err(format!("node {i}: {got:?}"));
            }
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|e| panic!("did not converge to {want:?}: {e}"));
}

#[tokio::test]
async fn three_nodes_replicate_monitor_writes() {
    let _serial = SERIAL.lock().await;
    let cluster = CorrosionCluster::start(3, &bin(), NodeOptions::default())
        .await
        .unwrap();
    let stores: Vec<CorrosionStore> = cluster.nodes.iter().map(store).collect();
    let m = monitor_id(1);
    let root = revision(m, revision_id(1), None, 1_000, spec_body("v1"), None);
    let edit = revision(
        m,
        revision_id(2),
        Some(revision_id(1)),
        2_000,
        spec_body("v2"),
        None,
    );
    stores[0].create(&identity(m), &root).await.unwrap();
    stores[0].append(&edit).await.unwrap();
    let want = View {
        revisions: [revision_id(1), revision_id(2)].into(),
        head: revision_id(2),
        conflicts: vec![],
    };
    let started = Instant::now();
    converge(&stores.iter().collect::<Vec<_>>(), m, &want, CONVERGE).await;
    for s in &stores[1..] {
        assert_eq!(s.get_identity(m).await.unwrap(), Some(Ok(identity(m))));
    }
    println!("3-node replication converged in {:?}", started.elapsed());
}

#[tokio::test]
async fn concurrent_sibling_revisions_converge() {
    let _serial = SERIAL.lock().await;
    let cluster = CorrosionCluster::start(3, &bin(), NodeOptions::default())
        .await
        .unwrap();
    let stores: Vec<CorrosionStore> = cluster.nodes.iter().map(store).collect();
    let all: Vec<&CorrosionStore> = stores.iter().collect();
    let m = monitor_id(2);
    let root = revision(m, revision_id(10), None, 1_000, spec_body("root"), None);
    stores[0].create(&identity(m), &root).await.unwrap();
    let only_root = View {
        revisions: [revision_id(10)].into(),
        head: revision_id(10),
        conflicts: vec![],
    };
    converge(&all, m, &only_root, CONVERGE).await;

    // Two nodes edit the same parent at once, with equal clocks: the larger id must win
    // everywhere, and the other sibling is reported as a conflict.
    let a = revision(
        m,
        revision_id(20),
        Some(revision_id(10)),
        2_000,
        spec_body("edit on node 0"),
        None,
    );
    let b = revision(
        m,
        revision_id(21),
        Some(revision_id(10)),
        2_000,
        spec_body("edit on node 1"),
        None,
    );
    let (ra, rb) = tokio::join!(stores[0].append(&a), stores[1].append(&b));
    ra.unwrap();
    rb.unwrap();
    let want = View {
        revisions: [revision_id(10), revision_id(20), revision_id(21)].into(),
        head: revision_id(21),
        conflicts: vec![revision_id(20)],
    };
    converge(&all, m, &want, CONVERGE).await;
}

fn probe(sql: &'static str, params: Vec<SqlValue>) -> Statement {
    params
        .into_iter()
        .fold(Statement::new(sql), Statement::bind)
}

async fn probe_row(c: &CorrosionClient) -> Result<(String, String, String), String> {
    let rows = c
        .query(&Statement::new(
            "SELECT a, b, c FROM crdt_probe WHERE id = 'x'",
        ))
        .await
        .map_err(|e| e.to_string())?
        .rows;
    let row = rows.first().ok_or("no row yet")?;
    Ok((
        row.get("a").unwrap(),
        row.get("b").unwrap(),
        row.get("c").unwrap(),
    ))
}

async fn set_column(c: &CorrosionClient, column: &str, value: &str) {
    let sql: &'static str = match column {
        "a" => "UPDATE crdt_probe SET a = ? WHERE id = 'x'",
        "b" => "UPDATE crdt_probe SET b = ? WHERE id = 'x'",
        _ => "UPDATE crdt_probe SET c = ? WHERE id = 'x'",
    };
    c.transaction(
        &[probe(sql, vec![value.into()])],
        Idempotency::NotIdempotent,
    )
    .await
    .unwrap();
}

/// Documents why ADR-0004 gives every row a single writer: Corrosion merges a row written
/// on two disconnected nodes column by column (higher `col_version`, then larger value), so
/// the result can be a row neither node wrote, and the later write does not win.
#[tokio::test]
async fn crdt_column_merge_characterization() {
    let _serial = SERIAL.lock().await;
    let opts = NodeOptions {
        schema_dirs: vec![repo_root().join("crates/storage-corrosion/tests/fixtures/crdt-probe")],
        ..NodeOptions::default()
    };
    let mut cluster = CorrosionCluster::start(2, &bin(), opts).await.unwrap();
    let insert = "INSERT INTO crdt_probe (id, a, b, c) VALUES ('x', 'init', 'init', 'init')";
    raw(&cluster.nodes[0])
        .transaction(&[Statement::new(insert)], Idempotency::NotIdempotent)
        .await
        .unwrap();
    let init = ("init".to_string(), "init".to_string(), "init".to_string());
    let c1 = raw(&cluster.nodes[1]);
    eventually(CONVERGE, POLL, || async {
        let row = probe_row(&c1).await?;
        if row == init {
            Ok(())
        } else {
            Err(format!("{row:?}"))
        }
    })
    .await
    .unwrap();

    // Partition: node 1 is down while node 0 writes; then node 0 is down while node 1 writes.
    cluster.nodes[1].stop().await.unwrap();
    let c0 = raw(&cluster.nodes[0]);
    set_column(&c0, "a", "n0-first").await;
    set_column(&c0, "a", "n0-second").await; // a: col_version 3 on node 0
    set_column(&c0, "c", "zeta").await; // c: col_version 2, the larger value
    cluster.nodes[0].stop().await.unwrap();
    cluster.nodes[1].start_again().await.unwrap();
    set_column(&c1, "a", "n1-only").await; // a: col_version 2 on node 1
    set_column(&c1, "b", "n1-only").await; // b: col_version 2, node 0 still has 1
    set_column(&c1, "c", "alpha").await; // c: col_version 2, written last but smaller
    assert_eq!(
        probe_row(&c1).await.unwrap(),
        ("n1-only".into(), "n1-only".into(), "alpha".into())
    );

    // Heal.
    cluster.nodes[0].start_again().await.unwrap();
    let merged = (
        "n0-second".to_string(),
        "n1-only".to_string(),
        "zeta".to_string(),
    );
    let started = Instant::now();
    eventually(Duration::from_secs(180), POLL, || async {
        for c in [&c0, &c1] {
            let row = probe_row(c).await?;
            if row != merged {
                return Err(format!("{row:?}"));
            }
        }
        Ok(())
    })
    .await
    .unwrap_or_else(|e| panic!("expected per-column merge {merged:?}: {e}"));
    println!("column merge converged {:?} after heal", started.elapsed());
}

#[tokio::test]
async fn compaction_replicates_and_head_unchanged() {
    let _serial = SERIAL.lock().await;
    let cluster = CorrosionCluster::start(3, &bin(), NodeOptions::default())
        .await
        .unwrap();
    let stores: Vec<CorrosionStore> = cluster.nodes.iter().map(store).collect();
    let all: Vec<&CorrosionStore> = stores.iter().collect();
    let m = monitor_id(3);
    // A 30-revision chain, all older than the policy's minimum age.
    let chain: Vec<MonitorRevision> = (0..30u128)
        .map(|i| {
            let parent = (i > 0).then(|| revision_id(100 + i - 1));
            let clock = 1_000 + i64::try_from(i).unwrap() * 1_000;
            revision(
                m,
                revision_id(100 + i),
                parent,
                clock,
                spec_body(&format!("v{i}")),
                None,
            )
        })
        .collect();
    stores[0].create(&identity(m), &chain[0]).await.unwrap();
    for r in &chain[1..] {
        stores[0].append(r).await.unwrap();
    }
    let before = View {
        revisions: chain.iter().map(|r| r.revision_id).collect(),
        head: revision_id(129),
        conflicts: vec![],
    };
    converge(&all, m, &before, CONVERGE).await;

    // Plan on node 1 (any node may compact) and delete through node 2.
    let revs: Vec<MonitorRevision> = stores[1]
        .revisions_for(&[m])
        .await
        .unwrap()
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let metas: Vec<RevisionMeta> = revs
        .iter()
        .map(|r| RevisionMeta {
            revision_id: r.revision_id,
            parent: r.parent,
            clock: r.clock,
            created_at: r.created_at,
        })
        .collect();
    let leaves: HashSet<RevisionId> = leaves_of(&revs)
        .iter()
        .map(|l| l.revision.revision_id)
        .collect();
    let plan = plan_compaction(
        &metas,
        revision_id(129),
        &leaves,
        TimestampMs(i64::MAX / 2),
        &CompactionPolicy::default(),
    );
    assert_eq!(
        plan,
        (100..105).map(revision_id).collect::<Vec<_>>(),
        "the five oldest, oldest first"
    );
    assert_eq!(stores[2].delete(&plan).await.unwrap(), 5);

    let after = View {
        revisions: (105..130).map(revision_id).collect(),
        head: revision_id(129),
        conflicts: vec![],
    };
    converge(&all, m, &after, CONVERGE).await;
    assert_eq!(
        stores[2].delete(&plan).await.unwrap(),
        0,
        "a second run deletes nothing"
    );
    for s in &stores {
        assert_eq!(
            s.get_identity(m).await.unwrap(),
            Some(Ok(identity(m))),
            "identity rows are never deleted"
        );
    }
}

async fn has_monitor(s: &CorrosionStore, m: MonitorId) -> bool {
    matches!(s.get_identity(m).await, Ok(Some(Ok(_))))
}

/// Proves the client-certificate requirement itself. The rogue holds a server certificate from
/// the mesh CA and trusts that CA, so server authentication succeeds in both directions, but it
/// has no client certificate. The only difference between the two meshes below is
/// `[gossip.tls.client]`: the enforcing mesh keeps the rogue out, and the negative control shows
/// the same rogue replicating into a mesh that does not require client certificates.
#[tokio::test]
async fn mtls_requires_client_certificates() {
    let _serial = SERIAL.lock().await;
    let bin = bin();
    let certs = tempfile::tempdir().unwrap();
    let ca = tls::generate(&bin, &[LOOPBACK; 4], certs.path()).unwrap();
    // Server certificate from the mesh CA, no client certificate.
    let rogue_tls = ca.node_tls(2, false).unwrap();
    let (m_mesh, m_rogue, m_rogue2) = (monitor_id(40), monitor_id(41), monitor_id(42));
    let create = |m: MonitorId, n: u128| {
        (
            identity(m),
            revision(m, revision_id(n), None, 1_000, spec_body("x"), None),
        )
    };

    {
        // Enforcing mesh.
        let n0 = CorrosionNode::start(
            &bin,
            NodeOptions {
                tls: ca.node_tls(0, true),
                ..NodeOptions::default()
            },
        )
        .await
        .unwrap();
        let n1 = CorrosionNode::start(
            &bin,
            NodeOptions {
                tls: ca.node_tls(1, true),
                bootstrap: vec![n0.gossip_addr()],
                ..NodeOptions::default()
            },
        )
        .await
        .unwrap();
        let rogue = CorrosionNode::start(
            &bin,
            NodeOptions {
                tls: Some(rogue_tls.clone()),
                bootstrap: vec![n0.gossip_addr()],
                ..NodeOptions::default()
            },
        )
        .await
        .unwrap();
        let (s0, s1, sr) = (store(&n0), store(&n1), store(&rogue));
        let written = Instant::now();
        let (i, r) = create(m_mesh, 40);
        s0.create(&i, &r).await.unwrap();
        let (i, r) = create(m_rogue, 41);
        sr.create(&i, &r).await.unwrap();
        // Positive control: the enrolled peer receives the write over mTLS.
        eventually(CONVERGE, POLL, || async {
            if has_monitor(&s1, m_mesh).await {
                Ok(())
            } else {
                Err("not yet".to_string())
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_secs(30).saturating_sub(written.elapsed())).await;
        for (name, s) in [("n0", &s0), ("n1", &s1)] {
            assert!(
                !has_monitor(s, m_rogue).await,
                "{name} accepted rows from a peer without a client certificate"
            );
        }
        assert!(
            !has_monitor(&sr, m_mesh).await,
            "the rogue received mesh data"
        );
        assert!(
            n0.logs().contains("handshake"),
            "n0 refused the rogue's connections at the TLS handshake:\n{}",
            n0.logs()
        );
    }

    // Negative control: without the client-certificate requirement the same rogue gets in.
    let open = CorrosionNode::start(
        &bin,
        NodeOptions {
            tls: ca.node_tls(3, false),
            ..NodeOptions::default()
        },
    )
    .await
    .unwrap();
    let rogue = CorrosionNode::start(
        &bin,
        NodeOptions {
            tls: Some(rogue_tls),
            bootstrap: vec![open.gossip_addr()],
            ..NodeOptions::default()
        },
    )
    .await
    .unwrap();
    let (so, sr) = (store(&open), store(&rogue));
    let (i, r) = create(m_rogue2, 42);
    sr.create(&i, &r).await.unwrap();
    eventually(CONVERGE, POLL, || async {
        if has_monitor(&so, m_rogue2).await {
            Ok(())
        } else {
            Err("not yet".to_string())
        }
    })
    .await
    .unwrap_or_else(|e| {
        panic!("negative control: without client-certificate checks the rogue should get in: {e}")
    });
}

#[tokio::test]
async fn standalone_to_mesh_upgrade() {
    let _serial = SERIAL.lock().await;
    let bin = bin();
    // Standalone: plaintext loopback gossip, no peers.
    let mut a = CorrosionNode::start(&bin, NodeOptions::default())
        .await
        .unwrap();
    let m = monitor_id(50);
    let root = revision(
        m,
        revision_id(50),
        None,
        1_000,
        spec_body("standalone"),
        None,
    );
    let edit = revision(
        m,
        revision_id(51),
        Some(revision_id(50)),
        2_000,
        spec_body("standalone edit"),
        None,
    );
    store(&a).create(&identity(m), &root).await.unwrap();
    store(&a).append(&edit).await.unwrap();

    // Mesh: mTLS, a new gossip address with external_addr set, joined to a fresh node.
    let certs = tempfile::tempdir().unwrap();
    let ca = tls::generate(&bin, &[LOOPBACK, LOOPBACK], certs.path()).unwrap();
    let b = CorrosionNode::start(
        &bin,
        NodeOptions {
            tls: ca.node_tls(1, true),
            ..NodeOptions::default()
        },
    )
    .await
    .unwrap();
    a.stop().await.unwrap();
    let moved = a.move_gossip_port().unwrap();
    let opts = a.options_mut();
    opts.tls = ca.node_tls(0, true);
    opts.external_addr_override = Some(moved);
    opts.bootstrap = vec![b.gossip_addr()];
    a.start_again().await.unwrap();

    let (sa, sb) = (store(&a), store(&b));
    let want = View {
        revisions: [revision_id(50), revision_id(51)].into(),
        head: revision_id(51),
        conflicts: vec![],
    };
    converge(&[&sa, &sb], m, &want, CONVERGE).await;
    // And the other way: a write on the new node reaches the upgraded one.
    let from_b = revision(
        m,
        revision_id(52),
        Some(revision_id(51)),
        3_000,
        spec_body("mesh edit"),
        None,
    );
    sb.append(&from_b).await.unwrap();
    let want = View {
        revisions: [revision_id(50), revision_id(51), revision_id(52)].into(),
        head: revision_id(52),
        conflicts: vec![],
    };
    converge(&[&sa, &sb], m, &want, CONVERGE).await;
}

/// Schema v1 plus a nullable `monitor_revisions.note` column, generated from the real files
/// so the fixture cannot drift from them.
fn schema_v2(dir: &std::path::Path) -> PathBuf {
    let out = dir.join("schema-v2");
    std::fs::create_dir_all(&out).unwrap();
    for (name, text) in FILES {
        let mut text = text.to_string();
        if *name == "0001_monitors.sql" {
            let last = "    op_id TEXT NOT NULL DEFAULT '',\n    created_at_ms INTEGER NOT NULL DEFAULT 0\n);";
            assert_eq!(
                text.matches(last).count(),
                1,
                "fixture generator out of date"
            );
            text = text.replace(
                last,
                &last.replace("DEFAULT 0\n);", "DEFAULT 0,\n    note TEXT\n);"),
            );
        }
        std::fs::write(out.join(name), text).unwrap();
    }
    out
}

async fn note_of(c: &CorrosionClient, id: RevisionId) -> Result<Option<String>, String> {
    let q = probe(
        "SELECT note FROM monitor_revisions WHERE revision_id = ?",
        vec![id.to_string().into()],
    );
    let rows = c.query(&q).await.map_err(|e| e.to_string())?.rows;
    let row = rows.first().ok_or("row not replicated yet")?;
    row.get::<Option<String>>("note").map_err(|e| e.to_string())
}

#[tokio::test]
async fn schema_v2_additive_upgrade_with_restart() {
    let _serial = SERIAL.lock().await;
    let mut cluster = CorrosionCluster::start(2, &bin(), NodeOptions::default())
        .await
        .unwrap();
    let m = monitor_id(60);
    let old = revision(
        m,
        revision_id(60),
        None,
        1_000,
        spec_body("written under v1"),
        None,
    );
    store(&cluster.nodes[0])
        .create(&identity(m), &old)
        .await
        .unwrap();
    let one = View {
        revisions: [revision_id(60)].into(),
        head: revision_id(60),
        conflicts: vec![],
    };
    converge(
        &[&store(&cluster.nodes[0]), &store(&cluster.nodes[1])],
        m,
        &one,
        CONVERGE,
    )
    .await;

    // Schema first, on every node, with a rolling restart (docs/architecture/schema-rollout.md).
    let fixtures = tempfile::tempdir().unwrap();
    let v2 = schema_v2(fixtures.path());
    for i in [1, 0] {
        let node = &mut cluster.nodes[i];
        node.stop().await.unwrap();
        node.options_mut().schema_dirs = vec![v2.clone()];
        node.start_again().await.unwrap();
        assert!(
            !node.logs().contains("could not execute schema"),
            "{}",
            node.logs()
        );
    }
    let (c0, c1) = (raw(&cluster.nodes[0]), raw(&cluster.nodes[1]));
    for c in [&c0, &c1] {
        assert_eq!(
            note_of(c, revision_id(60)).await.unwrap(),
            None,
            "old rows read the new column as NULL"
        );
    }

    // Then a v2 writer sets the new column; it replicates.
    let new = revision(
        m,
        revision_id(61),
        Some(revision_id(60)),
        2_000,
        spec_body("written under v2"),
        None,
    );
    let mut params = revision_params(&new).unwrap();
    params.push("set by a v2 writer".into());
    let insert_v2 = format!(
        "INSERT INTO monitor_revisions ({}, note) VALUES ({}?) ON CONFLICT(revision_id) DO NOTHING",
        sql::REVISION_COLUMNS,
        "?, ".repeat(15)
    );
    let stmt = params
        .into_iter()
        .fold(Statement::new(insert_v2), Statement::bind);
    c0.transaction(&[stmt], Idempotency::Idempotent)
        .await
        .unwrap();
    eventually(CONVERGE, POLL, || async {
        match note_of(&c1, revision_id(61)).await? {
            Some(n) if n == "set by a v2 writer" => Ok(()),
            other => Err(format!("{other:?}")),
        }
    })
    .await
    .unwrap();

    // This build (v1) still reads everything and still finds its schema compatible.
    let two = View {
        revisions: [revision_id(60), revision_id(61)].into(),
        head: revision_id(61),
        conflicts: vec![],
    };
    for node in &cluster.nodes {
        assert!(store(node).schema_status().await.unwrap().compatible);
    }
    converge(
        &[&store(&cluster.nodes[0]), &store(&cluster.nodes[1])],
        m,
        &two,
        CONVERGE,
    )
    .await;
}

/// The current schema without the five schema 6 columns of `probe_states`: what a node on
/// schema 5 runs. Generated from the real files so the fixture cannot drift from them.
fn schema_v5(dir: &std::path::Path) -> PathBuf {
    let out = dir.join("schema-v5");
    std::fs::create_dir_all(&out).unwrap();
    for (name, text) in FILES {
        let mut text = text.to_string();
        if *name == "0009_monitoring.sql" {
            let last_v5 = "    fingerprint TEXT NOT NULL DEFAULT '',\n";
            let start = text.find(last_v5).expect("fixture generator out of date");
            let end = start + text[start..].find("\n);").expect("end of probe_states");
            let added = &text[start + last_v5.len()..end];
            for column in [
                "window_start_ms",
                "failures",
                "successes",
                "errors",
                "target",
            ] {
                assert!(added.contains(column), "fixture generator out of date");
            }
            text.replace_range(start..end, "    fingerprint TEXT NOT NULL DEFAULT ''");
        }
        std::fs::write(out.join(name), text).unwrap();
    }
    out
}

/// A probe row in the columns a schema 5 node has.
#[derive(Debug, PartialEq, Eq)]
struct V5ProbeRow {
    monitor_id: String,
    node_id: String,
    region: String,
    revision_id: String,
    verdict: String,
    observed_at_ms: i64,
    consecutive: i64,
    latency_ms: Option<i64>,
    message: String,
    fingerprint: String,
}

impl From<&ProbeState> for V5ProbeRow {
    fn from(r: &ProbeState) -> Self {
        V5ProbeRow {
            monitor_id: r.monitor_id.to_string(),
            node_id: r.node_id.to_string(),
            region: r.region.clone(),
            revision_id: r.revision_id.to_string(),
            verdict: r.verdict.as_str().to_string(),
            observed_at_ms: r.observed_at_ms,
            consecutive: i64::from(r.consecutive),
            latency_ms: r.latency_ms.map(i64::from),
            message: r.message.clone(),
            fingerprint: r.fingerprint.clone(),
        }
    }
}

async fn v5_probe_row(c: &CorrosionClient, r: &ProbeState) -> Result<V5ProbeRow, String> {
    let q = probe(
        "SELECT monitor_id, node_id, region, revision_id, verdict, observed_at_ms, consecutive, \
         latency_ms, message, fingerprint FROM probe_states WHERE state_id = ?",
        vec![format!("{}:{}", r.monitor_id, r.node_id).into()],
    );
    let rows = c.query(&q).await.map_err(|e| e.to_string())?.rows;
    let row = rows.first().ok_or("row not replicated yet")?;
    let get = |name: &str| row.get::<String>(name).map_err(|e| e.to_string());
    let int = |name: &str| row.get::<i64>(name).map_err(|e| e.to_string());
    Ok(V5ProbeRow {
        monitor_id: get("monitor_id")?,
        node_id: get("node_id")?,
        region: get("region")?,
        revision_id: get("revision_id")?,
        verdict: get("verdict")?,
        observed_at_ms: int("observed_at_ms")?,
        consecutive: int("consecutive")?,
        latency_ms: row
            .get::<Option<i64>>("latency_ms")
            .map_err(|e| e.to_string())?,
        message: get("message")?,
        fingerprint: get("fingerprint")?,
    })
}

async fn arrives(c: &CorrosionClient, r: &ProbeState) {
    let want = V5ProbeRow::from(r);
    eventually(CONVERGE, POLL, || async {
        let got = v5_probe_row(c, r).await?;
        if got == want {
            Ok(())
        } else {
            Err(format!("{got:?}"))
        }
    })
    .await
    .unwrap_or_else(|e| panic!("{want:?} did not reach the schema 5 node: {e}"));
}

/// During a rolling upgrade to schema 6 (ruling R12): a node still on schema 5 applies the
/// probe rows a schema 6 node writes for multi-runner monitors, new rows and updates, with no
/// restart, because those writes never touch the streak columns it lacks. A full write (a
/// one-runner row) does not reach it: Corrosion leaves that change unapplied (upstream #620).
///
/// Observed on v1.0.0: an insert carries every column of the new row, defaulted ones included,
/// so a new row written by the verdict upsert alone failed on the schema 5 node ("SQL logic
/// error", the whole version unapplied), and the next update then built a row there from only
/// the columns it changed. The store therefore creates a missing row first, withdrawn, in a
/// transaction of its own (`INSERT_PROBE_STATE_WITHDRAWN`); that version is the one that stays
/// unapplied, and the verdict upsert that follows carries every column that differs from its
/// default.
#[tokio::test]
async fn schema_5_node_applies_multi_runner_probe_rows_from_schema_6() {
    use meshuptime_storage::{MonitoringState, MonitoringWrite};
    let _serial = SERIAL.lock().await;
    let bin = bin();
    let fixtures = tempfile::tempdir().unwrap();
    let upgraded = CorrosionNode::start(&bin, NodeOptions::default())
        .await
        .unwrap();
    let lagging = CorrosionNode::start(
        &bin,
        NodeOptions {
            schema_dirs: vec![schema_v5(fixtures.path())],
            bootstrap: vec![upgraded.gossip_addr()],
            ..NodeOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(
        !lagging.logs().contains("could not execute schema"),
        "{}",
        lagging.logs()
    );
    let mut missing = store(&lagging).schema_status().await.unwrap().missing;
    missing.sort();
    assert_eq!(
        missing,
        [
            "probe_states.errors",
            "probe_states.failures",
            "probe_states.successes",
            "probe_states.target",
            "probe_states.window_start_ms",
        ],
        "the lagging node runs the schema 5 shape"
    );
    let (s6, old) = (store(&upgraded), raw(&lagging));
    let row = |monitor: u128, verdict: ProbeVerdict, at: i64| ProbeState {
        monitor_id: monitor_id(monitor),
        node_id: meshuptime_storage::contract::node_id(1),
        region: "eu-west".into(),
        revision_id: revision_id(monitor * 100),
        verdict,
        observed_at_ms: at,
        consecutive: 2,
        latency_ms: Some(42),
        message: "status 503".into(),
        fingerprint: "0123456789abcdef".into(),
        // A multi-runner put carries the tracker's streak, but does not write it.
        window_start_ms: at - at.rem_euclid(60_000),
        failures: 2,
        successes: 0,
        errors: 0,
        target: Some(ProbeVerdict::Down),
    };

    // A new row: its first write.
    let first = row(70, ProbeVerdict::Down, 1_800_000_000_000);
    s6.apply_monitoring(&[MonitoringWrite::PutProbeVerdict(first.clone())])
        .await
        .unwrap();
    arrives(&old, &first).await;
    // An update of it.
    let next = ProbeState {
        verdict: ProbeVerdict::Up,
        observed_at_ms: first.observed_at_ms + 60_000,
        consecutive: 1,
        latency_ms: None,
        message: String::new(),
        ..first.clone()
    };
    s6.apply_monitoring(&[MonitoringWrite::PutProbeVerdict(next.clone())])
        .await
        .unwrap();
    arrives(&old, &next).await;
    // Withdrawn (an update of the verdict), the schema 6 way.
    s6.apply_monitoring(&[MonitoringWrite::WithdrawProbeState {
        monitor_id: next.monitor_id,
        node_id: next.node_id,
        at_ms: next.observed_at_ms + 1_000,
    }])
    .await
    .unwrap();
    eventually(CONVERGE, POLL, || async {
        match v5_probe_row(&old, &next).await?.verdict.as_str() {
            "withdrawn" => Ok(()),
            other => Err(other.to_string()),
        }
    })
    .await
    .unwrap();

    // Negative control: a one-runner row (every column) stays unapplied on the lagging node,
    // while a multi-runner row written after it arrives.
    let full = row(71, ProbeVerdict::Pending, 1_800_000_120_000);
    s6.apply_monitoring(&[MonitoringWrite::PutProbeState(full.clone())])
        .await
        .unwrap();
    let after = row(72, ProbeVerdict::Up, 1_800_000_121_000);
    s6.apply_monitoring(&[MonitoringWrite::PutProbeVerdict(after.clone())])
        .await
        .unwrap();
    arrives(&old, &after).await;
    assert_eq!(
        v5_probe_row(&old, &full).await,
        Err("row not replicated yet".to_string()),
        "a write of the schema 6 columns reached the schema 5 node"
    );
    // The upgraded node has all three, with the streak only where it was written.
    let stored = s6.all_probe_states().await.unwrap();
    let streaks: Vec<_> = stored
        .into_iter()
        .map(|r| {
            let r = r.unwrap();
            (r.monitor_id, r.window_start_ms, r.failures, r.target)
        })
        .collect();
    assert_eq!(
        streaks,
        vec![
            (
                full.monitor_id,
                full.window_start_ms,
                2,
                Some(ProbeVerdict::Down)
            ),
            (after.monitor_id, 0, 0, None),
        ],
        "withdrawn rows are not listed; verdict puts leave the streak columns at their defaults"
    );
}

/// The current schema without schema 8's `credential_marks` table: what a node on schema 7
/// runs. Generated from the real files so the fixture cannot drift from them.
fn schema_v7(dir: &std::path::Path) -> PathBuf {
    let out = dir.join("schema-v7");
    std::fs::create_dir_all(&out).unwrap();
    let mut dropped = false;
    for (name, text) in FILES {
        if *name == "0017_credential_marks.sql" {
            dropped = true;
            continue;
        }
        std::fs::write(out.join(name), text).unwrap();
    }
    assert!(dropped, "fixture generator out of date");
    out
}

async fn has_row(c: &CorrosionClient, sql: &'static str, key: String) -> bool {
    !c.query(&probe(sql, vec![key.into()]))
        .await
        .unwrap()
        .rows
        .is_empty()
}

/// Roll schema 7 through a two-agent mesh without changing either actor or database.
/// A later schema-compatible write is the replication barrier, not a sleep.
#[tokio::test]
async fn schema_6_and_7_outbox_during_a_rolling_upgrade() {
    use meshuptime_storage::contract::{announcement_notification, notification};
    use meshuptime_storage::{AlertingState, AlertingWrite};
    const OUTBOX: &str =
        "SELECT notification_id FROM notification_outbox WHERE notification_id = ?";
    let _serial = SERIAL.lock().await;
    let bin = bin();
    let a_dir = tempfile::tempdir().unwrap();
    let b_dir = tempfile::tempdir().unwrap();
    let v7 = schema_v7(a_dir.path());
    let v6 = schema_v7(b_dir.path());
    std::fs::write(
        v6.join("0014_notification_outbox.sql"),
        include_str!("fixtures/schema-v6/0014_notification_outbox.sql"),
    )
    .unwrap();
    let a = CorrosionNode::start(
        &bin,
        NodeOptions {
            schema_dirs: vec![v7.clone()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut b = CorrosionNode::start(
        &bin,
        NodeOptions {
            schema_dirs: vec![v6],
            bootstrap: vec![a.gossip_addr()],
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let current = store(&a);
    let old = raw(&b);
    let before = notification(11, 2, 1000);
    let mut params = meshuptime_storage_corrosion::map::notification_params(&before).unwrap();
    params.pop().unwrap(); // schema 6 has no announcement_id argument
    old.transaction(&[probe(
        "INSERT INTO notification_outbox (notification_id,channel_id,source_kind,incident_id,event_id,request_id,notify_on,monitor_ids,created_at_ms,created_by_node,payload) VALUES (?,?,?,?,?,?,?,?,?,?,?)", params
    )], Idempotency::NotIdempotent).await.unwrap();
    eventually(CONVERGE, POLL, || async {
        (current.notification(&before.notification_id).await.unwrap() == Some(Ok(before.clone())))
            .then_some(())
            .ok_or_else(|| "schema 6 incident absent from schema 7".to_string())
    })
    .await
    .unwrap();

    let incident = notification(12, 2, 2000);
    let announcement = announcement_notification(13, 3, 2, 3000);
    for n in [&incident, &announcement] {
        current
            .apply_alerting(&[AlertingWrite::InsertNotification(n.clone())])
            .await
            .unwrap();
    }
    let m = monitor_id(90);
    let rev = revision(
        m,
        revision_id(90),
        None,
        4_000,
        spec_body("replication barrier"),
        None,
    );
    current.create(&identity(m), &rev).await.unwrap();
    eventually(CONVERGE, POLL, || async {
        (store(&b).get_identity(m).await.unwrap() == Some(Ok(identity(m))))
            .then_some(())
            .ok_or_else(|| "compatible write did not cross the version boundary".to_string())
    })
    .await
    .unwrap();
    assert!(
        !has_row(&old, OUTBOX, announcement.notification_id.to_string()).await,
        "an announcement reached a table without its announcement_id column"
    );
    assert!(
        !has_row(&old, OUTBOX, incident.notification_id.to_string()).await,
        "even an incident insert from schema 7 carries the new column at its default"
    );
    b.stop().await.unwrap();
    b.options_mut().schema_dirs = vec![v7];
    b.start_again().await.unwrap();
    let rolled = store(&b);
    eventually(CONVERGE, POLL, || async {
        for n in [&before, &incident, &announcement] {
            if rolled.notification(&n.notification_id).await.unwrap() != Some(Ok(n.clone())) {
                return Err(format!(
                    "missing or changed outbox row {}",
                    n.notification_id
                ));
            }
        }
        Ok(())
    })
    .await
    .unwrap();
}

/// During a rolling upgrade to schema 8 (one image ships the schema and its writers):
/// `credentials` keeps its schema 7 shape, so ordinary credential writes (sign-ins, tokens,
/// enrollments, a bootstrap credential, deletes) replicate both ways between a schema 8 node
/// and a node still on schema 7. Only a batch that writes `credential_marks` (a bootstrap
/// revocation, a setup enrollment or its completion) stays unapplied there, as a whole, until
/// that node restarts onto schema 8 (upstream #620).
#[tokio::test]
async fn schema_7_node_and_credential_writes_from_schema_8() {
    use meshuptime_domain::auth::CredentialKind;
    use meshuptime_domain::time::TimestampMs;
    use meshuptime_storage::contract::{
        audit_event, audit_id, bootstrap_credential, credential, credential_id, user_id,
        user_identity,
    };
    use meshuptime_storage::{AuthWrite, UserRepository};
    const CREDENTIAL: &str = "SELECT credential_id FROM credentials WHERE credential_id = ?";
    const USER: &str = "SELECT user_id FROM users WHERE user_id = ?";
    const AUDIT: &str = "SELECT event_id FROM audit_events WHERE event_id = ?";
    let _serial = SERIAL.lock().await;
    let bin = bin();
    let fixtures = tempfile::tempdir().unwrap();
    let upgraded = CorrosionNode::start(&bin, NodeOptions::default())
        .await
        .unwrap();
    let mut lagging = CorrosionNode::start(
        &bin,
        NodeOptions {
            schema_dirs: vec![schema_v7(fixtures.path())],
            bootstrap: vec![upgraded.gossip_addr()],
            ..NodeOptions::default()
        },
    )
    .await
    .unwrap();
    let mut missing = store(&lagging).schema_status().await.unwrap().missing;
    missing.sort();
    assert_eq!(
        missing,
        [
            "credential_marks.credential_id",
            "credential_marks.retires_credential_id",
            "credential_marks.revoked_at_ms"
        ],
        "the lagging node runs the schema 7 shape"
    );
    let (s7, s8, old) = (store(&lagging), store(&upgraded), raw(&lagging));
    let arrives = |sql: &'static str, key: String, what: &'static str| {
        let old = &old;
        async move {
            eventually(CONVERGE, POLL, || {
                let key = key.clone();
                async move {
                    if has_row(old, sql, key).await {
                        Ok(())
                    } else {
                        Err(format!("{what} not replicated yet"))
                    }
                }
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        }
    };
    let leaves = |sql: &'static str, key: String, what: &'static str| {
        let old = &old;
        async move {
            eventually(CONVERGE, POLL, || {
                let key = key.clone();
                async move {
                    if has_row(old, sql, key).await {
                        Err(format!("{what} still there"))
                    } else {
                        Ok(())
                    }
                }
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        }
    };

    // A credential the schema 7 node writes reaches the schema 8 node, unmarked.
    s7.apply(&[AuthWrite::InsertCredential(credential(
        10,
        1,
        CredentialKind::Session,
        Some(9_000),
    ))])
    .await
    .unwrap();
    eventually(CONVERGE, POLL, || async {
        match s8.get_credential(credential_id(10)).await {
            Ok(Some(Ok(c))) if !c.is_revoked() && c.retires.is_none() => Ok(()),
            other => Err(format!("{other:?}")),
        }
    })
    .await
    .unwrap_or_else(|e| panic!("a schema 7 credential did not reach the schema 8 node: {e}"));

    // A sign-in on the upgraded node, and a bootstrap credential it provisions, reach the
    // lagging node.
    s8.apply(&[
        AuthWrite::InsertCredential(credential(11, 1, CredentialKind::Session, Some(9_000))),
        AuthWrite::InsertCredential(bootstrap_credential(12)),
    ])
    .await
    .unwrap();
    arrives(CREDENTIAL, credential_id(11).to_string(), "the session").await;
    arrives(
        CREDENTIAL,
        credential_id(12).to_string(),
        "the bootstrap row",
    )
    .await;

    // An ordinary enrollment (no `retires`) arrives, and its deletion arrives too: consuming it
    // also runs the mark delete, which matches no row and so holds nothing back.
    s8.apply(&[AuthWrite::InsertCredential(credential(
        13,
        1,
        CredentialKind::Enrollment,
        Some(9_000),
    ))])
    .await
    .unwrap();
    arrives(CREDENTIAL, credential_id(13).to_string(), "the enrollment").await;
    s8.apply(&[AuthWrite::DeleteCredential(credential_id(13))])
        .await
        .unwrap();
    leaves(
        CREDENTIAL,
        credential_id(13).to_string(),
        "the consumed enrollment",
    )
    .await;

    // A delete replicates: logging out the first session.
    s8.apply(&[AuthWrite::DeleteCredential(credential_id(10))])
        .await
        .unwrap();
    leaves(
        CREDENTIAL,
        credential_id(10).to_string(),
        "the logged-out session",
    )
    .await;

    // Revoking the bootstrap credential writes a mark: that batch (with its audit row) stays
    // unapplied on the lagging node, while a user row written after it arrives.
    s8.apply(&[
        AuthWrite::RevokeCredential {
            id: credential_id(12),
            at: TimestampMs(5_000),
        },
        AuthWrite::InsertAudit(audit_event(20, 5_000)),
    ])
    .await
    .unwrap();
    s8.apply(&[AuthWrite::InsertUser(user_identity(1, "ada"))])
        .await
        .unwrap();
    arrives(USER, user_id(1).to_string(), "the user").await;
    assert!(
        !has_row(&old, AUDIT, audit_id(20).to_string()).await,
        "a batch writing credential_marks reached the schema 7 node"
    );

    // Once the lagging node restarts onto schema 8, that batch arrives: the credential is
    // revoked there too.
    lagging.stop().await.unwrap();
    lagging.options_mut().schema_dirs = NodeOptions::default().schema_dirs;
    lagging.start_again().await.unwrap();
    assert!(
        store(&lagging).schema_status().await.unwrap().compatible,
        "{}",
        lagging.logs()
    );
    let healed = store(&lagging);
    eventually(CONVERGE, POLL, || async {
        match healed.get_credential(credential_id(12)).await {
            Ok(Some(Ok(c))) if c.revoked_at == Some(TimestampMs(5_000)) => Ok(()),
            other => Err(format!("{other:?}")),
        }
    })
    .await
    .unwrap_or_else(|e| panic!("the revocation never reached the restarted node: {e}"));
    assert!(has_row(&raw(&lagging), AUDIT, audit_id(20).to_string()).await);
}

fn beat(node: u128, boot: u128, seq: u64) -> meshuptime_domain::node::NodeHeartbeat {
    meshuptime_domain::node::NodeHeartbeat {
        node_id: meshuptime_storage::contract::node_id(node),
        boot_id: meshuptime_domain::ids::BootId::from_uuid(uuid::Uuid::from_u128(boot)),
        seq,
        sent_at: TimestampMs(i64::try_from(seq).unwrap()),
        state: meshuptime_domain::node::NodeRunState::Running,
        ready: true,
    }
}

async fn stored_beat(s: &CorrosionStore, node: u128) -> Option<(u128, u64)> {
    use meshuptime_storage::NodeRepository;
    s.heartbeats()
        .await
        .ok()?
        .into_iter()
        .filter_map(Result::ok)
        .find(|h| h.node_id == meshuptime_storage::contract::node_id(node))
        .map(|h| (h.boot_id.as_uuid().as_u128(), h.seq))
}

/// A node whose Corrosion database is wiped comes back as a new actor; cr-sqlite then merges
/// its heartbeat row with the old actor's per column. Because `seq` follows the wall clock and
/// the guard compares `seq` alone, the node's new heartbeats keep landing and replicating
/// (with a per-boot counter they were silently ignored until the counter caught up).
#[tokio::test]
async fn wiped_node_heartbeats_keep_replicating() {
    use meshuptime_storage::NodeRepository;
    let _serial = SERIAL.lock().await;
    let mut cluster = CorrosionCluster::start(2, &bin(), NodeOptions::default())
        .await
        .unwrap();
    let t0: u64 = 1_700_000_000_000;
    let b = store(&cluster.nodes[1]);
    for i in 1..=30u64 {
        assert!(
            b.write_heartbeat(&beat(7, 0x1000, t0 + i * 1000))
                .await
                .unwrap()
                .applied
        );
    }
    let a = store(&cluster.nodes[0]);
    eventually(CONVERGE, POLL, || async {
        match stored_beat(&a, 7).await {
            Some((_, seq)) if seq == t0 + 30_000 => Ok(()),
            other => Err(format!("{other:?}")),
        }
    })
    .await
    .unwrap();

    // Wipe node 1's database; it restarts as a new actor with the same address and boots again.
    let node = &mut cluster.nodes[1];
    node.stop().await.unwrap();
    for entry in std::fs::read_dir(node.data_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("corrosion.db")
        {
            std::fs::remove_file(path).unwrap();
        }
    }
    node.start_again().await.unwrap();
    let b = store(&cluster.nodes[1]);
    let mut seq = t0 + 31_000;
    assert!(
        b.write_heartbeat(&beat(7, 0x2000, seq))
            .await
            .unwrap()
            .applied,
        "first beat into the empty database"
    );
    let started = Instant::now();
    eventually(Duration::from_secs(120), POLL, || {
        seq += 1000;
        let (a, b) = (&a, &b);
        let this = seq;
        async move {
            let receipt = b
                .write_heartbeat(&beat(7, 0x2000, this))
                .await
                .map_err(|e| e.to_string())?;
            if !receipt.applied {
                return Err(format!("beat {this} was not applied"));
            }
            // Every beat lands on the wiped node, and the other node follows the new boot
            // well past the old row's seq (it may trail the latest beat by one round trip).
            match (stored_beat(a, 7).await, stored_beat(b, 7).await) {
                (Some((boot_a, sa)), Some((0x2000, sb)))
                    if boot_a == 0x2000 && sb == this && sa >= t0 + 40_000 =>
                {
                    Ok(())
                }
                other => Err(format!("{other:?}")),
            }
        }
    })
    .await
    .unwrap_or_else(|e| panic!("heartbeats stopped replicating after the wipe: {e}"));
    println!(
        "wiped node's heartbeats replicated again {:?} after restart",
        started.elapsed()
    );
}
