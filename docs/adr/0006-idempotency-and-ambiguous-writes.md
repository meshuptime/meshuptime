# ADR-0006: Idempotency keys and ambiguous writes

- Status: Accepted (2026-12-05)

## Context

The spec addresses idempotency in three places:

- §6: a timed-out write may have succeeded; never blindly retry a non-idempotent mutation.
- §19: idempotency keys for appropriate mutations.

Corrosion compounds the problem: write-lock waits can last up to 5 minutes, and a 200 response only confirms the local
commit.

## Decision

- **Every storage write is idempotent by construction:**
  - IDs are generated before the first attempt.
  - Inserts use `INSERT … ON CONFLICT DO NOTHING`.
  - Upserts write absolute values, and the heartbeat upsert is guarded.

  The client may therefore retry ambiguous failures of *these* writes within the request deadline.
- **`Idempotency-Key`** (1–255 visible ASCII characters):
  - `op_id = sha256(len-prefixed(principal, method, route-template, key))`.
  - A keyed create's `monitor_id` is UUIDv5 over the same bytes, so every node maps the key to the same monitor.
  - Replays are detected by finding the operation's own revision (`op_id`, indexed), not the current head.
    - Same body: the replay returns the original result, with status 200 and `Idempotent-Replayed: true`.
    - Different body: 422 `idempotency-key-reused`.
  - A per-key in-process lock serializes concurrent same-key requests on one node.
  - Across nodes, a replay that arrives before replication creates an identical-content sibling revision. This is
    harmless and not reported as a conflict. Reusing a key with a *different* body across nodes cannot be detected,
    so it shows up as a conflict.
- **Exhausted retries.** When retries are exhausted on an ambiguous write, the API returns 503
  `write-outcome-unknown`, including the resource id the client should check.

## Alternatives considered

- **A replicated idempotency-records table.** Rejected: the same key written on two nodes would merge per column. It
  is no better than deterministic ids, and adds rows.
- **Random ids for keyed creates.** Rejected: cross-node retries would create duplicate monitors.

## Consequences

- Un-keyed POST retries can still duplicate. The documentation tells clients to always send a key.
- Keys never expire: they live in `op_id` for as long as the revision survives compaction. After compaction the
  monitor row's `created_op_id` still detects keyed-create replays.
