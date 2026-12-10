# Architecture decision records

| ADR | Decision |
|---|---|
| [0001](0001-pin-corrosion-and-own-client.md) | Pin Corrosion v1.0.0 release binaries by checksum; write our own HTTP client |
| [0002](0002-node-topology-and-standalone.md) | App plus local Corrosion sidecar per node; standalone is single-node Corrosion (user decision) |
| [0003](0003-control-plane-vs-data-plane.md) | Bounded control plane in Corrosion; raw telemetry stays local |
| [0004](0004-crdt-write-discipline.md) | Every replicated row has exactly one writer; no primary-key reuse; static SQL |
| [0005](0005-monitor-revisions-and-head-selection.md) | Immutable revisions; leaf-and-clock head rule; compaction |
| [0006](0006-idempotency-and-ambiguous-writes.md) | Idempotency keys; deterministic keyed monitor ids; ambiguous-write handling |
| [0007](0007-membership-and-liveness.md) | App-owned membership rows; liveness from local observation |
| [0008](0008-schema-ownership-and-evolution.md) | Declarative schema files; the app checks compatibility; schema-first rollout |
| [0009](0009-storage-abstraction.md) | Repository traits; Corrosion and in-memory implementations; shared contract suite |
| [0010](0010-api-conventions.md) | REST v1, Problem Details, cursors, idempotency and precondition headers |
| [0011](0011-observability.md) | tracing, metrics facade, separate metrics listener, no high-cardinality labels |
| [0012](0012-test-strategy.md) | Native Corrosion for integration tests; Docker Compose plus iptables for distributed tests |
| [0013](0013-mesh-security-and-trust.md) | mTLS gossip; private Corrosion API; enrolled nodes fully trusted; revocation by CRL (ADR-0017), CA rotation for a CA compromise |
| [0014](0014-readiness-and-lifecycle.md) | Readiness inputs, warm-up for fresh nodes, shutdown order |
| [0015](0015-authentication-and-authorization.md) | Passkey users with roles, scoped API tokens, browser sessions with CSRF, an audit log; supersedes the interim bootstrap token |
| [0016](0016-post-quantum-gossip-transport.md) | Patched Corrosion with X25519MLKEM768 and ML-DSA-65 gossip TLS; live verification before activation |
| [0017](0017-unified-mesh-orchestration.md) | One controller per full node supervises its Corrosion agent; enrollment packages, post-quantum peer protocol, designated authority, CRL revocation |
| [0018](0018-monitoring-engine.md) | Checks under a target policy, local history, rendezvous assignment, per-node verdicts replicated, health computed on read |
| [0019](0019-incidents-and-notifications.md) | Incidents as folded append-only events with one owner per monitor and merges after partitions; channels with node-local secrets; an outbox delivered at least once by one owner per notification |
| [0020](0020-event-streams-and-sdk.md) | One event hub per node over the health watcher, incident projection and mesh view; Server-Sent Events with a replay ring, bounded queues, per-topic scopes and per-node and per-caller limits; a TypeScript SDK generated from the contract |
| [0021](0021-kubernetes-deployment.md) | Helm chart of full members; a per-pod Service as gossip identity; the authority supplied as a Secret; a narrow join token and auto-join; api/worker pods out of scope |
| [0022](0022-cluster-tokens.md) | Cluster tokens: API tokens with no owning user, bounded by their scopes, minted by a person, the bootstrap token or the CLI, listed and revoked through the API |
| [0023](0023-one-runner-scheduling.md) | One-runner scheduling: `round_robin` (the API default) and `single` run each check window on one agreed node, the failure streak travels with the newest row, health is the chain head |
| [0024](0024-first-run-setup.md) | First-run setup: one replicated, revocable bootstrap token (user-defined or generated and logged once), a console `/setup` that revokes it, and `setup_required` meaning "no passkey" |
| [0025](0025-status-pages-and-announcements.md) | Server-rendered status pages, deterministic public claims, announcement delivery and page-scoped live updates |
