#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Client behaviour against a scripted fake of Corrosion's HTTP API. Behaviour that is hard
//! to provoke on the real binary (load shedding, dropped connections, timeouts) lives here;
//! the real binary is exercised in `tests/live.rs`.

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use corrosion_client::{
    ClientConfig, CorrosionClient, Error, Idempotency, RetryPolicy, SqlValue, Statement,
    UnavailableReason, WriteDisposition,
};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone)]
enum Reply {
    Status(u16, &'static str),
    Json(u16, serde_json::Value),
    Ndjson(&'static str),
    Sleep(Duration),
}

#[derive(Default)]
struct Fake {
    replies: Mutex<VecDeque<Reply>>,
    calls: Mutex<Vec<(String, Option<String>, HeaderMap)>>,
}

impl Fake {
    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

async fn handle(
    state: Arc<Fake>,
    path: String,
    query: Option<String>,
    headers: HeaderMap,
) -> Response {
    state.calls.lock().unwrap().push((path, query, headers));
    let reply = state.replies.lock().unwrap().pop_front();
    match reply {
        Some(Reply::Status(code, body)) => {
            (StatusCode::from_u16(code).unwrap(), body).into_response()
        }
        Some(Reply::Json(code, v)) => {
            (StatusCode::from_u16(code).unwrap(), v.to_string()).into_response()
        }
        Some(Reply::Ndjson(body)) => Response::new(Body::from(body)),
        Some(Reply::Sleep(d)) => {
            tokio::time::sleep(d).await;
            (StatusCode::OK, "{}").into_response()
        }
        None => (StatusCode::INTERNAL_SERVER_ERROR, "no scripted reply").into_response(),
    }
}

async fn start(replies: Vec<Reply>) -> (Arc<Fake>, SocketAddr) {
    let fake = Arc::new(Fake {
        replies: Mutex::new(replies.into()),
        ..Default::default()
    });
    let app = Router::new()
        .route(
            "/v1/{op}",
            post(
                |State(s): State<Arc<Fake>>,
                 Path(op): Path<String>,
                 RawQuery(q): RawQuery,
                 h: HeaderMap| async move { handle(s, op, q, h).await },
            )
            .get(
                |State(s): State<Arc<Fake>>,
                 Path(op): Path<String>,
                 RawQuery(q): RawQuery,
                 h: HeaderMap| async move { handle(s, op, q, h).await },
            ),
        )
        .route(
            "/v1/subscriptions/{id}",
            get(
                |State(s): State<Arc<Fake>>, RawQuery(q): RawQuery, h: HeaderMap| async move {
                    handle(s, "sub".into(), q, h).await
                },
            ),
        )
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fake, addr)
}

fn config(addr: SocketAddr) -> ClientConfig {
    ClientConfig {
        bearer_token: Some("s3cret".to_string().into()),
        endpoint_name: Some("node-a".into()),
        query_timeout: Duration::from_millis(500),
        write_timeout: Duration::from_millis(500),
        retry: RetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(20),
        },
        ..ClientConfig::new(format!("http://{addr}").parse().unwrap())
    }
}

fn ok_tx() -> Reply {
    Reply::Json(
        200,
        serde_json::json!({"results":[{"rows_affected":1,"time":0.0}],"time":0.0,"version":7,"actor_id":"d5f143e7ba65421c938c850ce78fc9f2"}),
    )
}

fn insert() -> Statement {
    Statement::new("INSERT INTO kv (k, v) VALUES (?, ?) ON CONFLICT(k) DO NOTHING")
        .bind("a")
        .bind("b")
}

#[tokio::test]
async fn sends_bearer_endpoint_and_timeout_params() {
    let (fake, addr) = start(vec![Reply::Ndjson(
        "{\"columns\":[\"x\"]}\n{\"eoq\":{\"time\":0.0}}\n",
    )])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    client
        .query(&Statement::new("SELECT 1 AS x"))
        .await
        .unwrap();
    let calls = fake.calls.lock().unwrap();
    let (path, query, headers) = &calls[0];
    assert_eq!(path, "queries");
    assert_eq!(headers["authorization"], "Bearer s3cret");
    assert_eq!(headers["x-corrosion-requested-endpoint-name"], "node-a");
    assert!(
        query.as_deref().unwrap_or("").contains("timeout="),
        "{query:?}"
    );
}

#[tokio::test]
async fn retries_overloaded_write_then_succeeds_even_when_not_idempotent() {
    let (fake, addr) = start(vec![
        Reply::Status(503, "max concurrency limit reached"),
        Reply::Status(503, "max concurrency limit reached"),
        ok_tx(),
    ])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let out = client
        .transaction(&[insert()], Idempotency::NotIdempotent)
        .await
        .unwrap();
    assert_eq!(out.version, Some(7));
    assert_eq!(
        fake.calls(),
        3,
        "503 load-shed means not executed, so retrying is safe"
    );
}

#[tokio::test]
async fn transaction_returns_version_actor_and_rows() {
    let (_fake, addr) = start(vec![ok_tx()]).await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let out = client
        .transaction(&[insert()], Idempotency::Idempotent)
        .await
        .unwrap();
    assert_eq!(
        out.actor_id.as_deref(),
        Some("d5f143e7ba65421c938c850ce78fc9f2")
    );
    assert_eq!(out.results.len(), 1);
    assert_eq!(out.results[0].rows_affected, 1);
}

#[tokio::test]
async fn does_not_retry_non_idempotent_after_timeout() {
    let (fake, addr) = start(vec![Reply::Sleep(Duration::from_secs(2)), ok_tx()]).await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let err = client
        .transaction(&[insert()], Idempotency::NotIdempotent)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::AmbiguousWrite(_)), "{err:?}");
    assert_eq!(err.write_disposition(), WriteDisposition::Unknown);
    assert_eq!(fake.calls(), 1);
}

