# ADR-0009: Storage abstraction — focused repository traits, Corrosion and in-memory implementations

- Status: Accepted (2026-12-05)

## Context

Spec §7 asks for:

- typed repository traits;
- dependency injection;
- no ORM;
- three implementations: Corrosion, SQLite (standalone and telemetry), and in-memory (tests).

## Decision

- **Traits.** The `storage` crate defines `MonitorRepository`, `MonitorRevisionRepository`, `NodeRepository` and
  `StorageHealth`. Each returns typed domain objects; a replicated row that fails validation comes back as
  `Err(InvalidRow)`, so it is never silently dropped.
- **Implementations:**
  - `storage-corrosion` holds the production implementation. Its explicit SQL constants are linted (static, guard-safe)
    and checked against the schema in SQLite.
  - `storage::memory` holds the in-memory implementation for unit tests.
- **Shared contract.** A single suite (`storage::contract`) runs against **both** implementations, so the memory store
  can't drift from production semantics.
- **No SQLite control-plane backend.** By the user's decision (ADR-0002), standalone uses a single-node Corrosion.
  SQLite remains planned for local telemetry in Phase 3.
- **Later traits.** The other traits spec §7 lists — probe results, health, incidents, status pages, notifications,
  users, audit, rollups — arrive with their features. They are not defined as empty shells now.

## Alternatives considered

- **A generic SQL executor shared by Corrosion and SQLite.** Deferred; it is unnecessary without a SQLite control-plane
  backend.
- **An ORM.** Forbidden by the spec. It would also hide Corrosion's merge semantics.

## Consequences

- Adding a backend means implementing the traits and passing the contract suite.
