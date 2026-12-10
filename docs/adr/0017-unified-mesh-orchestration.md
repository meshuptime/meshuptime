# ADR-0017: Unified mesh orchestration

- Status: Accepted (2026-12-06). Implemented, and tested natively against real patched Corrosion processes
  (`apps/server/tests/orchestration.rs`, `crates/orchestrator/tests/managed_corrosion.rs`). The Docker Compose
  scenarios that need per-container networks (partitions, IP changes) are part of foundation M5.
- Builds on: ADR-0013 (trust), ADR-0016 (post-quantum gossip transport).
- Amends:
  - ADR-0002: a managed node runs its Corrosion agent as a child, not as a sidecar.
  - ADR-0007: the controller reads Corrosion's admin socket.
  - ADR-0013: revocation is a CRL, not only CA rotation.

## Context

Operators should see one mesh. Joining should provision and join the right Corrosion cluster without anyone
configuring database peers. Rust owns the desired state: members, credentials, addresses and policy. Corrosion keeps
SWIM membership, replication, sync and merges.

Corrosion v1.0.0 reads its configuration only at startup: bootstrap list, addresses and TLS material. Its admin
socket offers schema reload, `cluster members`, `cluster membership-states`, `cluster rejoin` and `cluster set-id`.
Before patch 0002 it had no certificate revocation at all.

## Decision

- **Every member runs a `MeshController`** (`crates/orchestrator`); there is no permanent leader. A pass runs
  every 15 s ± 20 %, and also on events (the agent exits, someone asks). Each pass:
  1. loads local state and the registry;
  2. applies revocations;
  3. runs authority duties;
  4. installs the newest revocation list the CA signed, by the number signed inside it;
  5. dials peers over mutual TLS;
  6. renews the node's certificate when due;
  7. publishes the node's endpoints;
  8. renders the desired Corrosion configuration with a bounded, diverse bootstrap list;
  9. acts through `reconcile::decide`, a pure function with tested rules. Restarts are decided against the
     configuration the running agent started with, so one that was rate-limited happens later.

  `serve` holds `mesh/serve.lock` while it runs; `init`, `join` and `authority import` refuse while it is held.
- **The meshuptime process is the agent's supervisor.**
  - The agent runs in its own process group with a clean environment, and a pidfile records the hash of the
    configuration it started with.
  - After a Rust crash the running agent is adopted, never duplicated, but only if it is ours and runs exactly the
    current configuration. The configuration carries a fingerprint of the credential files.
  - Restarts are rate-limited per cause, and crashes back off exponentially from 1 s to 5 min.
  - A started agent must answer health and pass the endpoint gate (ADR-0016) before its configuration becomes
    "last good". An adopted agent is gated too, unless it runs the configuration verified before. An agent that
    fails is stopped, the last good configuration runs again, and the new one is retried with backoff (1 s doubling
    to 5 min). "Healthy" means running the verified configuration.
  - Nothing deletes database state.
- **Restarts are minimal.**
  - Only a changed bootstrap list: the file is written, without a restart. SWIM keeps membership once joined.
  - New credentials, a new revocation list, or changed addresses: restart.
  - No members while authorized peers are reachable: after a minute, one restart with fresh bootstrap peers, then a
    `cluster rejoin`, then back off.
  - Failed inspections never restart anything.
- **Credentials.**
  - One ML-DSA-65 key per node, generated on the node, and one certificate carrying both serverAuth and clientAuth.
    Its URI SANs (`urn:meshuptime:node:<id>`, `urn:meshuptime:cluster:<id>`) are the identity; addresses are only
    SANs.
  - Certificates rotate at two thirds of their life, into numbered directories that `state.json` switches between
    atomically (saved at once; only generations below the previous one, and named by no configuration, are
    removed).
  - An authority issues a member at most two certificates per min(1 h, validity / 20): every certificate of a
    revoked member stays on revocation lists until it expires.
