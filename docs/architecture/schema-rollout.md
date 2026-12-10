# Schema rollout

The Corrosion schema is declarative (`schemas/corrosion/*.sql`, ADR-0008). Every node checks it at startup and
periodically (`pragma_table_info` against `schema.rs`'s `REQUIRED`), and stays unready on a mismatch.

## What a change may do

**Allowed:**
- new tables;
- new columns, nullable or `NOT NULL DEFAULT …`;
- new or changed indexes.

**Refused by Corrosion v1.0.0:**
- unique indexes;
- `REFERENCES`;
- changes to an existing column's definition.

**Unsafe:**
- dropping a table: Corrosion keeps it silently, but a later re-add collides;
- writing a column before every node has it (upstream #620): a version touching an unknown column stays unapplied
  on nodes without it until they restart.

## Checklist for a change

1. Additive only, as above. `SCHEMA_VERSION` is bumped in the same change.
2. `cargo test -p meshuptime-storage-corrosion --test schema_lint --test sql_lint` passes (rules, manifest, SQL
   against the schema).
3. The new code reads the new columns only when present, or does not ship before the schema is everywhere.
4. Every write still fits one 8 KiB change chunk (upstream #628).

## Rolling it out

1. **Ship the schema first.** Every node gets the image or files with the new schema, and each node's agent restarts
   to load it. With orchestration, restarting the node restarts its agent.
2. **Verify.** `GET /api/v1/nodes` reports each node's `schema_version`. Wait until every node reports the new one.
3. **Then ship the writers:** the build that writes the new columns.

Mixed versions are tolerated while this happens: older nodes ignore columns they do not know and keep serving.
Monitor revisions from a newer `spec_version` are served read-only (ADR-0005).

## Versions so far

| Version | Change |
|---|---|
| 1 | Monitors, revisions, nodes, heartbeats (foundation) |
| 2 | Users, user events, credentials, passkeys, audit events (ADR-0015) |
| 3 | The mesh registry: members, certificates, revocations, CRLs, enrollments and their uses, endpoints (ADR-0017) |
| 4 | Monitoring state: probe states, heartbeat tokens and pings (ADR-0018) |
| 5 | Incidents and their events, config documents and their events, the notification outbox, delivery attempts, node notifiers (ADR-0019) |
| 6 | `probe_states` gains the streak columns `window_start_ms`, `failures`, `successes`, `errors` and `target` (ADR-0023). Shipped together with its writers, see below |
| 7 | `notification_outbox.announcement_id` (`TEXT NOT NULL DEFAULT ''`), for the notifications of announcements (`source_kind = 'announcement'`). The schema on every node before the build, see below |
| 8 | The table `credential_marks`: bootstrap credentials' revocations, and the credential a setup enrollment retires (first-run setup, ADR-0024). Shipped together with its writers, see below |

### Schema 6: writers shipped with the schema

Schema 6 breaks "ship the schema first" on purpose, and it is safe only because of who writes the new columns
(ADR-0023, "Rolling out schema 6"):

- Only one-runner rows (`round_robin`, `single`) write them. Those monitors need spec version 3, so only nodes on
  schema 6 run them or read their rows; a schema 5 node leaves those changes unapplied and shows the monitors as
  unsupported.
- Multi-runner rows are written without the new columns, so schema 5 nodes keep applying them while the upgrade
  runs. A missing row is first created, withdrawn, in a transaction of its own, because an insert carries every
  column of the row (`schema_5_node_applies_multi_runner_probe_rows_from_schema_6` in
  `crates/storage-corrosion/tests/live_cluster.rs`).
- Rows that builds before schema 6 deleted are re-inserted once when written again, which is what Corrosion #596 warns
  against; schema 6 builds never delete probe rows.

### Schema 7: the schema on every node before the build

One additive column, but the new build **writes it on every outbox row**: incident and test notifications set
`announcement_id = ''`, announcement notifications set the announcement's id. A row that touches a column a node's
Corrosion does not have yet stays unapplied on that node until it restarts with the new schema (upstream #620). So a
node on the new build, writing outbox rows while any peer is still on schema 6 or earlier, leaves those peers without
the rows (incident notifications included) until they restart: they neither see nor deliver them.

The node image bundles the schema with the binary, and the Helm chart rolls one member at a time, so a single
`helm upgrade` (or a compose image bump) rolls schema and build together. Notifications that upgraded members write
during the roll stay unapplied on members not yet upgraded until those restart (verified against the real pinned
agent in `schema_6_and_7_outbox_during_a_rolling_upgrade`, including the default-valued incident column), so
incident notifications owned by an older member wait for it to roll. The operator chooses:

- **Roll promptly.** Upgrade every member in one pass and accept that those notifications are delayed until each
  older member restarts.
- **Schema first.** Build an image with the old binary and the new schema, roll it first, then roll the new build.
  This is the order below.

Therefore, for the schema-first path:

1. **Schema 7 on every node first**, with each agent restarted, and verified (`schema_version` 7 on
   `GET /api/v1/nodes`), before **any** node runs the new build. A cluster still on schema 5 follows the same order:
   schema 7 includes schema 6's columns.
2. **Then the builds.** Until every node runs one:
   - an older build counts an announcement's outbox row as invalid (an unknown `source_kind`) and skips it. When
     such a node is the row's delivery owner, that notification waits until the node is upgraded;
   - a node on the new build whose Corrosion lacks the column is unready (the `REQUIRED` check), as with every
     schema change.
3. **Then the channels.** Channels that add `announcement` to their `events` do not parse on older builds, so add
   it once every node runs the new build.

### Schema 8: credential marks

Schema 8 adds the table `credential_marks` (`0017_credential_marks.sql`). Its columns:

- `credential_id`, the primary key;
- `revoked_at_ms`, nullable; `NULL` means live;
- `retires_credential_id`, `NOT NULL DEFAULT ''`; `''` means it retires nothing.

Credential reads `LEFT JOIN` it, and `credentials` itself is unchanged. That is on purpose. On Corrosion v1.0.0, an
insert carries every column of the new row, including defaulted ones (see schema 6). New columns on `credentials`
would have held back every sign-in, token and user that an upgraded node creates from the nodes not yet upgraded.

Like schema 6, it ships in one image with its writers. A node still on schema 7 doesn't apply a write to the new
table until the rollout restarts it (upstream #620). That also holds back the rest of the batch the write is in.
Only these batches write the table, and each is safe to hold back:

- **Revoking a bootstrap credential.** A schema 7 build doesn't know the `bootstrap` kind, so it quarantines those
  rows anyway: it never authenticates with them, lists them or deletes them.
- **Setup issuing its enrollment.** The mark names the bootstrap credential that finishing the enrollment retires. The
  same batch creates the admin, so neither reaches a schema 7 node before it restarts.
- **Finishing or deleting a setup enrollment.** The revoke, or the deletion of the enrollment's mark, travels with the
  passkey and session, or with the compaction delete.
- **An older build finishing a setup enrollment.** This can happen where Corrosion is upgraded before the app, as on
  schema 7's schema-first path. The older build reads the enrollment and finishes it, and the automatic revoke simply
  doesn't happen there. The bootstrap token stays live until someone revokes it.

Every other credential write replicates in both directions throughout the rollout: sessions, tokens, a bootstrap
credential's own row, and deletes.

A cluster still on schema 6 or earlier takes schema 7 in the same roll, so schema 7's notes apply to it as well.

No build deletes a bootstrap credential or its revocation:

- Bootstrap rows never set `expires_at_ms`, and older builds' compaction selects only by `expires_at_ms`. Schema 8's
  `EXPIRED_CREDENTIALS` also excludes the kind.
- The store rejects `DeleteCredential` for a bootstrap row, and `DELETE_CREDENTIAL` skips the kind as well. The store
  also rejects `RevokeCredential` for any other kind: those are revoked by deleting them.
- A mark row is deleted only together with its enrollment, and never once it records a revocation
  (`DELETE_CREDENTIAL_MARK`).

Deleting is out because Corrosion breaks when a deleted key is inserted again (#596), and a token file that is still
mounted would bring the token back.

The tombstone is the mark row:

- It lives apart from the credential row, so inserting the credential again can't clear it.
- `REVOKE_CREDENTIAL` only fills a `NULL`, so on one node a later revoke keeps the first timestamp.
- A revoke that reaches a node before its credential applies when the credential arrives.
- Concurrent revokes on two nodes converge on the larger timestamp (the CRDT merge, see
  `crdt_column_merge_characterization`). Either way, the credential stays revoked.

The live test `schema_7_node_and_credential_writes_from_schema_8` in `crates/storage-corrosion/tests/live_cluster.rs`
checks the mixed-version behaviour.

For a legacy upgrade, verify that every member keeps its node ID and serves an existing monitor after
restart. After enrollment, every member should report `setup_required: false` and refuse the original
bootstrap bearer. Remove the bootstrap mount and check again after a rolling restart.
