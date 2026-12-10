//! Prometheus instrumentation via the `metrics` facade. Labels are low-cardinality:
//! operation names and error classes only, never SQL or parameters.

use crate::Op;
use metrics::{Unit, describe_counter, describe_histogram};

pub mod names {
    /// Counter; labels `op`, `outcome` (`ok` | `error`).
    pub const REQUESTS_TOTAL: &str = "corrosion_client_requests_total";
    /// Histogram (seconds); label `op`. One sample per attempt.
    pub const REQUEST_DURATION_SECONDS: &str = "corrosion_client_request_duration_seconds";
    /// Histogram: statements per transaction.
    pub const TX_STATEMENTS: &str = "corrosion_client_tx_statements";
    /// Counter; labels `op`, `class` (see `Error::metric_class`).
    pub const ERRORS_TOTAL: &str = "corrosion_client_errors_total";
    /// Counter; label `op`.
    pub const RETRIES_TOTAL: &str = "corrosion_client_retries_total";
    /// Counter; label `kind` (`resume` | `resync`).
    pub const SUBSCRIPTION_RECONNECTS_TOTAL: &str =
        "corrosion_client_subscription_reconnects_total";
}

/// Register descriptions with the installed recorder (optional).
pub fn describe() {
    describe_counter!(
        names::REQUESTS_TOTAL,
        "Corrosion API requests by operation and outcome"
    );
    describe_histogram!(
        names::REQUEST_DURATION_SECONDS,
        Unit::Seconds,
        "Corrosion API request latency per attempt"
    );
    describe_histogram!(names::TX_STATEMENTS, "Statements per Corrosion transaction");
    describe_counter!(names::ERRORS_TOTAL, "Corrosion client errors by class");
    describe_counter!(
        names::RETRIES_TOTAL,
        "Corrosion client retries by operation"
    );
    describe_counter!(
        names::SUBSCRIPTION_RECONNECTS_TOTAL,
        "Subscription resumes and full resyncs"
    );
}

pub(crate) fn op_label(op: Op) -> &'static str {
    match op {
        Op::Query => "query",
        Op::Transaction => "transaction",
        Op::Subscribe => "subscribe",
        Op::Health => "health",
    }
}
