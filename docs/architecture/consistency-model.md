# Consistency model

Spec §10 requires the consistency guarantees of every important operation to be stated explicitly. This page does
that. It builds on Corrosion's semantics, described in `corrosion-assessment.md` §8:

- eventual consistency;
- multi-writer;
- per-column CRDT merge;
- atomic apply of each transaction.

## 1. Vocabulary

- **Local commit.** Corrosion on the node that received the request committed the transaction. This is all an API
  success response promises.
- **Visible on node X.** X's Corrosion has applied the change. There is no upper bound: replication is asynchronous
  and partitions can last arbitrarily long. B1 measures typical delays.
- **Converged.** All nodes hold the same set of rows, so every deterministic function of those rows (for example the
  monitor head) returns the same value on every node.

## 2. Per-operation guarantees

| Operation | Same node | Other nodes | During a partition | Retry safety | Concurrent conflicting writes |
|---|---|---|---|---|---|
| `POST /monitors` | Read-your-writes after 201 | Eventually visible; may 404 until then | Accepted on every side; converges after heal | With `Idempotency-Key`: same key + same body → same monitor everywhere. Without a key: a retry may create a second monitor (the 503 `write-outcome-unknown` response carries the id to check) | Same key + different body on two nodes → two root revisions under one monitor; the head is chosen by the rule below and the other is reported as a conflict |
| `PUT /monitors/{id}` | Read-your-writes; `If-Match` checked against the local head under a per-monitor lock (linearizable per node, not across nodes) | Eventually visible | Accepted on every side | Same key + same body → the replay returns the original revision | Siblings converge to the head by the rule below; losers listed in `conflicts` |
| `DELETE /monitors/{id}` | Read-your-writes (the head becomes a tombstone) | Eventually | Accepted | Idempotent per key | A concurrent update with a greater clock wins over the delete (the uniform rule; documented) |
| `GET /monitors[/{id}]`, `/revisions` | Reflects every local commit | — | Serves the local replica (possibly stale) | — | Shows the deterministic head for the local view |
| Node registration / heartbeat (internal) | — | Eventually | Each side keeps writing its own rows | Idempotent (absolute values; guarded) | Impossible by design: one writer per row |
| `GET /nodes`, `/mesh` | Liveness as observed *by this node* | Each node has its own view | A partitioned peer shows `suspect`/`down`; a local storage failure shows `isolated` | — | — |
| `/readyz` | Depends only on local reads, local writes, schema and warm-up | — | **Partition alone never makes a node unready** | — | — |

Cursor pagination walks the *current local view* in `monitor_id` order. It is not a replication or change feed: rows
that arrive behind a cursor are not returned on later pages.

## 3. The monitor revision head rule

Each monitor's configuration is a set of **immutable revisions**. Each revision is written once by exactly one node,
and holds:
- a random UUIDv7 `revision_id`;
- `parent_revision_id`, the head the writer saw;
- `clock_ms = max(now_ms, parent.clock_ms + 1)`.

**The head** is computed as follows:
1. Take the *leaves*: revisions that no other revision names as its parent.
2. Drop invalid rows. Validation is deterministic and never depends on local time.
3. Order the rest by `(clock_ms DESC, revision_id DESC)`. The first is the head.

**Conflicts** are the other valid leaves whose content (spec hash or tombstone) differs from the head's and whose
clock is greater than the clock of the head's parent.

Properties (tested with proptests in `crates/domain/tests/revision_convergence.rs`):

1. **Convergence.** Nodes holding the same revisions compute the same head.
2. **Causality beats clocks.** A revision written after seeing another always has a greater clock than it, even under
   clock skew, so a causal descendant never loses to its ancestor.
3. **Concurrent edits resolve by wall-clock time.** Among siblings the greater clock wins, then the greater revision
   id. With skewed clocks, the node whose clock runs ahead wins *concurrent* edits (documented trade-off).
4. **No merged rows.** Two writers never write the same `revision_id`, so the per-column merge never mixes two
   revisions into one.

### Worked example 1: a partition edit

Monitor X has head R0 (clock 1000). A partition splits A from C.

- A updates X: R1 (parent R0, clock 2000).
- 50 ms later C updates X: R2 (parent R0, clock 2050).

After the heal both are leaves. **R2 wins** (2050 > 2000). R1 is listed in `conflicts`.

### Worked example 2: the review sequence (create, edit, keyed retry)

1. On A, `POST` with key K creates monitor M (deterministic id) and root R1 (clock 1000).
2. On A, an edit creates R2 (parent R1, clock 1005).
3. Before R1 reaches C, the client retries the same `POST` with key K on C. C sees no operation K locally, so it
   writes root R1' (a *new* random id, the same spec, clock 2000) under the same M.

After full replication the leaves are R2 and R1'. R1 is not a leaf because R2 descends from it.

The head is R1' (2000 > 1005). It carries the same content as R1, so R2's edit is superseded by a concurrent replay of
the create — the same outcome as any concurrent edit. R2 appears in `conflicts` because its content differs.

The important property is what does *not* happen: R1 never regains the head through a merged clock. In the rejected
design (deterministic revision ids), C's replay would have merged its clock 2000 *into R1 itself*, making the
ancestor R1 beat its child R2 with no conflict reported.

## 4. Liveness and readiness

- **Liveness is a local judgement.**
  - Node X marks peer P `alive` when X has *seen* P's heartbeat change within 3 intervals (15 s by default), `suspect`
    up to 6 intervals, and `down` after that.
  - `unknown` turns into `down` once that threshold has passed since X started watching P.
  - P is `left` after X sees P's final `stopping` heartbeat.
- **Liveness is measured on X's monotonic clock**, so clock skew does not affect it.
- **While X's own storage reads fail, aging pauses** and X reports itself `isolated`, so a local fault never turns
  into "every peer is down".
- **Readiness** = local reads OK ∧ a heartbeat write committed within 3 intervals ∧ schema compatible ∧ warm-up done.
- **Warm-up** applies only when a mesh-mode node starts with a fresh local database (detected from its Corrosion actor
  id). The node waits for at least one fresh peer heartbeat, gaps reaching 0 when reported, and stable row counts —
  or a 120 s timeout, after which it is ready but flagged `sync: unverified`.

## 5. Users, sessions and tokens (ADR-0015)

| Operation | Guarantee |
|---|---|
| Create a user, register a passkey, create a token | Durable locally when acknowledged; visible on other nodes after replication |
| Revoke a token or passkey, logout, sign out everywhere, disable, delete, demote | Immediate on the node that did it. Elsewhere after replication, normally under a second; a partitioned node honours the old state until it heals |
| Enrollment link single use | Per node: two nodes inside the replication window may both accept it, registering two passkeys for the same user |
| Sign-in (WebAuthn ceremony) | Bound to the node that started it; behind a load balancer the start and finish need affinity |
| Concurrent role, status or profile edits | Deterministic by event clock; delete is terminal and wins. A profile edit replaces the whole profile: on one node, a PATCH of one field keeps the other, but concurrent edits of different profile fields on two nodes keep only the later one |
| Last-admin guard and per-user limits | Best effort over the local view |
| Rate limits | Per node; there is no mesh-wide counter |

## 6. What we do not provide

The following are not provided, by design (spec §10):
- global uniqueness of monitor names;
- exactly-once writes without an idempotency key;
- cross-node linearizable `If-Match`;
- distributed locks;
- leader election;
- a durable change feed.
