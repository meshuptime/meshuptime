# ADR-0008: Schema ownership and evolution

- Status: Accepted (2026-12-05)

## Context

- **Upstream.** Corrosion applies declarative schema files at startup and on reload. It has no schema API, it
  **starts even if the schema fails to apply**, and it rejects any change to an existing column definition.
- **Mixed versions (#620).** A version that writes an unknown column stays unapplied on a lagging node until that node
  restarts.
- **Spec §8** requires additive evolution, tolerance of mixed versions, and staged rollouts.

## Decision

- **Location.** Schema files live in `schemas/corrosion/`, one file per table with its indexes.
  - They are baked into our Corrosion image at `/etc/corrosion/schema`.
  - In development they are bind-mounted or referenced by the test harness.
- **Verification.** The app owns the check. At startup and every 60 s it compares `pragma_table_info` for every
  required table against its built-in manifest (`storage-corrosion::schema::REQUIRED`). While they differ, the app
  reports `schema_ok = false` and is **not ready**.
- **Additive only.** Allowed changes: new tables, new nullable or defaulted columns, and index changes.
- **Rollout:**
  1. Ship the schema to every node, with a rolling Corrosion restart.
  2. Verify on `/api/v1/nodes` that every node advertises the new `schema_version`.
  3. Deploy the writers.

  In Phase 4, writers will gate new-column writes on that cluster-wide view.
- **Readers** name their columns explicitly and tolerate default values.

## Alternatives considered

- **Push the schema through `/v1/transactions` DDL.** Rejected: it is accepted but **never replicated**, and bypasses
  Corrosion's schema tracking.
- **Distribute the schema automatically through Corrosion itself.** Rejected, matching upstream's own advice in issue
  #261: it is hard to reason about.

## Consequences

- Upgrades are two-phase.
- Column definitions are effectively permanent, so types and defaults are chosen up front.
