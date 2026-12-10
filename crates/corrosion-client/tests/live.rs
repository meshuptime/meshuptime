#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Characterization of the client against the real, pinned Corrosion v1.0.0 binary.

use corrosion_client::{
    ClientConfig, CorrosionClient, Error, Idempotency, Op, SqlValue, Statement, SubscribeOptions,
    SubscriptionEvent, WriteDisposition, classify_response, wire::ChangeKind,
};
use futures::StreamExt;
use meshuptime_testkit::{CorrosionBinary, CorrosionNode, NodeOptions, repo_root};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

fn options() -> NodeOptions {
    NodeOptions {
        schema_dirs: vec![repo_root().join("crates/corrosion-client/tests/fixtures/schema")],
        ..NodeOptions::default()
    }
}

async fn node() -> CorrosionNode {
    CorrosionNode::start(&CorrosionBinary::locate().unwrap(), options())
        .await
        .unwrap()
}

fn client(node: &CorrosionNode) -> CorrosionClient {
    let mut cfg = ClientConfig::new(node.api_url());
    cfg.bearer_token = Some(node.token().to_string().into());
    CorrosionClient::new(cfg).unwrap()
}

fn put(k: &str, v: &str) -> Statement {
    Statement::new(
        "INSERT INTO kv (k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
    )
    .bind(k)
    .bind(v)
}

async fn table(c: &CorrosionClient) -> BTreeSet<(String, String)> {
    let res = c
        .query(&Statement::new("SELECT k, v FROM kv"))
        .await
        .unwrap();
    res.rows
        .iter()
        .map(|r| (r.get::<String>("k").unwrap(), r.get::<String>("v").unwrap()))
        .collect()
}

/// Raw POST, bypassing the client's guard, to observe Corrosion's own responses.
async fn raw(node: &CorrosionNode, path: &str, body: serde_json::Value) -> (u16, Vec<u8>) {
    let resp = reqwest::Client::new()
        .post(node.api_url().join(path).unwrap())
        .bearer_auth(node.token())
        .json(&body)
        .send()
        .await
        .unwrap();
    (resp.status().as_u16(), resp.bytes().await.unwrap().to_vec())
}

#[tokio::test]
async fn params_round_trip_all_types() {
    let n = node().await;
    let c = client(&n);
    let texts = ["héllo 👋", "it's \"quoted\"", "'; DROP TABLE kv; --", ""];
    for (i, t) in texts.iter().enumerate() {
        c.transaction(&[put(&format!("t{i}"), t)], Idempotency::Idempotent)
            .await
            .unwrap();
    }
    c.transaction(
        &[
            Statement::new("INSERT INTO kv (k, n, r) VALUES (?, ?, ?)")
                .bind("min")
                .bind(i64::MIN)
                .bind(0.1_f64),
            Statement::new("INSERT INTO kv (k, n, r) VALUES (?, ?, ?)")
                .bind("max")
                .bind(i64::MAX)
                .bind(None::<f64>),
        ],
        Idempotency::Idempotent,
    )
    .await
    .unwrap();
    for (i, t) in texts.iter().enumerate() {
        let res = c
            .query(&Statement::new("SELECT v FROM kv WHERE k = ?").bind(format!("t{i}")))
            .await
            .unwrap();
        assert_eq!(res.rows[0].get::<String>("v").unwrap(), *t);
    }
    let res = c
        .query(&Statement::new(
            "SELECT k, n, r FROM kv WHERE k IN ('min', 'max') ORDER BY k",
        ))
        .await
        .unwrap();
    assert_eq!(
        res.rows[0].values(),
        &[
            SqlValue::Text("max".into()),
            SqlValue::Integer(i64::MAX),
            SqlValue::Null
        ]
    );
    assert_eq!(
        res.rows[1].values(),
        &[
            SqlValue::Text("min".into()),
            SqlValue::Integer(i64::MIN),
            SqlValue::Real(0.1)
        ]
    );
}

#[tokio::test]
async fn transaction_is_atomic() {
    let n = node().await;
    let c = client(&n);
    let err = c
        .transaction(
            &[
                put("a", "1"),
                Statement::new("INSERT INTO nope (x) VALUES (1)"),
            ],
            Idempotency::NotIdempotent,
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.write_disposition(),
        WriteDisposition::RolledBack,
        "{err:?}"
    );
    assert!(
        table(&c).await.is_empty(),
        "the first statement was rolled back too"
    );
}

