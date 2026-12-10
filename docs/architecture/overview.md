# Architecture overview

Full members run the API, monitoring engine and the Corrosion process bundled in the node image. The console is
optional. Operators can also use the API, CLI, TypeScript SDK or Terraform/OpenTofu provider.

## 1. Context

```
            operators / API clients / status-page visitors
                                 │  HTTPS via your proxy/LB (health-aware routing for HA)
                                 ▼
 ┌───────────────────────────── node A ─────────────────────────────┐
 │  meshuptime (one binary)                                          │
 │   ├─ API (axum)        /api/v1/*, /docs, /openapi.json            │
 │   ├─ public listener    status pages from in-memory snapshots       │
 │   ├─ application       monitors, incidents, alerts, auth, pages   │
 │   ├─ monitoring        local probes, telemetry, health verdicts   │
 │   ├─ mesh/controller   membership, enrollment, PKI, readiness     │
 │   └─ storage           repository traits → CorrosionStore         │
 │            │ HTTP (private per-node network or loopback; bearer)  │
 │            ▼                                                      │
 │  Corrosion v1.0.0 agent (supervised) ── SQLite + cr-sqlite        │
 └────────────┬──────────────────────────────────────────────────────┘
              │ QUIC/UDP gossip + sync, mTLS (CA-signed server/client certs)
     ┌────────┴────────┐
     ▼                 ▼
  node B (same)     node C (same)          … more nodes join via bootstrap
```

- **No leader or central database.** Full members accept writes against their own replicas. Enrollment and certificate
  renewal need an authority, but accepting a monitor change does not. Acknowledgement promises a local commit.
- **Two networks.** Corrosion replicates control-plane state over post-quantum mutual TLS. Controllers use a
  separate peer protocol for discovery, enrollment and renewal. [Orchestration](orchestration.md) describes both.

## 2. Crates and dependency rules

| Crate | Role | May depend on |
|---|---|---|
| `domain` | IDs, monitor spec, revisions (clock, head selection, compaction planner), nodes, liveness, readiness types — pure | serde, garde, uuid, jiff, sha2 |
| `application` | Use cases: `MonitorService`, `NodeService`; ports `Clock`, `IdGenerator`, `MeshViewProvider` | domain, storage (traits) |
| `storage` | Repository traits, `StorageError`, in-memory implementation, shared contract tests | domain |
| `corrosion-client` | Reusable typed HTTP client for Corrosion (no meshuptime types) | reqwest, serde, metrics |
| `storage-corrosion` | Repository implementations: static SQL, row mapping with re-validation, schema check | storage, domain, corrosion-client |
| `mesh` | Node identity, registration, heartbeats, membership view, warm-up, readiness | application, storage, domain |
| `config` | Typed configuration (defaults → TOML → `MESHUPTIME__*` env), secret files | domain |
| `observability` | Structured logs, Prometheus recorder, process/build metrics, opt-in OTLP request spans | tracing, metrics, OpenTelemetry |
| `auth` | Credential tokens (issue, parse, hash), CSRF, rate limiter, WebAuthn ceremony store and passkey relying party — no storage | domain |
| `pqtls` | The post-quantum gossip transport: policy, ML-DSA PKI, handshake probes, activation gate, wire inspection (ADR-0016) | rustls, quinn, rcgen |
| `orchestrator` | Membership controller, agent supervisor, certificates, enrollment, renewals and recovery | domain, pqtls, storage |
| `probe`, `engine`, `telemetry` | Target policy and protocol checks, bounded scheduling and health, local observation history | domain and their respective runtime/storage adapters |
| `alerting` | Notification materialization, delivery, backoff and provider adapters | application, domain, storage |
| `api` | axum routers, DTOs, Problem Details, authentication extractor, OpenAPI + Scalar | application, domain, auth |
| `public-web` | Public router, theme, feeds and page-scoped streams ([operating status pages](status-pages.md)) | application, domain, auth, observability |
| `apps/server` | The `meshuptime` binary: wiring, `serve`, `users` (operator CLI), `openapi`, `healthcheck` | everything above |
| `testkit` (dev) | Native Corrosion process harness, compose dev-cluster generator | — |

Rules (spec §5):
- `domain` and `application` never import axum, reqwest or `corrosion-client`.
- Control-plane use cases go through repository traits. The Corrosion adapter owns their SQL; local telemetry
  owns its SQLite queries.
- The admin HTTP contract belongs to `api`; the public HTML, feeds and stream belong to `public-web`.

## 3. Node topology and deployment modes

- **Mesh (primary).** The all-in-one node image supervises its local Corrosion agent. The split images are also
  available. The agent's HTTP API stays private; peers use UDP 8787 for gossip, TCP 8790 for the peer protocol
  and TCP 8791 for enrollment. See [deployment](deployment.md) and [the chart](../guide/kubernetes.md).
- **Standalone.** One `meshuptime` plus one Corrosion with no peers; gossip is bound to loopback. This is the same
  code path as mesh (ADR-0002, a user decision). Upgrading to a mesh is a configuration change plus a restart
  (`docs/architecture/deployment.md`).
- **API or worker member.** An enrolled non-full member connects privately to a full member's Corrosion API
  and does not run its own agent. Raw telemetry remains local.

## 4. Data flow: a monitor write and its replication

1. A client sends `POST /api/v1/monitors` to node A, optionally with `Idempotency-Key`.
2. `MonitorService` takes the per-key lock. If the key's operation already has a revision, it returns that revision
   as a replay. Otherwise it builds:
   - the identity row (deterministic `monitor_id` if keyed, else UUIDv7);
   - the first revision (random UUIDv7 `revision_id`, `clock_ms = now`).
3. `CorrosionStore` sends one transaction of two `INSERT … ON CONFLICT DO NOTHING` statements to A's Corrosion.
4. The 200 from Corrosion means **committed locally on A**, and A's API returns 201. A immediately reads its own write.
5. Corrosion broadcasts the change to peers, which apply the transaction atomically. A periodic sync repairs anything
   missed. B and C see the monitor *eventually*; benchmark B1 measures the delay.
6. Every node computes the effective configuration ("head") with the same deterministic function over the revisions
   it has. Nodes that hold the same revisions agree.

## 5. Control plane vs data plane

| Lives in Corrosion (replicated) | Lives locally |
|---|---|
| Monitor identity and revisions (history compacted) | Raw probe observations and timings (SQLite, with retention) |
| Node registrations and heartbeats (one row each per node) | Logs and high-cardinality telemetry |
| Probe verdicts, incidents, status-page definitions, announcements, outbox and credentials | Node private keys, TLS material, raw telemetry and derived board caches |

## 6. Operational evidence

- [Monitoring](monitoring.md), [incidents and notifications](incidents.md), [live events](events.md) and
  [status pages](status-pages.md) describe how local observations become shared operator and public views.
- [Schema rollout](schema-rollout.md) and [recovery](backup-recovery.md) describe what happens to writes during
  an upgrade or outage. [Development](../development.md) gives the commands for the native, Docker and Kubernetes tests.
- [Project status](../project-status.md) lists supported features, release artifacts and their checksums.