#[tokio::test]
async fn timed_out_idempotent_write_is_ambiguous_too() {
    let (fake, addr) = start(vec![Reply::Sleep(Duration::from_secs(2)), ok_tx()]).await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let err = client
        .transaction(&[insert()], Idempotency::Idempotent)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::AmbiguousWrite(_)), "{err:?}");
    assert_eq!(
        fake.calls(),
        1,
        "a stalled write is not re-queued behind itself"
    );
}

/// A raw server that reads the first request and closes the socket without answering,
/// then answers the second connection properly.
async fn dropping_server() -> (SocketAddr, Arc<Mutex<usize>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(Mutex::new(0usize));
    let c = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let n = {
                let mut g = c.lock().unwrap();
                *g += 1;
                *g
            };
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await;
            if n == 1 {
                drop(sock);
            } else {
                let body = r#"{"results":[{"rows_affected":1,"time":0.0}],"time":0.0,"version":9,"actor_id":null}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        }
    });
    (addr, count)
}

#[tokio::test]
async fn retries_idempotent_write_after_dropped_connection() {
    let (addr, count) = dropping_server().await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let out = client
        .transaction(&[insert()], Idempotency::Idempotent)
        .await
        .unwrap();
    assert_eq!(out.version, Some(9));
    assert_eq!(*count.lock().unwrap(), 2);
}

#[tokio::test]
async fn dropped_connection_makes_non_idempotent_write_ambiguous() {
    let (addr, count) = dropping_server().await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let err = client
        .transaction(&[insert()], Idempotency::NotIdempotent)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::AmbiguousWrite(_)), "{err:?}");
    assert_eq!(*count.lock().unwrap(), 1);
}

/// Reads the first request and drops the connection (the write may have committed), then
/// load-sheds every later attempt with a 503.
async fn drop_then_overloaded() -> (SocketAddr, Arc<Mutex<usize>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(Mutex::new(0usize));
    let c = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let n = {
                let mut g = c.lock().unwrap();
                *g += 1;
                *g
            };
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await;
            if n > 1 {
                let body = "max concurrency limit reached";
                let resp = format!(
                    "HTTP/1.1 503 Service Unavailable\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        }
    });
    (addr, count)
}

#[tokio::test]
async fn an_earlier_unknown_outcome_keeps_the_write_ambiguous() {
    let (addr, count) = drop_then_overloaded().await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let err = client
        .transaction(&[insert()], Idempotency::Idempotent)
        .await
        .unwrap_err();
    assert!(*count.lock().unwrap() > 1, "it retried");
    assert!(
        matches!(err, Error::AmbiguousWrite(_)),
        "the first attempt may have committed, whatever the last attempt said: {err:?}"
    );
    assert_eq!(err.write_disposition(), WriteDisposition::Unknown);
}