#[tokio::test]
async fn version_and_actor_id_returned() {
    let n = node().await;
    let c = client(&n);
    let first = c
        .transaction(&[put("a", "1")], Idempotency::Idempotent)
        .await
        .unwrap();
    let second = c
        .transaction(&[put("b", "2")], Idempotency::Idempotent)
        .await
        .unwrap();
    let actor = first.actor_id.clone().unwrap();
    assert_eq!(actor.len(), 32);
    assert!(actor.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(second.actor_id, first.actor_id);
    assert!(second.version.unwrap() > first.version.unwrap());
    assert_eq!(first.results[0].rows_affected, 1);
}

#[tokio::test]
async fn no_op_write_has_null_version() {
    let n = node().await;
    let c = client(&n);
    let out = c
        .transaction(
            &[Statement::new("UPDATE kv SET v = ? WHERE k = ?")
                .bind("x")
                .bind("missing")],
            Idempotency::Idempotent,
        )
        .await
        .unwrap();
    assert_eq!(out.results[0].rows_affected, 0);
    assert_eq!(out.version, None);
    c.transaction(&[put("a", "1")], Idempotency::Idempotent)
        .await
        .unwrap();
    let again = c
        .transaction(
            &[
                Statement::new("INSERT INTO kv (k, v) VALUES (?, ?) ON CONFLICT(k) DO NOTHING")
                    .bind("a")
                    .bind("9"),
            ],
            Idempotency::Idempotent,
        )
        .await
        .unwrap();
    assert_eq!(
        (again.results[0].rows_affected, again.version),
        (0, None),
        "DO NOTHING on an existing row changes nothing"
    );
}

#[tokio::test]
async fn error_messages_characterized() {
    let n = node().await;
    let c = client(&n);
    let cases: Vec<(Statement, &str)> = vec![
        (
            Statement::new("INSERT INTO nope (x) VALUES (1)"),
            "schema_incompatible",
        ),
        (
            Statement::new("INSERT INTO kv (zzz) VALUES (1)"),
            "schema_incompatible",
        ),
        (
            Statement::new("INSERT INTO kv VALUES ("),
            "invalid_statement",
        ),
        (
            Statement::new("INSERT INTO kv (k) VALUES (1) WHERE"),
            "invalid_statement",
        ),
    ];
    for (stmt, class) in cases {
        let (status, body) = raw(&n, "v1/transactions", serde_json::json!([stmt])).await;
        println!(
            "CHARACTERIZED tx {:?} -> HTTP {status} {}",
            stmt.sql(),
            String::from_utf8_lossy(&body)
        );
        let err = c
            .transaction(&[stmt], Idempotency::NotIdempotent)
            .await
            .unwrap_err();
        assert_eq!(err.metric_class(), class, "{err:?}");
    }
    let err = c
        .query(&Statement::new("SELECT zzz FROM kv"))
        .await
        .unwrap_err();
    assert_eq!(err.metric_class(), "schema_incompatible", "{err:?}");
    let (status, body) = raw(&n, "v1/queries", serde_json::json!("SELECT zzz FROM kv")).await;
    println!(
        "CHARACTERIZED query bad column -> HTTP {status} {}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn queries_reject_writes() {
    let n = node().await;
    let (status, body) = raw(
        &n,
        "v1/queries",
        serde_json::json!("INSERT INTO kv (k) VALUES ('x')"),
    )
    .await;
    println!(
        "CHARACTERIZED query write -> HTTP {status} {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(status, 400);
    assert!(matches!(
        classify_response(status, &body, Op::Query),
        Error::InvalidStatement(_)
    ));
    assert!(table(&client(&n)).await.is_empty());
}

#[tokio::test]
async fn wrong_token_is_unauthorized() {
    let n = node().await;
    let mut cfg = ClientConfig::new(n.api_url());
    cfg.bearer_token = Some("definitely-wrong".to_string().into());
    let c = CorrosionClient::new(cfg).unwrap();
    assert_eq!(
        c.query(&Statement::new("SELECT 1")).await.unwrap_err(),
        Error::Unauthorized
    );
    let mut cfg = ClientConfig::new(n.api_url());
    cfg.bearer_token = None;
    assert_eq!(
        CorrosionClient::new(cfg)
            .unwrap()
            .query(&Statement::new("SELECT 1"))
            .await
            .unwrap_err(),
        Error::Unauthorized
    );
}

#[tokio::test]
async fn single_node_health_has_no_lag() {
    let n = node().await;
    let h = client(&n).health().await.unwrap();
    assert!(h.db_ok);
    assert!(h.p99_lag_secs.is_none(), "{h:?}");
}

#[tokio::test]
async fn guard_blocks_commit_before_reaching_corrosion() {
    let n = node().await;
    let c = client(&n);
    let err = c
        .transaction(
            &[
                put("a", "1"),
                Statement::new("COMMIT"),
                Statement::new("BEGIN"),
            ],
            Idempotency::NotIdempotent,
        )
        .await;
    assert!(matches!(err, Err(Error::Guard(_))), "{err:?}");
    assert!(
        table(&c).await.is_empty(),
        "nothing reached Corrosion (#624)"
    );
}

/// Apply subscription events to a rowid-keyed map, as a consumer would.
fn apply(map: &mut BTreeMap<u64, (String, String)>, ev: &SubscriptionEvent) {
    let pair = |v: &[SqlValue]| match v {
        [SqlValue::Text(k), SqlValue::Text(val)] => (k.clone(), val.clone()),
        other => panic!("unexpected cells {other:?}"),
    };
    match ev {
        SubscriptionEvent::Reset { .. } => map.clear(),
        SubscriptionEvent::Row { rowid, values } => {
            map.insert(*rowid, pair(values));
        }
        SubscriptionEvent::Change {
            kind: ChangeKind::Delete,
            rowid,
            ..
        } => {
            map.remove(rowid);
        }
        SubscriptionEvent::Change { rowid, values, .. } => {
            map.insert(*rowid, pair(values));
        }
        _ => {}
    }
}

#[tokio::test]
async fn subscription_snapshot_change_and_delete() {
    let n = node().await;
    let c = client(&n);
    c.transaction(&[put("a", "1"), put("b", "2")], Idempotency::Idempotent)
        .await
        .unwrap();
    let mut sub = c
        .subscribe(
            Statement::new("SELECT k, v FROM kv"),
            SubscribeOptions::default(),
        )
        .unwrap();
    let mut map = BTreeMap::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), sub.next())
            .await
            .unwrap()
            .unwrap();
        apply(&mut map, &ev);
        if matches!(ev, SubscriptionEvent::Ready { .. }) {
            break;
        }
    }
    assert_eq!(map.len(), 2);
    c.transaction(&[put("a", "changed")], Idempotency::Idempotent)
        .await
        .unwrap();
    c.transaction(
        &[Statement::new("DELETE FROM kv WHERE k = ?").bind("b")],
        Idempotency::Idempotent,
    )
    .await
    .unwrap();
    let mut kinds = vec![];
    while kinds.len() < 2 {
        let ev = tokio::time::timeout(Duration::from_secs(10), sub.next())
            .await
            .unwrap()
            .unwrap();
        if let SubscriptionEvent::Change { kind, .. } = &ev {
            kinds.push(*kind);
        }
        apply(&mut map, &ev);
    }
    println!("CHARACTERIZED subscription change kinds: {kinds:?}");
    assert_eq!(kinds, vec![ChangeKind::Update, ChangeKind::Delete]);
    let materialized: BTreeSet<_> = map.into_values().collect();
    assert_eq!(materialized, table(&c).await);
}

