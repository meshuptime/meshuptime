# ADR-0011: Observability

- Status: Accepted (2026-12-05)

## Decision

- **Logging and tracing.** Structured logs via `tracing` (JSON in containers, pretty in development). Spans carry the
  request id and the operation name. Secrets and SQL parameters are never logged.
- **Metrics.** Use the `metrics` facade, rendered by `metrics-exporter-prometheus`, on a **separate metrics listener**
  (`metrics.listen`), so `/metrics` is never exposed on the public API port. Two crates were rejected: tikv
  `prometheus` (no release since 2025-03) and prometheus-client (its typed, registry-based API is more verbose).
- **Metric names.**
  - App metrics come from `meshuptime_observability::names` and use the prefix `meshuptime_`.
  - The reusable `corrosion-client` crate owns its own prefix, `corrosion_client_`, so the library stays independent
    of the app (an execution ruling, 2026-12-05).
  - **No label ever carries a URL, monitor name, or user identifier.**
- **Health concepts** (spec §25), each exposed separately:
  - process liveness (`/livez`);
  - readiness (`/readyz`);
  - local database read/write status;
  - mesh view (`/api/v1/mesh`);
  - replication signals (Corrosion `/v1/health`, called with `failure_status=200`);
  - monitoring (none yet).
- **Corrosion's own metrics** (`corro_*`) are scraped directly from its private `telemetry.prometheus.addr`.
- **Optional OTLP tracing.** Set `OTEL_EXPORTER_OTLP_ENDPOINT=http://collector:4318` to send HTTP/protobuf traces,
  or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` for a full traces URL. With neither, no exporter runs.
  `OTEL_SDK_DISABLED=true` disables it. Request spans include the method, route **template** and response status;
  headers, raw paths, query strings and local log events are never exported. The filter for local logs is independent.
  A bounded SDK batch queue keeps collector I/O off request tasks; shutdown flushes for up to three seconds.

## Consequences

- Dashboards combine `meshuptime_*`, `corrosion_client_*`, process metrics and `corro_*`.
