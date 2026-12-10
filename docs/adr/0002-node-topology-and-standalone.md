# ADR-0002: Node topology — app plus local Corrosion sidecar; standalone is single-node Corrosion

- Status: Accepted (2026-12-05). The standalone decision was made by the user.

## Context

- Spec §4.7: nodes talk to their local Corrosion.
- Spec §6: the app uses Corrosion's HTTP API.
- Spec §24: three deployment modes. Standalone is described as "Local SQLite storage, no mandatory external
  dependencies".
- Corrosion is a separate Rust program with no supported embedding API.

## Decision

1. **Each full node runs two processes**: `meshuptime` and a local Corrosion agent.
   - In Docker Compose they are two containers on a **per-node private network**.
   - Corrosion's HTTP API listens only there and on loopback.
   - Gossip (UDP) is the only port peers reach.
2. **Standalone mode is a single-node Corrosion with no peers** (gossip bound to loopback, plaintext). This is the
   user's decision on 2026-12-05, and a deliberate deviation from spec §24's literal "local SQLite" wording.
   Corrosion *is* local SQLite, and this keeps **one** storage implementation. Moving from standalone to mesh is a
   configuration change plus a restart, with no data migration.
3. **An all-in-one image is deferred.** In that image the app would supervise a bundled Corrosion, so a homelab user
   runs one container.

## Alternatives considered

- **A native SQLite backend for standalone** (the spec's wording). Rejected for now by the user:
  - a second implementation of every repository;
  - a second schema migrator;
  - an export/import path to join a mesh.

  Revisit if the B3 benchmark shows the second process is too heavy for 512 MB-class hosts.
- **Shared network namespace (`network_mode: service:corrosion`).** Rejected: the dependent container loses its
  network when Corrosion restarts. One-off partition helpers keep that technique for tests only.
- **Embedding corro-agent.** Rejected (ADR-0001).

## Consequences

- Two processes per node. Their combined memory and CPU are measured in B3 (spec §23).
- The app must cope with Corrosion restarting independently. The client reconnects and readiness reflects it; this is
  tested in D4.
- Standalone and mesh run the same code and the same tests.
