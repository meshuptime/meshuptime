//! Structured logging setup.

use crate::ObsError;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::SpanExporter;
use opentelemetry_sdk::{Resource, trace::SdkTracerProvider};
use std::time::Duration;
use tracing_subscriber::{EnvFilter, filter::filter_fn, prelude::*};

/// Only explicitly annotated spans go to the collector; logs, including the
/// founder's one-time local bootstrap message, must never become span events.
pub const REQUEST_TRACE_TARGET: &str = "meshuptime::http_request";

#[must_use = "keep the exporter until the server has drained its requests"]
pub struct TracingGuard(Option<SdkTracerProvider>);

impl Drop for TracingGuard {
    fn drop(&mut self) {
        if let Some(provider) = self.0.take()
            && provider
                .shutdown_with_timeout(Duration::from_secs(3))
                .is_err()
        {
            tracing::warn!("the OTLP exporter could not flush all spans before shutdown");
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TracingFormat {
    /// One JSON object per line (containers).
    Json,
    /// Human-readable (development).
    Pretty,
}

/// Install the global subscriber. Calling it again is a no-op (the first call wins).
pub fn init_tracing(format: TracingFormat, filter: &str) -> Result<TracingGuard, ObsError> {
    let filter = EnvFilter::try_new(filter).map_err(|e| ObsError::InvalidFilter(e.to_string()))?;
    let exporting = [
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    ]
    .iter()
    .any(|key| std::env::var(key).is_ok_and(|v| !v.is_empty()))
        && !std::env::var("OTEL_SDK_DISABLED").is_ok_and(|v| v.eq_ignore_ascii_case("true"));
    let provider = if exporting {
        let exporter = SpanExporter::builder()
            .with_http()
            .build()
            .map_err(|_| ObsError::TraceExporter)?;
        let service = std::env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "meshuptime".into());
        Some(
            SdkTracerProvider::builder()
                .with_resource(Resource::builder().with_service_name(service).build())
                .with_batch_exporter(exporter)
                .build(),
        )
    } else {
        None
    };
    let spans = provider.as_ref().map(|p| {
        tracing_opentelemetry::layer()
            .with_tracer(p.tracer("meshuptime"))
            .with_location(false)
            .with_threads(false)
            .with_target(false)
            .with_filter(filter_fn(|meta| {
                meta.is_span() && meta.target() == REQUEST_TRACE_TARGET
            }))
    });
    let logs = match format {
        TracingFormat::Json => tracing_subscriber::fmt::layer()
            .json()
            .with_current_span(true)
            .with_span_list(false)
            .boxed(),
        TracingFormat::Pretty => tracing_subscriber::fmt::layer().boxed(),
    };
    let installed = tracing_subscriber::registry()
        .with(spans)
        .with(logs.with_filter(filter))
        .try_init()
        .is_ok();
    Ok(TracingGuard(if installed { provider } else { None }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_log_filter_is_rejected() {
        assert!(matches!(
            init_tracing(TracingFormat::Json, "info,[[[bad"),
            Err(crate::ObsError::InvalidFilter(_))
        ));
    }
}
