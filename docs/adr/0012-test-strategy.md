# ADR-0012: Test strategy — native Corrosion for integration, Docker Compose for distributed tests

- Status: Accepted (2026-12-05)

## Decision

| Tier | Runs | Needs | What |
|---|---|---|---|
| Unit | `cargo test --workspace` | nothing | Domain proptests (convergence, causality, compaction); client parsing and classification against an in-test fake server; SQL and schema lint (rusqlite in memory); API in-process tests with the memory store; contract tests |
| Integration | `cargo xtask test integration` | the pinned binary (`xtask corrosion fetch`) | The real Corrosion v1.0.0 binary, launched by `testkit` on loopback: client characterization, repositories (shared contract suite), schema upgrade, 2–3-node replication and conflicts, mTLS rejection, standalone-to-mesh |
| Distributed | `cargo xtask test distributed` | Docker Desktop | A 3-node (plus join node) compose cluster with mTLS and separate volumes. Covers D1–D8: replication both ways, node loss, Corrosion restart, partition and heal, join, wipe and rejoin, replays |
| Benchmarks | `meshuptime-bench` | Docker Desktop | B1–B4 with recorded environment and methodology |

- **Partitions.** One-off helper containers attach to the Corrosion container's network namespace with `NET_ADMIN`
  (only the helper gets it). Each adds a dedicated iptables chain dropping UDP 8787 in both directions. Healing
  deletes only that chain.
- **Convergence** is asserted on **normalized domain state** fetched through the API (monitor heads, statuses, spec
  hashes, node sets), never on internal database metadata (spec §27).
- **The native harness:**
  - short `/tmp/mu-*` directories, for the 104-byte macOS socket path limit;
  - an explicit `admin.path`;
  - loopback `client_addr`;
  - retries when a port is already in use;
  - process groups that are killed on drop;
  - pidfiles so `xtask` can reap orphans;
  - bounded parallelism.

## Alternatives considered

- **testcontainers for everything.** Rejected for the inner loop: it needs Docker for every test, and the Docker daemon
  is often not running on developer machines. The native macOS and Linux binaries exist, so integration tests need no
  Docker.
- **A home-made UDP proxy for native partitions.** Rejected: it adds complexity, while iptables in a container is the
  standard, faithful approach.

## Consequences

- The spec's `tests/integration` and `tests/security` live in each crate's `tests/` directory, mapped in
  `docs/development.md`. `tests/distributed` is a workspace crate. Chaos tests are Phase 6.
