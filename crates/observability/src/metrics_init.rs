//! Prometheus recorder, served by the app on its separate metrics listener.

use crate::{ObsError, names};
use metrics::{Unit, describe_counter, describe_gauge, describe_histogram, gauge};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle, PrometheusRecorder};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Latency buckets (seconds) shared by every duration histogram.
pub const LATENCY_BUCKETS: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Rendering handle for the installed recorder.
#[derive(Clone)]
pub struct Metrics {
    handle: PrometheusHandle,
}

impl std::fmt::Debug for Metrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Metrics")
    }
}

impl Metrics {
    /// Build and install the process-wide recorder (call once, at startup).
    pub fn install() -> Result<Metrics, ObsError> {
        let (recorder, metrics) = build_recorder();
        metrics::set_global_recorder(recorder)
            .map_err(|e| ObsError::RecorderInstalled(e.to_string()))?;
        describe_all();
        Ok(metrics)
    }

    /// Prometheus text exposition of everything recorded so far.
    pub fn render(&self) -> String {
        self.handle.render()
    }

    /// Housekeeping for histograms; call periodically.
    pub fn run_upkeep(&self) {
        self.handle.run_upkeep();
    }
}

/// A recorder plus its handle, not installed anywhere (tests use it with a local recorder).
pub fn build_recorder() -> (PrometheusRecorder, Metrics) {
    let recorder = PrometheusBuilder::new()
        .set_buckets(LATENCY_BUCKETS)
        .map(PrometheusBuilder::build_recorder)
        // `set_buckets` only fails for an empty slice; LATENCY_BUCKETS is not empty.
        .unwrap_or_else(|_| PrometheusBuilder::new().build_recorder());
    let handle = recorder.handle();
    (recorder, Metrics { handle })
}

pub fn describe_all() {
    describe_counter!(
        names::CHECKS_TOTAL,
        "Checks this node finished, by check type and outcome"
    );
    describe_histogram!(
        names::CHECK_DURATION_SECONDS,
        "Check duration on this node, by check type"
    );
    describe_counter!(
        names::CHECKS_SKIPPED_TOTAL,
        "Check windows this node skipped, by reason (overrun, capacity, not_owner)"
    );
    describe_counter!(
        names::CHECKS_UNPUBLISHED_TOTAL,
        "Checks this node ran but did not publish, by reason (chain_read)"
    );
    describe_gauge!(names::MONITORS_ASSIGNED, "Monitors assigned to this node");
    describe_counter!(
        names::INCIDENTS_TOTAL,
        "Automatic incident changes this node wrote, by transition"
    );
    describe_counter!(
        names::RECONCILE_ERRORS_TOTAL,
        "Monitors whose incident changes this node failed to write"
    );
    describe_counter!(
        names::RECONCILE_SKIPPED_TOTAL,
        "Health snapshots skipped because the incident projection had not loaded yet"
    );
    describe_counter!(
        names::NOTIFICATIONS_TOTAL,
        "Delivery attempts this node recorded, by provider and outcome"
    );
    describe_gauge!(
        names::NOTIFICATIONS_PENDING,
        "Notifications this node saw that are neither delivered nor finished"
    );
    describe_counter!(
        names::DISPATCH_ERRORS_TOTAL,
        "Dispatcher passes or attempt writes that failed"
    );
    describe_counter!(
        names::OUTBOX_ERRORS_TOTAL,
        "Outbox passes or row writes that failed"
    );
    describe_counter!(
        names::ALERTING_ERRORS_TOTAL,
        "Incident projection refreshes, health evaluations or notifier publications that failed, by task"
    );
    describe_gauge!(
        names::EVENT_STREAMS,
        "Event stream subscribers on this node"
    );
    describe_counter!(
        names::EVENTS_PUBLISHED_TOTAL,
        "Events this node's hub published, by topic"
    );
    describe_counter!(
        names::EVENT_CLIENTS_LAGGED_TOTAL,
        "Event stream subscribers dropped with a resync because their queue was full"
    );
    describe_counter!(
        names::EVENT_STREAMS_REFUSED_TOTAL,
        "Event streams refused with 429 because the node or the caller held as many as it may, by limit"
    );
    describe_counter!(
        names::HTTP_REQUESTS_TOTAL,
        "HTTP requests handled, by route template and status class"
    );
    describe_histogram!(
        names::HTTP_REQUEST_DURATION_SECONDS,
        Unit::Seconds,
        "HTTP request latency by route template"
    );
    describe_counter!(
        names::REPLICATED_ROWS_INVALID_TOTAL,
        "Replicated rows skipped because they failed validation"
    );
    describe_histogram!(
        names::STATUS_BOARD_RECOMPUTE_SECONDS,
        Unit::Seconds,
        "Time one status board pass takes to recompute every live page's summary"
    );
    describe_gauge!(
        names::STATUS_PAGES,
        "Live status pages on this node's board, by state (published, draft, conflicted)"
    );
    describe_counter!(
        names::STATUS_RENDER_ERRORS_TOTAL,
        "Status page renders that failed, by template (the reason is logged)"
    );
    describe_counter!(
        names::PUBLIC_HTTP_REQUESTS_TOTAL,
        "Requests answered by the public status page listener, by route shape and status class"
    );
    describe_histogram!(
        names::PUBLIC_HTTP_REQUEST_DURATION_SECONDS,
        Unit::Seconds,
        "Time the public status page listener takes to answer, by route shape"
    );
    describe_counter!(
        names::PUBLIC_RATE_LIMITED_TOTAL,
        "Requests the public status page listener refused with 429, by route shape"
    );
    describe_gauge!(
        names::PUBLIC_LIVE_STREAMS,
        "Public status page streams currently open on this node"
    );
    describe_counter!(
        names::PUBLIC_LIVE_REFUSED_TOTAL,
        "Public status page streams refused because the node or address limit was reached"
    );
    describe_counter!(
        names::AUDIT_LABEL_FAILURES_TOTAL,
        "Label lookups (audit log, admin token list) that failed; the page was served without labels"
    );
    describe_counter!(
        names::HEARTBEAT_WRITES_TOTAL,
        "Heartbeat writes to the local Corrosion, by outcome"
    );
    describe_gauge!(
        names::MESH_NODES,
        "Peers by liveness state, as observed by this node"
    );
    describe_gauge!(names::READY, "1 when this node is ready to serve traffic");
    describe_counter!(
        names::REVISIONS_COMPACTED_TOTAL,
        "Monitor revisions deleted by compaction"
    );
    describe_gauge!(names::BUILD_INFO, "Build information (always 1)");
    describe_gauge!(
        names::SCHEMA_VERSION,
        "Application schema version this build requires"
    );
    describe_gauge!(
        names::PROCESS_RESIDENT_MEMORY_BYTES,
        Unit::Bytes,
        "Resident memory of this process"
    );
    describe_counter!(
        names::AUTH_REQUESTS_TOTAL,
        "Credentials presented to the API, by kind and outcome"
    );
    describe_counter!(
        names::AUTH_SIGNINS_TOTAL,
        "Passkey sign-ins and enrollments, by outcome"
    );
    describe_counter!(
        names::AUTH_RATE_LIMITED_TOTAL,
        "Sign-in requests refused by this node's rate limits"
    );
    describe_gauge!(
        names::AUTH_CEREMONIES_PENDING,
        "WebAuthn ceremonies held in memory on this node"
    );
    describe_counter!(
        names::AUTH_COMPACTED_TOTAL,
        "Auth rows removed by compaction, by kind"
    );
}

