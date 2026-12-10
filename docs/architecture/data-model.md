# Data model

This document is the source of truth for `schemas/corrosion/*.sql` and for the required-columns manifest in
`crates/storage-corrosion/src/schema.rs`. The [schema rollout history](schema-rollout.md)
lists the versions. Status pages and announcements use `config_docs` and `config_doc_events`;
schema 7 added `notification_outbox.announcement_id`.

## 1. Rules every table follows

These come from Corrosion's schema rules (`corrosion-assessment.md` §7) and ADR-0004:

- An explicit, non-null `TEXT` primary key. IDs are application-generated UUIDs. There are no autoincrement ids.
- Every non-PK column is either `NOT NULL DEFAULT <literal>` or nullable.
- Column types are `TEXT`, `INTEGER` or `REAL` only. There are no BLOBs, because they round-trip as JSON byte arrays.
- Identifiers are lowercase and unquoted (#625).
- No `UNIQUE`, `REFERENCES` or `CHECK`. Uniqueness and integrity are not globally enforceable, so validation happens
  in the application.
- One `.sql` file per table, holding the table and its indexes; indexes come after their table.
- **Never change a column definition once shipped.** Corrosion rejects it. Add a new column instead.
- **One writer per row, ever.** The only exception is identity rows whose columns are merge-invariant.
- **Never re-insert a primary key after deleting it** (#596).
- No relative updates (`x = x + 1`), no `INSERT OR REPLACE`, and small transactions (well under 8 KiB of changes).
- Timestamps are `INTEGER` Unix epoch milliseconds (UTC). Booleans are `INTEGER` 0/1. JSON documents are canonical
  `TEXT`.

## 2. Tables

### `monitors` — monitor identity (file `0001_monitors.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `monitor_id` | TEXT PK | — | UUIDv7; UUIDv5 for keyed creates (`MONITOR_ID_NAMESPACE`) |
| `created_at_ms` | INTEGER | 0 | Wall clock at the creating node; informational |
| `created_by_node` | TEXT | `''` | Node id |
| `created_op_id` | TEXT | `''` | Operation id of a keyed create, else `''` |

- **Writer:** the node handling the create, using `INSERT … ON CONFLICT(monitor_id) DO NOTHING`.
- **Never deleted.**
- **Merge invariance:** a keyed create can be written on two nodes. Then `created_at_ms` and `created_by_node` merge
  to the larger value, which is harmless because nothing depends on those columns. `created_op_id` is identical on
  both.

### `monitor_revisions` — immutable configuration revisions (file `0001_monitors.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `revision_id` | TEXT PK | — | Random UUIDv7, **never written by two nodes** |
| `monitor_id` | TEXT | `''` | |
| `parent_revision_id` | TEXT | `''` | `''` for a root (create) |
| `clock_ms` | INTEGER | 0 | `max(now_ms, parent.clock_ms + 1)`; bounded `0..=32503680000000` |
| `kind` | TEXT | `''` | `create` \| `update` \| `delete`; unknown values are treated as *unsupported* |
| `spec_version` | INTEGER | 0 | `1` today; a value above this app's version makes the row read-only *unsupported* |
| `spec_json` | TEXT | `''` | Canonical JSON, ≤ 4096 bytes; `''` for delete |
| `spec_hash` | TEXT | `''` | sha256 hex of `spec_json`; `''` for delete; a mismatch makes the row *invalid* |
| `name` | TEXT | `''` | Denormalized from the spec, for listing |
| `monitor_type` | TEXT | `''` | `http` \| `tcp` \| `dns` \| `tls` \| `heartbeat` |
| `enabled` | INTEGER | 0 | 0/1 |
| `author_node_id` | TEXT | `''` | Self-asserted (see security model) |
| `author_principal` | TEXT | `''` | e.g. `bootstrap-admin` |
| `op_id` | TEXT | `''` | sha256 of the length-prefixed (principal, method, route, key), else `''` |
| `created_at_ms` | INTEGER | 0 | Wall clock at the writer |

Indexes:
- `monitor_revisions_by_monitor (monitor_id, clock_ms, revision_id)`
- `monitor_revisions_by_parent (parent_revision_id)`
- `monitor_revisions_by_op (op_id)`

- **Writer:** exactly one node per row, using `INSERT … ON CONFLICT(revision_id) DO NOTHING`. Internal retries resend
  the identical row.
- **Deletes:** only compaction deletes rows, and revision ids are never reused.

### `nodes` — node registration (file `0002_nodes.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `node_id` | TEXT PK | — | Stable application identity (persisted in the node's data dir) |
| `name`, `region`, `deployment_id`, `app_version` | TEXT | `''` | |
| `schema_version` | INTEGER | 0 | Advertised once this node's schema check passes |
| `corrosion_actor_id` | TEXT | `''` | 32 hex characters from the local Corrosion; exposes wiped DBs and clones |
| `roles_json` | TEXT | `'[]'` | e.g. `["api","worker"]` |
| `capabilities_json` | TEXT | `'[]'` | Monitor types this node can run |
| `capacity` | INTEGER | 0 | Maximum concurrent checks (used later) |
| `labels_json` | TEXT | `'{}'` | |
| `geo_lat`, `geo_lon` | REAL | NULL | Optional |
| `registered_at_ms`, `updated_at_ms` | INTEGER | 0 | |

- **Writer:** the node itself, and only the node itself.
- **Write:** an absolute upsert (`ON CONFLICT(node_id) DO UPDATE SET` every column `= excluded.…`) at startup and then
  every 12 heartbeats. A replaced node with a fresh DB therefore catches up past the old row's `col_version`s.

### `node_heartbeats` — liveness signal (file `0002_nodes.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `node_id` | TEXT PK | — | |
| `boot_id` | TEXT | `''` | New on every process start |
| `seq` | INTEGER | 0 | `max(now_ms, last + 1)` on the writer: grows across restarts and database wipes |
| `sent_at_ms` | INTEGER | 0 | Writer's wall clock (used only for skew estimates) |
| `state` | TEXT | `''` | `running` \| `stopping` |
| `ready` | INTEGER | 0 | Writer's readiness at send time |

- **Writer:** the node itself.
- **Write:** a guarded upsert, `… DO UPDATE SET … WHERE excluded.seq > node_heartbeats.seq`. `seq` never moves
  backwards, so a late in-flight write from an earlier boot is ignored.
- **Wiped database.** The node writes with a new Corrosion actor, and cr-sqlite merges the row per column with the old
  actor's values (the old `seq` keeps its higher `col_version`). Because `seq` follows the wall clock, the node's next
  heartbeat is above the merged `seq` and lands. A write the guard ignores is reported as not applied; the runtime then
  reads the stored `seq`, continues above it, and does not count that beat towards readiness (tested live:
  `wiped_node_heartbeats_keep_replicating`).
- **Never deleted.** Clearing ghost nodes needs decommissioning, which is Phase 4.

### Users and credentials (schema version 2; ADR-0015)

Every table below follows the same rules:
- every row has one writer, the node that performed the action;
- rows are inserted once and never updated;
- revocation and erasure are row deletes, and their primary keys are random, so they are never re-inserted;
- each write, including its audit event, fits one 8 KiB change chunk (measured by a live test).

#### `users` — user identity (file `0003_users.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `user_id` | TEXT PK | — | UUIDv7; with `Idempotency-Key`, UUIDv5 of the request (a retry on another node yields the same user) |
| `username` | TEXT | `''` | Scrubbed to `''` when the user is deleted; indexed (no unique index: uniqueness is checked against the local view) |
| `created_at_ms`, `created_by_node`, `created_by_principal`, `created_op_id` | | | Provenance |

#### `user_events` — role, status, profile and revocation cutoffs (file `0004_user_events.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `event_id` | TEXT PK | — | |
| `user_id` | TEXT | `''` | Indexed with `clock_ms, event_id` |
| `clock_ms` | INTEGER | 0 | `max(now, the user's latest clock + 1)` on the writer |
| `kind`, `value` | TEXT | `''` | `role`, `status`, `profile`, `sessions_revoked_before`, `credentials_revoked_before` |
| `author_node`, `author_principal`, `created_at_ms` | | | Provenance |

- **Reduction.** `UserState::reduce` folds the events per field:
  - role and profile take the latest by `(clock_ms, event_id)`;
  - `deleted` is terminal;
  - a user with no status event counts as disabled (fails closed);
  - cutoffs take the maximum.
- **Deleting a user** erases its profile events (personal data).

#### `credentials` — sessions, API tokens, enrollment links (file `0005_credentials.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `credential_id` | TEXT PK | — | The id embedded in the token (`mu{s,t,e,c}_<id>_<secret>`) |
| `user_id`, `kind`, `name` | TEXT | | `kind`: `session`, `api_token`, `enrollment`, `cluster_token`, `bootstrap`; indexed by `(user_id, kind, credential_id)`. `user_id` is `''` for a cluster token or a bootstrap token only (no owner); the id embedded is `muc_…` or `mub_…` |
| `secret_hash` | TEXT | `''` | SHA-256 of the whole token; the plaintext is never stored |
| `scopes` | TEXT | `'[]'` | API tokens only |
| `expires_at_ms` | INTEGER | NULL | Indexed for compaction; NULL never expires (API tokens only; a bootstrap row never sets it) |
| `created_at_ms`, `created_by_node`, `created_by_principal` | | | A credential created before its user's cutoff is invalid |

#### `credential_marks` — revocation and setup marks (file `0017_credential_marks.sql`, schema 8; ADR-0024)

| Column | Type | Default | Notes |
|---|---|---|---|
| `credential_id` | TEXT PK | | The credential the mark is about. Credential reads `LEFT JOIN` this table, and `credentials` itself is unchanged |
| `revoked_at_ms` | INTEGER | NULL | A bootstrap credential's revocation; NULL means live. It only goes from NULL to set, and two nodes that revoke at once converge on the larger value |
| `retires_credential_id` | TEXT | `''` | On a setup enrollment: the bootstrap credential that finishing it revokes. `''` retires nothing |

- A row that records a revocation is never deleted. It is the tombstone: inserting the same bootstrap credential again
  (a mounted token file, another node) cannot clear it. Bootstrap credential rows themselves are never deleted or
  compacted.
- A mark that only names a retired credential goes with its enrollment.
- Several nodes write these rows with different values, the second exception to ADR-0004's one-writer rule.

#### `passkeys` — WebAuthn credentials (file `0006_passkeys.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `passkey_id` | TEXT PK | — | |
| `user_id`, `credential_id` | TEXT | | Indexed both ways (sign-in looks up by WebAuthn credential id) |
| `name`, `passkey_json` | TEXT | | The public key and metadata as serialized by webauthn-rs; sign counters are not written back |

#### `audit_events` — who did what (file `0007_audit_events.sql`)

| Column | Type | Default | Notes |
|---|---|---|---|
| `event_id` | TEXT PK | — | |
| `occurred_at_ms`, `node_id`, `actor` | | | `actor` identifies the caller, e.g. `user:<id>`, `bootstrap-admin` or `cli` |
| `action_name` | TEXT | `''` | `user.created`, `token.revoked` … (named `action_name` because Corrosion upper-cases the keyword `action`) |
| `target_kind`, `target_id` | TEXT | | |
| `details` | TEXT | `'{}'` | JSON; never secrets, and no personal data once the user is deleted |
| `request_id` | TEXT | `''` | The `X-Request-Id` of the request |

- **Compaction** runs hourly on each node, idempotently, in batches. It deletes:
  - credentials that expired more than a day ago (never a bootstrap credential);
  - the credentials and passkeys of deleted users;
  - audit events past retention (90 days).

## 3. Compaction (bounded history)

`plan_compaction` (domain) runs about once per hour on every node. For each monitor it:
1. walks the head's ancestor chain;
2. keeps the newest 25 entries and anything younger than 30 days;
3. deletes the oldest remaining *suffix* of the chain, in one transaction.

Leaves are never deleted.

Because every chain's clocks strictly increase, an ancestor orphaned by out-of-order deletes still has a lower clock
than the head's parent. So it never becomes head and is never reported as a conflict. Identity rows are kept forever
(one small row per monitor ever created).

## 4. Evolution

- **Additive only:** new tables, new nullable or defaulted columns, and index changes.
- **Rollout** (detail in `schema-rollout.md`):
  1. Ship the new schema files to *every* node's Corrosion, with a rolling restart.
  2. Verify that every node advertises the new `schema_version` on `/api/v1/nodes`.
  3. Only then deploy app versions that write the new columns.
- **Readers.** Readers always name their columns (no `SELECT *`) and tolerate defaults in columns they do not yet know
  about.
