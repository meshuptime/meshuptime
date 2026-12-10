# ADR-0007: Application-owned membership and locally observed liveness

- Status: Accepted (2026-12-05)

## Context

Spec §12 asks for:

- a separation between transport membership and application eligibility;
- no invented membership APIs.

Corrosion v1.0.0 has no documented membership endpoint. `__corro_members` and the admin socket are internal, and
`/v1/health` gives only a count, and only when lag data exists.

**Amended by ADR-0017 (2026-12-06):** the orchestration controller reads the admin socket's `cluster members`
(read-only) and may ask for `cluster rejoin`. It uses them only for the agent it supervises: to detect isolation
and to recover from it. Application liveness still comes from heartbeats as decided here, and `__corro_members`
is still never queried.

## Decision

- **Rows.** Each node writes, alone, its own:
  - `nodes` row: a full rewrite at startup and every 12 heartbeats, so a fresh database catches up past old
    `col_version`s;
  - `node_heartbeats` row: `boot_id`, `seq`, `sent_at_ms`, `state`, `ready`, written every 5 s ±10%.
- **Liveness** is computed **locally by each observer** from when it *saw* a heartbeat change, on its monotonic clock:
  - `alive` up to 3 intervals since the last change; `suspect` up to 6; `down` after that;
  - `unknown` becomes `down` once that threshold has passed since observation began;
  - `left` after a `stopping` heartbeat.
- **Local storage failures** pause aging, and the node reports itself `isolated`.
- **Per-peer clock skew** is estimated as the minimum of the gap between when a heartbeat is received locally and its
  `sent_at_ms`. It is reported for information only.
- **Actor binding.** The node records its Corrosion `actor_id`, taken from transaction responses, in its row and in
  its data dir. A change means the local database was wiped, which triggers warm-up (ADR-0014). Two actor ids for one
  node id means a clone.
- **Transport signals.** Corrosion `/v1/health` (called with `failure_status=200`) supplies informational signals:
  `members`, `gaps`, `queue_size` and `p99_lag`.

## Alternatives considered

- **Query `__corro_members`.** Rejected: an undocumented internal table (spec §12).
- **Compare remote wall clocks with our own.** Rejected: sensitive to clock skew.

## Consequences

- About 0.2 replicated writes per second per node. B4 soak-tests the bookkeeping growth.
- Ghost nodes (permanently gone) stay `down` until decommissioning exists (Phase 4).
