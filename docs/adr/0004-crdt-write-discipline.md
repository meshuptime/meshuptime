# ADR-0004: CRDT write discipline — every replicated row has exactly one writer

- Status: Accepted (2026-12-05)

## Context

Corrosion merges conflicting writes **per column**: highest `col_version` (number of updates), then larger value, then
site id (`corrosion-assessment.md` §8). This is not "last writer wins". Two nodes writing the same primary key with
different column values produce a merged row that neither node wrote. Several upstream bugs (§12 of the assessment)
make some write patterns unsafe as well.

### Counterexample that motivated the rule

An earlier draft gave revisions deterministic ids, so retries would be idempotent across nodes:
`revision_id = uuidv5(key)`.

1. Node A writes revision R1 with clock 1000.
2. A writes child R2 (parent R1) with clock 1005.
3. A client retries the R1 request on node C before R1 has replicated. C writes **the same** `revision_id` R1, now with
   clock 2000.
4. After the merge, every node's R1 has `clock_ms = 2000`, because the larger value wins.
5. R1 now outranks its own child R2, and the edit R2 is silently undone with no conflict reported.

A per-column merge can break **cross-row** invariants even when each merged row looks valid on its own.

## Decision

1. **One writer per row, ever.**
   - Revisions get random ids and are written once by one node.
   - Node and heartbeat rows are written only by the node they describe.
   - cr-sqlite merges per *actor* (site id), not per node: a node whose database was wiped writes as a new actor, and
     its rows merge per column with its old actor's values. Rows a node rewrites must therefore stay correct under
     that merge: registrations are rewritten in full every 12 heartbeats, and the heartbeat `seq` follows the wall
     clock so the guard keeps accepting new heartbeats (data-model.md).
   - Exception one: identity rows (`monitors`), and only because every column there is merge-invariant:
     identical or ignored.
   - Exception two (ADR-0024): a user-defined bootstrap credential, which every node that has the token file inserts
     with byte-identical values, and its revocation mark in `credential_marks`, which any administrator node may write
     and which only ever goes from `NULL` to set.
2. **No PK reuse after DELETE** (#596). Compaction deletes revisions whose ids are never regenerated. Identity and node
   rows are never deleted.
3. **No relative updates** (`x = x + 1`) and **no `INSERT OR REPLACE`/`REPLACE`**, which is delete-then-insert.
4. **Absolute upserts only**, and guarded where a stale in-flight write could regress a row (heartbeats).
5. **Small transactions** (#628): every API write stays well under 8 KiB of changes.
6. **Static, reviewed SQL only** (#624, #543). It is enforced by the client guard and the SQL lint tests.

## Alternatives considered

- **Materialized "head" columns updated by any node.** Rejected: the merge picks by update count, not correctness, and
  can oscillate.
- **Deterministic revision ids.** Rejected: see the counterexample.

## Consequences

- Reads must pick a head among revisions in application code (ADR-0005), which costs some extra work per read.
- Cross-node retries can create duplicate *rows* with identical content. They're harmless and suppressed from conflict
  reporting.