#[tokio::test]
async fn subscription_survives_corrosion_restart() {
    let mut n = node().await;
    let c = client(&n);
    c.transaction(&[put("a", "1")], Idempotency::Idempotent)
        .await
        .unwrap();
    let opts = SubscribeOptions {
        max_reconnect_attempts: 40,
        ..SubscribeOptions::default()
    };
    let mut sub = c
        .subscribe(Statement::new("SELECT k, v FROM kv"), opts)
        .unwrap();
    let mut map = BTreeMap::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), sub.next())
            .await
            .unwrap()
            .unwrap();
        apply(&mut map, &ev);
        if matches!(ev, SubscriptionEvent::Ready { .. }) {
            break;
        }
    }
    n.stop().await.unwrap();
    n.start_again().await.unwrap();
    c.transaction(&[put("b", "2"), put("a", "3")], Idempotency::Idempotent)
        .await
        .unwrap();
    let want = table(&c).await;
    let mut log = vec![];
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut converged = false;
    while std::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(200), sub.next()).await {
            log.push(format!("{ev:?}").chars().take(80).collect::<String>());
            apply(&mut map, &ev);
        }
        let have: BTreeSet<_> = map.values().cloned().collect();
        if have == want {
            converged = true;
            break;
        }
    }
    println!("CHARACTERIZED restart event log: {log:#?}");
    assert!(
        converged,
        "materialized view never matched the table; have {map:?}, want {want:?}"
    );
}
