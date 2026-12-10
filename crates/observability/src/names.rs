//! Application metric names. No label may carry a URL, monitor name or user id (spec §25).
//! The reusable corrosion-client crate owns its own `corrosion_client_*` names.

/// Counter; labels: `method`, `route` (template, not raw path), `status_class` (`2xx`...).
pub const HTTP_REQUESTS_TOTAL: &str = "meshuptime_http_requests_total";
/// Histogram (seconds); labels: `method`, `route`.
pub const HTTP_REQUEST_DURATION_SECONDS: &str = "meshuptime_http_request_duration_seconds";
/// Counter; label: `table`. Replicated rows that failed validation and were skipped.
pub const REPLICATED_ROWS_INVALID_TOTAL: &str = "meshuptime_replicated_rows_invalid_total";
/// Counter; label: `outcome` (`ok` | `error` | `suppressed`: not applied because the stored
/// heartbeat was newer).
pub const HEARTBEAT_WRITES_TOTAL: &str = "meshuptime_heartbeat_writes_total";
/// Gauge; label: `liveness`. Peers per liveness state, as seen by this node.
pub const MESH_NODES: &str = "meshuptime_mesh_nodes";
/// Gauge: 1 when this node is ready.
pub const READY: &str = "meshuptime_ready";
/// Counter: monitor revisions deleted by compaction.
pub const REVISIONS_COMPACTED_TOTAL: &str = "meshuptime_revisions_compacted_total";
/// Gauge (always 1); labels: `version`, `git_sha`.
pub const BUILD_INFO: &str = "meshuptime_build_info";
/// Gauge: application schema version this build requires.
pub const SCHEMA_VERSION: &str = "meshuptime_schema_version";
/// Gauge (bytes): resident memory of this process.
pub const PROCESS_RESIDENT_MEMORY_BYTES: &str = "meshuptime_process_resident_memory_bytes";

/// Counter; labels: `via` (`session` | `api_token` | `bootstrap`), `outcome` (`ok` |
/// `rejected`). Credentials presented to the API; never labelled with a user or token.
pub const AUTH_REQUESTS_TOTAL: &str = "meshuptime_auth_requests_total";
/// Counter; label: `outcome` (`ok` | `failed`). Passkey sign-ins and enrollments.
pub const AUTH_SIGNINS_TOTAL: &str = "meshuptime_auth_signins_total";
/// Counter; label: `route` (template). Requests refused by the per-node sign-in rate limits.
pub const AUTH_RATE_LIMITED_TOTAL: &str = "meshuptime_auth_rate_limited_total";
/// Gauge: WebAuthn ceremonies held in memory on this node.
pub const AUTH_CEREMONIES_PENDING: &str = "meshuptime_auth_ceremonies_pending";
/// Counter; label: `kind` (`credential` | `deleted_user_row` | `audit`). Rows removed by auth
/// compaction.
pub const AUTH_COMPACTED_TOTAL: &str = "meshuptime_auth_compacted_total";

/// Counter: audit label lookups that failed; the page was served without labels.
pub const AUDIT_LABEL_FAILURES_TOTAL: &str = "meshuptime_audit_label_failures_total";

/// Histogram (seconds): one pass of the status board, recomputing every live page's summary.
pub const STATUS_BOARD_RECOMPUTE_SECONDS: &str = "meshuptime_status_board_recompute_seconds";
/// Gauge; label: `state` (`published` | `draft` | `conflicted`). Live status pages this node's
/// board holds; `conflicted` counts pages that lose a slug or domain to another page.
pub const STATUS_PAGES: &str = "meshuptime_status_pages";
/// Counter; label: `template`. Renders of a status page template that failed (the request got
/// the fixed 500 body; the reason is logged).
pub const STATUS_RENDER_ERRORS_TOTAL: &str = "meshuptime_status_render_errors_total";
/// Counter; labels: `route` (the route's shape, never a slug, host or path), `status_class`.
/// Requests answered by the public status page listener.
pub const PUBLIC_HTTP_REQUESTS_TOTAL: &str = "meshuptime_public_http_requests_total";
/// Histogram (seconds); label: `route`. Time to answer a request on the public listener.
pub const PUBLIC_HTTP_REQUEST_DURATION_SECONDS: &str =
    "meshuptime_public_http_request_duration_seconds";
/// Counter; label: `route`. Requests the public listener refused with 429 (per-address limits).
pub const PUBLIC_RATE_LIMITED_TOTAL: &str = "meshuptime_public_rate_limited_total";
pub const PUBLIC_LIVE_STREAMS: &str = "meshuptime_public_live_streams";
pub const PUBLIC_LIVE_REFUSED_TOTAL: &str = "meshuptime_public_live_refused_total";

