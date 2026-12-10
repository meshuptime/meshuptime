# ADR-0003: Separate replicated control-plane state from local data-plane telemetry

- Status: Accepted (2026-12-05)

## Context

Spec §9 forbids globally replicating unbounded raw monitoring history. Every Corrosion write is broadcast to every
node and kept in cr-sqlite bookkeeping, so replication cost grows with nodes × write rate. Spec §23 warns not to
confuse replication with write scaling.

## Decision

- **In Corrosion:** only bounded, globally relevant state.
  - Today: monitor identity and revisions (history compacted per ADR-0005), node registrations, and heartbeats (one
    row per node, overwritten in place).
  - Later: health summaries, incidents, status pages, notification state, and users.
- **Locally (Phase 3):** raw probe observations, timings and payloads, in node-local SQLite with retention. An
  optional export interface (e.g. ClickHouse) comes later and is never required.

## Alternatives considered

- **Replicate every observation.** Rejected. Cost is O(nodes × checks), and deletes need the reaper, which risks
  divergence for long-partitioned nodes.

## Consequences

- When a node is permanently lost, its raw history goes with it. This is documented in `backup-recovery.md`.
- Heartbeats are the largest replicated write load in this milestone, about 0.2 writes/s per node at a 5 s interval.
  B4 measures their effect on WAL and bookkeeping growth.