- **The authority is a designated role** (`authority export|import`), not a runtime leader. It accepts enrollments,
  renews certificates and issues CRLs. Without one reachable, the mesh keeps running; only enrollment and renewal
  wait.
- **Enrollment.**
  - The flow: `meshuptime node enroll` (or `POST /api/v1/mesh/enrollments`) writes a package: the cluster id, the
    CA, enrollment endpoints and a one-time token (stored as SHA-256). `meshuptime join --package` (or
    `serve --join`) enrolls the node.
  - Enrollment is the only connection without a client certificate: a server-TLS-only listener that serves one
    route.
  - A member that is not an authority relays the request to one over mutual TLS.
- **Revocation.**
  - A revocation row in the replicated registry, which is permanent, is enforced at once by the peer protocol.
  - Authorities then issue a CRL covering every certificate of revoked nodes, and keeping every serial the newest
    verified list revoked (an authority's registry may lag another's); certificates expired more than a day are
    left out. Lists are ordered by their signed cRLNumber, never by a number stored beside them. Members install
    a newer one (it must not revoke themselves) and restart their agents. Patch 0002 makes Corrosion refuse revoked
    peers in both directions.
  - Controllers also refuse identities the registry has not enrolled. Revoking a node that held the CA does not
    take the key from it: gossip still accepts certificates it signs until the trust is re-created (a CA rotation
    command does not exist yet); `node revoke` warns.
  - A revoked node stops its own agent.
- **Discovery** starts from the local cache (`data_dir/mesh/state.json`): cluster, CA, identity, verified peers,
  bootstrap hints and revocations. It never depends on a working database. Every peer is re-verified on every
  connection; hints relayed by peers are dialed before anything about them is trusted.
- **Membership kinds are kept apart:**
  - authorized members (registry minus revocations);
  - peers verified recently;
  - Corrosion's SWIM members;
  - replication peers (`full`), API replicas (`api`) and workers (`worker`).

  `api` and `worker` members never run an agent, so never join Corrosion or bootstrap lists: their application
  uses a full member's Corrosion API (`[corrosion] api_url`, on a private network). Roles come from the registry
  when it is readable, never from what a peer claims.

## Alternatives considered

| Decision | Alternatives | Why this one |
|---|---|---|
| Supervisor | systemd or Docker restarting a sidecar | Only the process that owns the desired state can apply, verify and roll back without host privileges. |
| Revocation in Corrosion | rotate the CA per revocation; short-lived certificates only | A CRL is immediate after one restart, standard X.509, and a small upstreamable patch. The others leave windows of hours to days. |
| Peer transport | QUIC, gRPC | HTTP/1.1 over rustls reuses the stack and policy, and one connection per call re-verifies the peer each time. |
| Bootstrap changes | restart on every change; a local DNS responder | Restarting only when isolated avoids churn. Corrosion re-resolves DNS bootstrap entries, a possible later refinement. |
| Replication engine | drop Corrosion for plain SQLite plus our own per-origin replication; vendor cr-sqlite | The user chose to keep Corrosion for now (2026-12-06). Vendoring cr-sqlite keeps the dependency and still needs a sync layer. |

## Consequences

- A credential rotation or revocation restarts each member's agent once, staggered by jittered passes.
- Enrollment is strictly single-use per authority. Two authorities could each accept the same package once inside
  the replication window (as with user enrollment links). A joiner that lost its answer gets the same certificate
  again, not a second one: within the same `join` run, when the retry reaches the authority that consumed the token
  directly, within 15 minutes, until that authority restarts. See "Failure behaviour" in
  `docs/architecture/orchestration.md`.
- An expired certificate isolates its node until it re-enrolls with a package bound to its node id
  (`node enroll --node-id`, then `join`).
- Listeners keep per-address connection limits and serve one request per connection, so one host cannot hold
  every slot and every request is authorized against current revocations.
- Corrosion v1.0.0 limitations that remain:
  - no live reload of peers or TLS (restarts);
  - an address change still means a restart with new certificates;
  - an upstream issue (#569) where an address change can freeze the ring, which the distributed tests watch for.