pub const ALL: &[&str] = &[
    HTTP_REQUESTS_TOTAL,
    HTTP_REQUEST_DURATION_SECONDS,
    REPLICATED_ROWS_INVALID_TOTAL,
    HEARTBEAT_WRITES_TOTAL,
    MESH_NODES,
    READY,
    REVISIONS_COMPACTED_TOTAL,
    BUILD_INFO,
    SCHEMA_VERSION,
    PROCESS_RESIDENT_MEMORY_BYTES,
    AUTH_REQUESTS_TOTAL,
    AUTH_SIGNINS_TOTAL,
    AUTH_RATE_LIMITED_TOTAL,
    AUTH_CEREMONIES_PENDING,
    AUTH_COMPACTED_TOTAL,
    AUDIT_LABEL_FAILURES_TOTAL,
    STATUS_BOARD_RECOMPUTE_SECONDS,
    STATUS_PAGES,
    STATUS_RENDER_ERRORS_TOTAL,
    PUBLIC_HTTP_REQUESTS_TOTAL,
    PUBLIC_HTTP_REQUEST_DURATION_SECONDS,
    PUBLIC_RATE_LIMITED_TOTAL,
    PUBLIC_LIVE_STREAMS,
    PUBLIC_LIVE_REFUSED_TOTAL,
    CHECKS_TOTAL,
    CHECK_DURATION_SECONDS,
    CHECKS_SKIPPED_TOTAL,
    CHECKS_UNPUBLISHED_TOTAL,
    MONITORS_ASSIGNED,
    INCIDENTS_TOTAL,
    RECONCILE_ERRORS_TOTAL,
    RECONCILE_SKIPPED_TOTAL,
    NOTIFICATIONS_TOTAL,
    NOTIFICATIONS_PENDING,
    DISPATCH_ERRORS_TOTAL,
    OUTBOX_ERRORS_TOTAL,
    ALERTING_ERRORS_TOTAL,
    EVENT_STREAMS,
    EVENTS_PUBLISHED_TOTAL,
    EVENT_CLIENTS_LAGGED_TOTAL,
    EVENT_STREAMS_REFUSED_TOTAL,
];

/// Checks this node finished, by check type and outcome (`up`, `down`, `probe_error`).
pub const CHECKS_TOTAL: &str = "meshuptime_checks_total";
/// Check duration, by check type.
pub const CHECK_DURATION_SECONDS: &str = "meshuptime_check_duration_seconds";
/// Windows this node skipped, by reason (`overrun`, `capacity`, `not_owner`).
pub const CHECKS_SKIPPED_TOTAL: &str = "meshuptime_checks_skipped_total";
/// Checks this node ran but did not publish, by reason (`chain_read`: a one-runner run whose
/// chain head could not be read; it stays in local history only).
pub const CHECKS_UNPUBLISHED_TOTAL: &str = "meshuptime_checks_unpublished_total";
/// Monitors assigned to this node.
pub const MONITORS_ASSIGNED: &str = "meshuptime_monitors_assigned";

/// Counter; label: `transition` (`opened`, `reopened`, `confirmed`, `resolved`, `merged`).
/// Automatic incident changes this node wrote as a monitor's owner.
pub const INCIDENTS_TOTAL: &str = "meshuptime_incidents_total";
/// Counter: monitors whose incident changes this node failed to write (the next health
/// snapshot decides again).
pub const RECONCILE_ERRORS_TOTAL: &str = "meshuptime_reconcile_errors_total";
/// Counter: health snapshots the reconciler skipped because the incident projection had not
/// loaded yet.
pub const RECONCILE_SKIPPED_TOTAL: &str = "meshuptime_reconcile_skipped_total";

/// Counter; labels: `provider` (`webhook` | `slack` | `discord` | `email`), `outcome`
/// (`delivered` | `retry` | `failed` | `dead` | `suppressed`). Delivery attempts this node
/// recorded (`dead`: a retry that exhausted the notification's retries).
pub const NOTIFICATIONS_TOTAL: &str = "meshuptime_notifications_total";
/// Gauge: notifications this node saw that are not delivered or finished.
pub const NOTIFICATIONS_PENDING: &str = "meshuptime_notifications_pending";
/// Counter: dispatcher passes or attempt writes that failed (the next pass tries again).
pub const DISPATCH_ERRORS_TOTAL: &str = "meshuptime_dispatch_errors_total";
/// Counter: outbox passes or row writes that failed (the next pass tries again).
pub const OUTBOX_ERRORS_TOTAL: &str = "meshuptime_outbox_errors_total";
/// Counter; label: `task` (`projection` | `watcher` | `notifiers` | `status_catalog`). Incident
/// projection refreshes, health evaluations, `node_notifiers` publications and status catalog
/// reloads that failed (each is tried again; until then the previous state is served).
pub const ALERTING_ERRORS_TOTAL: &str = "meshuptime_alerting_errors_total";

/// Gauge: event stream subscribers on this node.
pub const EVENT_STREAMS: &str = "meshuptime_event_streams";
/// Counter; label: `topic` (`health` | `incidents` | `mesh`). Events this node's hub published.
pub const EVENTS_PUBLISHED_TOTAL: &str = "meshuptime_events_published_total";
/// Counter: subscribers dropped because their queue was full (they were sent a resync).
pub const EVENT_CLIENTS_LAGGED_TOTAL: &str = "meshuptime_event_clients_lagged_total";
/// Counter; label: `limit` (`node` | `principal`). Event streams refused with 429 because the
/// node, or the caller, held as many as it may.
pub const EVENT_STREAMS_REFUSED_TOTAL: &str = "meshuptime_event_streams_refused_total";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn metric_names_unique_and_prefixed() {
        let mut seen = HashSet::new();
        for name in ALL {
            assert!(name.starts_with("meshuptime_"), "{name}");
            assert!(seen.insert(*name), "duplicate metric name {name}");
        }
    }
}