pub fn record_build_info(version: &str, git_sha: &str, schema_version: u32) {
    gauge!(names::BUILD_INFO, "version" => version.to_string(), "git_sha" => git_sha.to_string())
        .set(1.0);
    gauge!(names::SCHEMA_VERSION).set(f64::from(schema_version));
}

/// Sample process resource usage once.
pub fn record_process_metrics_once() {
    if let Some(usage) = memory_stats::memory_stats() {
        #[allow(clippy::cast_precision_loss)]
        gauge!(names::PROCESS_RESIDENT_MEMORY_BYTES).set(usage.physical_mem as f64);
    }
}

/// Sample process metrics and run recorder upkeep every `every` until cancelled.
pub fn spawn_process_metrics(
    metrics: Metrics,
    every: Duration,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            record_process_metrics_once();
            metrics.run_upkeep();
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(every) => {}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names;

    #[test]
    fn every_metric_has_a_description() {
        let (recorder, metrics) = build_recorder();
        metrics::with_local_recorder(&recorder, || {
            describe_all();
            for name in names::ALL {
                metrics::counter!(*name).increment(1);
            }
        });
        let out = metrics.render();
        let undescribed: Vec<&str> = names::ALL
            .iter()
            .copied()
            .filter(|name| !out.contains(&format!("# HELP {name} ")))
            .collect();
        assert!(undescribed.is_empty(), "no description: {undescribed:?}");
    }

    #[test]
    fn build_info_rendered() {
        let (recorder, metrics) = build_recorder();
        metrics::with_local_recorder(&recorder, || record_build_info("0.1.0", "abc", 1));
        let out = metrics.render();
        let line = out
            .lines()
            .find(|l| l.starts_with("meshuptime_build_info{"))
            .unwrap_or_else(|| panic!("{out}"));
        assert!(
            line.contains("version=\"0.1.0\"")
                && line.contains("git_sha=\"abc\"")
                && line.ends_with(" 1"),
            "{line}"
        );
        assert!(
            out.lines().any(|l| l == "meshuptime_schema_version 1"),
            "{out}"
        );
    }

    #[test]
    fn latency_metrics_are_bucketed_histograms() {
        let (recorder, metrics) = build_recorder();
        metrics::with_local_recorder(&recorder, || {
            metrics::histogram!(names::HTTP_REQUEST_DURATION_SECONDS, "route" => "/livez")
                .record(0.003);
        });
        let out = metrics.render();
        assert!(
            out.contains("meshuptime_http_request_duration_seconds_bucket{"),
            "{out}"
        );
        assert!(out.contains("le=\"0.005\""), "{out}");
    }

    #[test]
    fn process_memory_is_reported() {
        let (recorder, metrics) = build_recorder();
        metrics::with_local_recorder(&recorder, record_process_metrics_once);
        let out = metrics.render();
        let value: f64 = out
            .lines()
            .find_map(|l| l.strip_prefix("meshuptime_process_resident_memory_bytes "))
            .unwrap_or_else(|| panic!("{out}"))
            .parse()
            .unwrap();
        assert!(
            value > 1_000_000.0,
            "a test process uses more than 1 MB: {value}"
        );
    }
}
