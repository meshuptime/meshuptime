# ADR-0018: The monitoring engine

- Status: Accepted (2026-12-06). Implemented and tested: unit and property tests per crate, the storage contract on
  memory and real Corrosion, and `three_nodes_check_a_target_and_agree_on_health` on three orchestrated nodes
  (`apps/server/tests/orchestration.rs`).
- Builds on: ADR-0003 (raw history stays local), ADR-0004 (single writer), ADR-0005 (spec versions), ADR-0007
  (liveness).
- Amended by: ADR-0023 (one-runner scheduling: `round_robin`, the API default, and `single`).

## Context

Monitors were stored, versioned and replicated, but nothing checked them. The engine has to run checks on many nodes
without a coordinator, keep replication bounded (ADR-0003 rejects replicating every observation), keep probes off
internal networks, and give every node the same answer to "is this monitor up?" from what the whole mesh saw.

## Decision

- **Crates.**
  - `meshuptime-probe`: HTTP, TCP, DNS and TLS checks behind a target policy.
  - `meshuptime-telemetry`: node-local SQLite history with hourly rollups and retention.
  - `meshuptime-engine`: assignment, scheduling, per-node verdicts, publication.
  - `domain`: observation identity, outcomes, health policy and the pure `aggregate`.
- **Outcomes.** `up`; `down(target failure)`; `probe_error(probe failure)`. Probe errors (policy refusal, a resolver
  that does not answer within half the deadline, no capacity, internal) are never evidence about the target and never
  count for uptime.
- **Target policy.** Probes reach only globally routable addresses unless `monitoring.allow_targets` opens ranges.
  The policy is enforced where connections are made: a guarded resolver for names (only permitted addresses are
  dialed), IP literals checked before the first request and on every redirect hop, no proxies. A monitor's own
  request headers are sent only to its URL's origin (redirects are then followed by the probe itself).
- **Identity.** Each (monitor, node) has a stable phase in the interval; a window starts at `phase + k·interval`.
  The logical id is SHA-256 over (monitor, revision, node, window start). Local history is first-write-wins on it;
  a restart resumes from the next window, so it can skip a window but never repeat one.
- **Assignment.** Weighted rendezvous hashing over registered workers that run checks (they advertise check types
  only while their engine runs, on a build with schema 4) and that this node sees alive or suspect, plus itself:
  `all_eligible`, top `per_region` per listed region, or top `replicas`. No exactly-once claim; differing views cause
  duplicates or brief gaps. The one-runner modes `round_robin` and `single`, where one node runs each window and the
  verdict streak passes from node to node, are in [ADR-0023](0023-one-runner-scheduling.md).
- **Scheduling.** One task with a `DelayQueue`. A check takes a per-target permit, then a global one; if it cannot
  start within a quarter of its interval it is recorded as `probe_error(capacity)`. An overrunning check skips its
  next window. A check never outlives its spec's timeout.
- **Verdicts.** Per node and monitor, with hysteresis: down after `fail_after` consecutive target failures, up after
  `recover_after` successes, `probe_error` after `fail_after` consecutive probe errors. Verdicts are keyed on a
  fingerprint of what is probed (check and timeout): a rename or a new health policy keeps them, a new target starts
  fresh.
- **Replication.** Schema 0009: `probe_states` (one row per monitor and node, written by that node), heartbeat
  tokens (insert-only, the newest valid) and pings (one row per monitor and receiving node, forward-only). A probe
  node publishes on a verdict or revision change, and otherwise at most once a minute when it has a newer
  observation. A node that stops observing stops refreshing, so its row goes stale everywhere.
- **Health is computed on read**, never stored. It is a pure function of the monitor's spec, its rows, this node's
  liveness view and the time. Verdicts count when fresh (default three times the larger of the interval and 60 s),
  about what the head revision probes, from nodes not seen down, and not `probe_error`. Then `any` / `majority` / `all` /
  `regions` decides `down`; some failing gives `degraded`; nothing counting gives `unknown` with a reason
  (`stale`, `partitioned`, `probe_errors`, `revision_pending`, …); a disabled monitor is `paused`.
- **Spec version 2** adds `health` and HTTP `expect_headers`. Specs that use neither are written as version 1, so
  builds from before keep reading ordinary monitors during a rolling upgrade.

## Alternatives considered

| Decision | Alternatives | Why this one |
|---|---|---|
| Replicate verdict rows | replicate every observation; a central aggregator | Bounded writes (monitors × nodes, about one a minute each), no coordinator, health from any node. |
| Health on read | materialize health rows | No competing writers, so no oscillation; any node answers alone. |
| Rendezvous hashing | consistent-hash ring; leader-assigned | Deterministic from membership alone, minimal movement, weights for free. |
| Guarded resolver | block by hostname; firewall only | Decided on the addresses actually dialed (no DNS rebinding), every redirect hop included. |

## Consequences

- Two nodes with different liveness views can briefly report different health. The difference ends when their
  views converge.
- History and uptime are per node. Losing a node loses its history (ADR-0003).
- Health is briefly `unknown` (`revision_pending`) after an edit that changes what is probed, until probes report on it.
- The public ping endpoint is limited per address (120 a minute); tokens of deleted monitors stop working.
- Maintenance windows (the `maintenance` state), incidents and notifications come with Phase 5.
