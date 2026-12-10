#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A real server exporting OTLP/HTTP protobuf to a loopback collector.

use axum::{Router, body::Bytes, routing::post};
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest, common::v1::any_value::Value,
};
use prost::Message as _;
use std::{process::Stdio, time::Duration};
use tokio::{net::TcpListener, process::Command, sync::mpsc};

#[tokio::test]
async fn traces_use_route_templates_and_flush_without_exporting_request_secrets() {
    let (send, mut batches) = mpsc::unbounded_channel();
    let collector = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = collector.local_addr().unwrap();
    let router = Router::new().route(
        "/v1/traces",
        post(move |body: Bytes| async move {
            send.send(body).unwrap();
            ([("content-type", "application/x-protobuf")], "")
        }),
    );
    tokio::spawn(async move { axum::serve(collector, router).await.unwrap() });
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_meshuptime"))
        .arg("serve")
        .env_clear()
        .env("MESHUPTIME__NODE__DATA_DIR", dir.path())
        .env("MESHUPTIME__HTTP__LISTEN", port.to_string())
        .env("MESHUPTIME__METRICS__LISTEN", "127.0.0.1:0")
        .env("MESHUPTIME__CORROSION__API_URL", "http://127.0.0.1:9")
        .env("MESHUPTIME__CORROSION__MAX_ATTEMPTS", "1")
        .env("MESHUPTIME__LOG__FILTER", "warn")
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", format!("http://{addr}"))
        .env("OTEL_BSP_SCHEDULE_DELAY", "60000")
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "server exited before binding"
            );
            if client
                .get(format!("http://{port}/livez"))
                .send()
                .await
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let private = "private-value-not-for-traces";
    let status = client
        .get(format!(
            "http://{port}/api/v1/heartbeats/{private}?q={private}"
        ))
        .bearer_auth(private)
        .header("x-request-id", private)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert!(
        Command::new("kill")
            .args(["-TERM", &child.id().unwrap().to_string()])
            .status()
            .await
            .unwrap()
            .success()
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let body = tokio::time::timeout(Duration::from_secs(3), batches.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!body.windows(private.len()).any(|w| w == private.as_bytes()));
    let request = ExportTraceServiceRequest::decode(body).unwrap();
    let span = request
        .resource_spans
        .iter()
        .flat_map(|r| &r.scope_spans)
        .flat_map(|s| &s.spans)
        .find(|s| {
            s.attributes.iter().any(|a| {
                a.key == "http.route"
                    && a.value.as_ref().and_then(|v| v.value.as_ref())
                        == Some(&Value::StringValue("/api/v1/heartbeats/{token}".into()))
            })
        })
        .expect("templated heartbeat route exported");
    assert_eq!(span.kind, 2, "OTLP server span");
    assert!(
        span.attributes
            .iter()
            .any(|a| a.key == "http.response.status_code"
                && a.value.as_ref().and_then(|v| v.value.as_ref())
                    == Some(&Value::IntValue(i64::from(status))))
    );
    assert!(
        span.events.is_empty(),
        "local events are not sent to the collector"
    );
}