#[tokio::test]
async fn connect_refused_is_unreachable_not_executed() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let client = CorrosionClient::new(config(addr)).unwrap();
    let err = client
        .transaction(&[insert()], Idempotency::NotIdempotent)
        .await
        .unwrap_err();
    assert_eq!(err, Error::Unavailable(UnavailableReason::Unreachable));
    assert_eq!(err.write_disposition(), WriteDisposition::NotExecuted);
}

#[tokio::test]
async fn statement_error_500_is_not_retried() {
    let (fake, addr) = start(vec![
        Reply::Json(500, serde_json::json!({"results":[{"error":"rusqlite: no such table: kv"}],"time":0.0,"version":null})),
        ok_tx(),
    ])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let err = client
        .transaction(&[insert()], Idempotency::Idempotent)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::SchemaIncompatible(_)), "{err:?}");
    assert_eq!(fake.calls(), 1);
}

#[tokio::test]
async fn query_returns_typed_rows() {
    let (_fake, addr) = start(vec![Reply::Ndjson(
        "{\"columns\":[\"k\",\"n\"]}\n{\"row\":[1,[\"a\",1]]}\n{\"row\":[2,[\"b\",2]]}\n{\"eoq\":{\"time\":0.0}}\n",
    )])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let res = client
        .query(&Statement::new("SELECT k, n FROM kv"))
        .await
        .unwrap();
    assert_eq!(res.columns, vec!["k".to_string(), "n".to_string()]);
    assert_eq!(res.rows.len(), 2);
    assert_eq!(res.rows[1].get::<String>("k").unwrap(), "b");
    assert_eq!(res.rows[1].values()[1], SqlValue::Integer(2));
}

