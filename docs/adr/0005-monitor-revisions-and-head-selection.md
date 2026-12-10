# ADR-0005: Monitor configuration as immutable revisions with deterministic head selection

- Status: Accepted (2026-12-05)

## Context

Spec §10 asks for:

- immutable revision records;
- a deterministic rule for which revision is in effect;
- tested concurrent updates;
- no causal ordering that relies on wall clocks alone.

## Decision

- **Revisions are immutable.** Each has a random UUIDv7 `revision_id`, a `parent_revision_id`, and a
  `clock_ms = max(now_ms, parent.clock_ms + 1)`. The clock uses checked arithmetic and is bounded by `MAX_CLOCK_MS`
  (year 3000).
  - A causal child always has a greater clock than its parent, so causality never depends on clocks agreeing.
  - Concurrent siblings are ordered by wall clock.
- **Head selection:**
  1. Take the *leaves*: revisions with no child.
  2. Keep those that pass the **frozen** checks: canonical ids, the clock range, author and op-id syntax, and
     `spec_hash == sha256(spec_json)` for every kind that carries a spec. These never change between builds, so every
     build, old or new, agrees on which rows are eligible.
  3. Order by `(clock_ms DESC, revision_id DESC)` and take the first.
- **Eligible but not usable:** whether *this* build can use a revision is decided after head selection and never
  changes it. Validation rules evolve (for example a stricter URL policy), and a rule change must not make builds
  disagree on the head or silently revert a monitor after an upgrade.
  - A revision from a newer app version (unknown `spec_version` or `kind`) is *unsupported*: served read-only, writes
    return 409.
  - A revision of a known version whose spec fails this build's parsing or validation is *unreadable*: served with its
    reason, not run, and replaceable with a PUT.
  - A row failing a frozen check is *invalid*: skipped and counted.
- **Content key** is the stored spec hash (or "tombstone"), never this build's interpretation of it, so builds agree on
  conflicts too.
- **Delete** is a tombstone revision, using the same rule. A concurrent update with a greater clock beats a delete.
- **Conflicts** are the other leaves whose content differs from the head's and whose clock is greater than the head's
  parent's clock. This bound keeps orphaned ancestors out.
- **Compaction:**
  1. Keep the newest 25 revisions on the head chain, plus anything younger than 30 days, plus all leaves.
  2. Delete the oldest suffix of the chain, in ancestor-closed batches that any node may run.
  3. Ancestors orphaned by out-of-order deletes can never win, because their clock is below every descendant's.

## Alternatives considered

- **Generation counter first** (the longest edit chain wins). Rejected: a node that made many edits during a partition
  would beat a later single edit.
- **Pure wall-clock last-writer-wins.** Rejected: it breaks causality under skew.
- **A Corrosion-merged mutable monitor row.** Rejected (ADR-0004).

## Consequences

- Reading a head costs a "leaves" query: an index on `parent_revision_id` plus a `NOT EXISTS` subquery.
- Proptests cover convergence, the causality guarantees, the review sequence, and compaction in any order.