#[tokio::test]
async fn query_error_line_mid_stream_is_error() {
    let (_fake, addr) = start(vec![Reply::Ndjson(
        "{\"columns\":[\"x\"]}\n{\"row\":[1,[1]]}\n{\"error\":\"interrupted\"}\n",
    )])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    assert!(
        client
            .query(&Statement::new("SELECT x FROM t"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn query_final_line_without_newline_ok() {
    let (_fake, addr) = start(vec![Reply::Ndjson(
        "{\"columns\":[\"x\"]}\n{\"row\":[1,[1]]}\n{\"eoq\":{\"time\":0.0}}",
    )])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    assert_eq!(
        client
            .query(&Statement::new("SELECT x FROM t"))
            .await
            .unwrap()
            .rows
            .len(),
        1
    );
}

#[tokio::test]
async fn query_stream_ending_without_eoq_is_an_error() {
    let (_fake, addr) = start(vec![Reply::Ndjson(
        "{\"columns\":[\"x\"]}\n{\"row\":[1,[1]]}\n",
    )])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    assert!(matches!(
        client.query(&Statement::new("SELECT x FROM t")).await,
        Err(Error::Protocol(_))
    ));
}

#[tokio::test]
async fn guard_rejects_before_network() {
    let (fake, addr) = start(vec![]).await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    assert!(matches!(
        client
            .transaction(&[Statement::new("BEGIN")], Idempotency::Idempotent)
            .await,
        Err(Error::Guard(_))
    ));
    assert!(matches!(
        client
            .transaction(&[Statement::new("SELECT 1")], Idempotency::Idempotent)
            .await,
        Err(Error::Guard(_))
    ));
    assert!(matches!(
        client.transaction(&[], Idempotency::Idempotent).await,
        Err(Error::Guard(_))
    ));
    assert!(matches!(
        client.query(&insert()).await,
        Err(Error::Guard(_))
    ));
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn health_idle_cluster_is_db_ok_without_lag() {
    let (fake, addr) = start(vec![
        Reply::Json(
            200,
            serde_json::json!({"error":"no p99 lag information available"}),
        ),
        Reply::Json(
            200,
            serde_json::json!({"response":{"gaps":0,"members":3,"p99_lag":0.25,"queue_size":1}}),
        ),
        Reply::Status(500, "{\"error\":\"db\"}"),
    ])
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let idle = client.health().await.unwrap();
    assert!(idle.db_ok && idle.p99_lag_secs.is_none() && idle.members.is_none());
    let busy = client.health().await.unwrap();
    assert_eq!(
        (busy.members, busy.gaps, busy.queue_size, busy.p99_lag_secs),
        (Some(3), Some(0), Some(1), Some(0.25))
    );
    assert!(!client.health().await.unwrap().db_ok);
    let (_, query, _) = fake.calls.lock().unwrap()[0].clone();
    assert!(query.unwrap_or_default().contains("failure_status=200"));
}

// ---------------------------------------------------------------- subscriptions

use corrosion_client::{SubscribeOptions, SubscriptionEvent, wire::ChangeKind};
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

const QID: &str = "ba247cbc-2a7f-486b-873c-8a9620e72182";

async fn start_sub(post_body: &'static str, gets: Vec<Reply>) -> (Arc<Fake>, SocketAddr) {
    let fake = Arc::new(Fake {
        replies: Mutex::new(gets.into()),
        ..Default::default()
    });
    let app = Router::new()
        .route(
            "/v1/subscriptions",
            post(move |State(s): State<Arc<Fake>>, h: HeaderMap| async move {
                s.calls.lock().unwrap().push(("post".into(), None, h));
                Response::builder()
                    .header("corro-query-id", QID)
                    .body(Body::from(post_body))
                    .unwrap()
            }),
        )
        .route(
            "/v1/subscriptions/{id}",
            get(
                |State(s): State<Arc<Fake>>, RawQuery(q): RawQuery, h: HeaderMap| async move {
                    handle(s, "get".into(), q, h).await
                },
            ),
        )
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (fake, addr)
}

fn sub_opts() -> SubscribeOptions {
    SubscribeOptions {
        buffer: 64,
        max_reconnect_attempts: 3,
        cancel: CancellationToken::new(),
    }
}

async fn next(sub: &mut corrosion_client::Subscription) -> SubscriptionEvent {
    tokio::time::timeout(Duration::from_secs(5), sub.next())
        .await
        .expect("event within 5s")
        .expect("stream open")
}

/// Skip `Reconnecting` notices.
async fn next_data(sub: &mut corrosion_client::Subscription) -> SubscriptionEvent {
    loop {
        match next(sub).await {
            SubscriptionEvent::Reconnecting { .. } => continue,
            other => return other,
        }
    }
}

fn change_id(ev: &SubscriptionEvent) -> u64 {
    match ev {
        SubscriptionEvent::Change { change_id, .. } => *change_id,
        other => panic!("expected a change, got {other:?}"),
    }
}

#[tokio::test]
async fn snapshot_then_changes() {
    let body = concat!(
        "{\"columns\":[\"k\"]}\n{\"row\":[1,[\"a\"]]}\n{\"row\":[2,[\"b\"]]}\n{\"eoq\":{\"time\":0.0,\"change_id\":0}}\n",
        "{\"change\":[\"update\",1,[\"a2\"],1]}\n{\"change\":[\"insert\",3,[\"c\"],2]}\n"
    );
    let (_fake, addr) = start_sub(body, vec![]).await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let mut sub = client
        .subscribe(Statement::new("SELECT k FROM kv"), sub_opts())
        .unwrap();
    assert_eq!(
        next(&mut sub).await,
        SubscriptionEvent::Reset {
            columns: vec!["k".into()]
        }
    );
    assert_eq!(
        next(&mut sub).await,
        SubscriptionEvent::Row {
            rowid: 1,
            values: vec![SqlValue::Text("a".into())]
        }
    );
    assert_eq!(
        next(&mut sub).await,
        SubscriptionEvent::Row {
            rowid: 2,
            values: vec![SqlValue::Text("b".into())]
        }
    );
    assert_eq!(
        next(&mut sub).await,
        SubscriptionEvent::Ready { change_id: 0 }
    );
    assert_eq!(
        next(&mut sub).await,
        SubscriptionEvent::Change {
            kind: ChangeKind::Update,
            rowid: 1,
            values: vec![SqlValue::Text("a2".into())],
            change_id: 1
        }
    );
    assert_eq!(change_id(&next(&mut sub).await), 2);
    assert_eq!(sub.query_id().map(|u| u.to_string()).as_deref(), Some(QID));
}

#[tokio::test]
async fn clean_eof_resumes_from_last_change_id_with_auth() {
    let body = "{\"columns\":[\"k\"]}\n{\"eoq\":{\"time\":0.0,\"change_id\":5}}\n{\"change\":[\"update\",1,[\"x\"],6]}\n{\"change\":[\"update\",1,[\"y\"],7]}\n";
    let (fake, addr) = start_sub(
        body,
        vec![Reply::Ndjson("{\"change\":[\"update\",1,[\"z\"],8]}\n")],
    )
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let mut sub = client
        .subscribe(Statement::new("SELECT k FROM kv"), sub_opts())
        .unwrap();
    for _ in 0..2 {
        next(&mut sub).await; // Reset, Ready
    }
    assert_eq!(change_id(&next(&mut sub).await), 6);
    assert_eq!(change_id(&next(&mut sub).await), 7);
    assert!(matches!(
        next(&mut sub).await,
        SubscriptionEvent::Reconnecting { attempt: 1, .. }
    ));
    assert_eq!(change_id(&next(&mut sub).await), 8);
    let calls = fake.calls.lock().unwrap();
    let (_, query, headers) = calls.iter().find(|c| c.0 == "get").unwrap();
    assert_eq!(query.as_deref(), Some("from=7"));
    assert_eq!(
        headers["authorization"], "Bearer s3cret",
        "auth is sent on reconnect"
    );
}

#[tokio::test]
async fn resume_404_triggers_full_resync_with_reset() {
    let body = "{\"columns\":[\"k\"]}\n{\"eoq\":{\"time\":0.0,\"change_id\":3}}\n{\"change\":[\"update\",1,[\"x\"],4]}\n";
    let (fake, addr) = start_sub(
        body,
        vec![Reply::Json(
            404,
            serde_json::json!({"error":"could not find subscription with id"}),
        )],
    )
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let mut sub = client
        .subscribe(Statement::new("SELECT k FROM kv"), sub_opts())
        .unwrap();
    for _ in 0..3 {
        next_data(&mut sub).await; // Reset, Ready, Change(4)
    }
    assert_eq!(
        next_data(&mut sub).await,
        SubscriptionEvent::Reset {
            columns: vec!["k".into()]
        },
        "re-POSTed for a fresh snapshot"
    );
    let posts = fake
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.0 == "post")
        .count();
    assert_eq!(posts, 2);
}

#[tokio::test]
async fn min_change_id_error_triggers_resync() {
    let body = "{\"columns\":[\"k\"]}\n{\"eoq\":{\"time\":0.0,\"change_id\":1}}\n{\"change\":[\"update\",1,[\"x\"],2]}\n";
    let (fake, addr) = start_sub(
        body,
        vec![
            Reply::Ndjson("{\"error\":\"subscription already deleted older changes, min change id: 50\"}\n"),
            Reply::Ndjson("{\"columns\":[\"k\"]}\n{\"row\":[1,[\"x\"]]}\n{\"eoq\":{\"time\":0.0,\"change_id\":60}}\n"),
        ],
    )
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let mut sub = client
        .subscribe(Statement::new("SELECT k FROM kv"), sub_opts())
        .unwrap();
    for _ in 0..3 {
        next_data(&mut sub).await;
    }
    assert_eq!(
        next_data(&mut sub).await,
        SubscriptionEvent::Reset {
            columns: vec!["k".into()]
        }
    );
    assert!(matches!(
        next_data(&mut sub).await,
        SubscriptionEvent::Row { .. }
    ));
    assert_eq!(
        next_data(&mut sub).await,
        SubscriptionEvent::Ready { change_id: 60 }
    );
    let calls = fake.calls.lock().unwrap();
    let gets: Vec<_> = calls
        .iter()
        .filter(|c| c.0 == "get")
        .map(|c| c.1.clone())
        .collect();
    assert_eq!(
        gets,
        vec![Some("from=2".to_string()), None],
        "resume first, then a full GET without from"
    );
}

#[tokio::test]
async fn change_id_gap_triggers_resync() {
    let body = "{\"columns\":[\"k\"]}\n{\"eoq\":{\"time\":0.0,\"change_id\":1}}\n{\"change\":[\"update\",1,[\"x\"],2]}\n{\"change\":[\"update\",1,[\"y\"],4]}\n";
    let (_fake, addr) = start_sub(
        body,
        vec![Reply::Ndjson(
            "{\"columns\":[\"k\"]}\n{\"eoq\":{\"time\":0.0,\"change_id\":4}}\n",
        )],
    )
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let mut sub = client
        .subscribe(Statement::new("SELECT k FROM kv"), sub_opts())
        .unwrap();
    for _ in 0..2 {
        next_data(&mut sub).await;
    }
    assert_eq!(change_id(&next_data(&mut sub).await), 2);
    assert_eq!(
        next_data(&mut sub).await,
        SubscriptionEvent::Reset {
            columns: vec!["k".into()]
        },
        "change 4 is never delivered"
    );
    assert_eq!(
        next_data(&mut sub).await,
        SubscriptionEvent::Ready { change_id: 4 }
    );
}

#[tokio::test]
async fn gives_up_after_max_reconnects_with_failed() {
    let body = "{\"columns\":[\"k\"]}\n{\"eoq\":{\"time\":0.0,\"change_id\":1}}\n";
    let (_fake, addr) = start_sub(
        body,
        vec![
            Reply::Ndjson(""),
            Reply::Ndjson(""),
            Reply::Ndjson(""),
            Reply::Ndjson(""),
        ],
    )
    .await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let mut sub = client
        .subscribe(Statement::new("SELECT k FROM kv"), sub_opts())
        .unwrap();
    let mut saw_failed = false;
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(5), sub.next()).await {
        if matches!(ev, SubscriptionEvent::Failed(_)) {
            saw_failed = true;
        }
    }
    assert!(saw_failed, "the stream ends with Failed");
}

/// A streaming fake whose body is fed through a bounded channel, to observe backpressure.
async fn start_streaming(
    lines: usize,
    line_bytes: usize,
) -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let produced = Arc::new(AtomicUsize::new(0));
    let p = produced.clone();
    let app = Router::new().route(
        "/v1/subscriptions",
        post(move || {
            let p = p.clone();
            async move {
                let (tx, rx) =
                    tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(1);
                tokio::spawn(async move {
                    let pad = "x".repeat(line_bytes);
                    let _ = tx
                        .send(Ok(bytes::Bytes::from(
                            "{\"columns\":[\"k\"]}\n{\"eoq\":{\"time\":0.0,\"change_id\":0}}\n",
                        )))
                        .await;
                    for i in 1..=lines {
                        let line = format!("{{\"change\":[\"update\",1,[\"{pad}\"],{i}]}}\n");
                        if tx.send(Ok(bytes::Bytes::from(line))).await.is_err() {
                            return;
                        }
                        p.fetch_add(1, Ordering::SeqCst);
                    }
                    std::future::pending::<()>().await;
                });
                let stream = futures::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                });
                Response::builder()
                    .header("corro-query-id", QID)
                    .body(Body::from_stream(stream))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, produced)
}

#[tokio::test]
async fn slow_consumer_applies_backpressure_and_loses_nothing() {
    use std::sync::atomic::Ordering;
    let total = 10_000;
    let (addr, produced) = start_streaming(total, 1024).await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let mut sub = client
        .subscribe(
            Statement::new("SELECT k FROM kv"),
            SubscribeOptions {
                buffer: 1,
                ..sub_opts()
            },
        )
        .unwrap();
    next(&mut sub).await; // Reset
    tokio::time::sleep(Duration::from_millis(500)).await; // consumer idle
    let while_idle = produced.load(Ordering::SeqCst);
    assert!(
        while_idle < total,
        "the producer must be blocked by backpressure, but sent all {total} lines"
    );
    next(&mut sub).await; // Ready
    for expected in 1..=total as u64 {
        assert_eq!(change_id(&next(&mut sub).await), expected);
    }
}

#[tokio::test]
async fn cancel_stops_stream() {
    let (addr, _produced) = start_streaming(0, 0).await;
    let client = CorrosionClient::new(config(addr)).unwrap();
    let cancel = CancellationToken::new();
    let mut sub = client
        .subscribe(
            Statement::new("SELECT k FROM kv"),
            SubscribeOptions {
                cancel: cancel.clone(),
                ..sub_opts()
            },
        )
        .unwrap();
    next(&mut sub).await; // Reset
    next(&mut sub).await; // Ready
    cancel.cancel();
    let end = tokio::time::timeout(Duration::from_secs(2), sub.next())
        .await
        .expect("stream ends promptly");
    assert!(end.is_none(), "{end:?}");
}

#[tokio::test]
async fn subscribe_rejects_writes() {
    let client = CorrosionClient::new(config("127.0.0.1:9".parse().unwrap())).unwrap();
    assert!(matches!(
        client.subscribe(insert(), sub_opts()),
        Err(Error::Guard(_))
    ));
}
