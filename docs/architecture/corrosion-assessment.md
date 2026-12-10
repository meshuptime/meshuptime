# Corrosion capability and limitation assessment

Spec §3 and §31 deliverable 2. Every Corrosion-specific decision in meshuptime is checked against this document.

- **Pinned version:** Corrosion **v1.0.0** (tag `v1.0.0`, commit `11edb1e2ff7d9a947fdf50671ef28854b7305ee0`, released 2026-05-14).
- **Citation format:** `path:line@v1.0.0`, where the path is relative to <https://github.com/superfly/corrosion/tree/v1.0.0>. "Doc" means the mdBook sources under `doc/` at that tag.
- **Sources:** facts were gathered on 2026-12-05 by reading the tag's source and docs. Behaviour we observed against the real binary is listed separately under "Characterized behaviour".

## 1. Summary

Corrosion is a gossip-replicated SQLite: cr-sqlite CRDTs travel over QUIC, cluster membership uses SWIM, and clients use an HTTP API that takes SQL. It is **eventually consistent, multi-writer, and not a consensus system**.

For meshuptime this means:

1. **Merges are per column, and not by time.** For each column, the highest `col_version` (the number of local updates) wins, then the larger value, then the larger site_id. Mutable rows written by several nodes can therefore merge column by column into states no writer produced. → Every replicated row has exactly one writer (ADR-0004), and monitor configuration is stored as immutable revisions (ADR-0005).
2. **A write is acknowledged after the local commit, and nothing upstream bounds how long a write can wait.** Waiting for the write lock can take up to 5 minutes before Corrosion returns a 500. → Every write gets a client-side deadline. A timed-out write has an *unknown* outcome, so every write we issue is idempotent by construction.
3. **The schema is declarative, additive-only, and not enforced at startup.** The agent starts and serves even if the schema fails to apply. → The app checks the schema itself and is not ready while it is incompatible.
4. **Several open v1.0.0 bugs constrain how we write** (§12): never re-insert a primary key after deleting it; never send transaction-control statements; keep transactions small; roll a schema out to every node before anything writes to it.

## 2. Version and binaries

- **Release assets.** v1.0.0 is the only stable release; main was 72+ commits ahead on 2026-12-05. It ships three tarballs, each containing only a `corrosion` binary:

  | Asset | SHA-256 (verified by `cargo xtask corrosion fetch`) |
  |---|---|
  | `corrosion-x86_64-unknown-linux-gnu.tar.gz` | `3504d7d1b4b53737457fc40f2353a400cf4df0c1217ec318924d7ee310876194` |
  | `corrosion-aarch64-unknown-linux-gnu.tar.gz` | `b00b5c6996dee89c36e51e1d4196602bb7e12bbb25abc9b68390e062bdd13be3` |
  | `corrosion-aarch64-apple-darwin.tar.gz` | `de7ae37dcdec196d3b77ca9fa1fe7f542ad558ee8bdc48ef3f5ce5dddd689c47` |

  These match GitHub's own per-asset digests. Upstream publishes no checksum files, so we pin our own (`xtask/src/corrosion.rs`).
- **How they're built.** Release builds come from `.github/workflows/release.yml:25-57@v1.0.0` (taiki-e/upload-rust-binary-action) with toolchain 1.89. `[profile.release] debug = 1` (`Cargo.toml:100-102@v1.0.0`) means the Linux binaries are about 272 MB unstripped. **We strip them in our image.**
- **glibc.** The Linux binaries reference symbols up to **GLIBC_2.39**. Debian 12 (bookworm, glibc 2.36) cannot run them, so our image uses Debian 13 (trixie).
- **Version string.** The binary reports **`0.2.0-beta.0`** (`crates/corrosion/Cargo.toml:3@v1.0.0`, `crates/corrosion/src/main.rs:41@v1.0.0`). We pin by checksum and never by version string.
- **cr-sqlite extraction.** cr-sqlite is embedded with `include_bytes!` and written to a temp directory before loading (`crates/corro-types/src/sqlite.rs:251-266@v1.0.0`). **The temp dir must be writable and must allow exec.**
- **Client crates.** `corro-client` and `corro-api-types` are published only as `0.x-alpha`, and `corro-client` has these flaws:
  - It never sends `Authorization` (`crates/corro-client/src/lib.rs:24-49@v1.0.0`).
  - It has no request timeouts or retries.
  - It does not reconnect when a stream ends cleanly (`crates/corro-client/src/sub.rs:240@v1.0.0`, which contradicts its doc comment at `sub.rs:84-89`).
  - It drops the last byte of an NDJSON line that has no trailing newline (open issue #591).

  We write our own client (spec §6, ADR-0001).

## 3. HTTP API

The router is built in `crates/corro-agent/src/agent/util.rs:192-305@v1.0.0` (`setup_http_api_handler`, called from `run_root.rs:118`).

### 3.1 Routes and layers

| Method | Path | Concurrency limit |
|---|---|---|
| POST | `/v1/transactions` | 128 |
| POST | `/v1/queries` | 128 |
| POST | `/v1/subscriptions` | 128 |
| GET | `/v1/subscriptions/{id}` | 128 |
| POST | `/v1/updates/{table}` | 128 |
| POST | `/v1/table_stats` | 4 |
| GET | `/v1/health` | 4 |

- **No schema or migrations endpoint.** `/v1/migrations` exists only in a stale doc comment (`crates/corro-api-types/src/lib.rs:245@v1.0.0`).
- **Load shedding.** Every route has a load-shed layer and a concurrency limit. When saturated it answers **`503 "max concurrency limit reached"` immediately, so the request was not executed and is safe to retry.**
- **Other layers.** There is no body-size limit (`DefaultBodyLimit::disable()`), and no timeout, compression or CORS layer.
- **Protocol.** Connections are plain TCP: HTTP/1.1, plus h2c via `serve_connection_with_upgrades` (`util.rs:331,348-350@v1.0.0`). **There is no TLS on the API.**

### 3.2 Authentication

- **Bearer token.** `api.authz.bearer-token`, also accepted as `authz.bearer` (`crates/corro-types/src/config.rs:171-182,203-208@v1.0.0`). It is enforced on **all** routes, including `/v1/health` (`util.rs:75,372-411@v1.0.0`).
- **Failure responses:**
  - A malformed `Authorization` header gets **400** `invalid HTTP header (authorization)`.
  - An `x-corrosion-requested-endpoint-name` header that differs from `api.endpoint_name` gets **421**.
  - A missing or wrong token gets **401**, with an empty body and no `WWW-Authenticate` header.
- **Comparison.** The token is compared with plain `==`, which is not constant-time. **The API must stay on loopback or a private network.**

### 3.3 Statements and parameters

- **Statement forms** (`crates/corro-api-types/src/lib.rs:214-226@v1.0.0`, an untagged enum): `"sql"`, `["sql",[params]]`, `["sql",{":name":v}]`, and `{"query":…,"params"?:…,"named_params"?:…}`. Exactly one SQL statement per string; rusqlite rejects more.
- **meshuptime always sends `{"query","params"}` with positional parameters.** Named parameters are silently skipped in subscriptions when unknown (`crates/corro-agent/src/api/public/pubsub.rs:264-268@v1.0.0`).
- **Parameter types** (`lib.rs:417-430,480-492,506-520@v1.0.0`):
  - `null` binds NULL; `true`/`false` bind 1/0; i64 binds INTEGER; f64 binds REAL; a string binds TEXT.
  - **A JSON array of integers 0–255 binds a BLOB.**
  - JSON objects are meant to bind as text, but `RawValue` inside an untagged enum probably fails to deserialize.

  → meshuptime sends no BLOBs and no arrays, and serializes JSON documents to text itself.
- **Result values.** Integers, reals (always written with `.0` or an exponent), text, and blobs as arrays of byte numbers. Non-finite reals come back as `null`.

### 3.4 `POST /v1/transactions`

Handler: `crates/corro-agent/src/api/public/mod.rs:51-264@v1.0.0`.

- **Request:** a JSON array of statements, executed in **one** SQLite `immediate_transaction` on the single write connection.
- **Responses:**
  - **200:** `{"results":[{"rows_affected":n,"time":t}],"time":t,"version":v|null,"actor_id":"<32 hex>"}` (`lib.rs:245-268@v1.0.0`).
    - `version` is this node's crsql db_version for the commit, and is `null` when nothing replicated changed (`crates/corro-types/src/change.rs:197,229-230@v1.0.0`).
  - **400:** for an empty array.
  - **500:** for **any** failure — a statement error, a failed commit, or a failure to get the write connection. The body holds a single `{"error":"rusqlite: … (actor_id: …, version: …)"}` (`crates/corro-types/src/agent.rs:508@v1.0.0`), and **the whole transaction is rolled back**.
- **Timing:**
  - The response is sent **after the local commit**; broadcast to peers is spawned asynchronously (`mod.rs:137-139@v1.0.0`).
  - `?timeout=<secs>` interrupts each individual SQL call only (`crates/sqlite-pool/src/lib.rs:135-156,284-287@v1.0.0`).
  - **Getting the write connection can wait up to 5 minutes per stage** (`agent.rs:699-727@v1.0.0`).
- **No statement filtering and no authorizer:**
  - `RETURNING` fails.
  - A SELECT that returns rows fails the whole transaction with `Execute returned results`.
  - DDL is accepted, commits locally, and is **never replicated**.
  - `INSERT OR REPLACE` and `ON CONFLICT DO UPDATE` are allowed.

### 3.5 `POST /v1/queries`

Handler: `mod.rs:274-527@v1.0.0`. Events: `lib.rs:36-59@v1.0.0`.

- **Stream format:** NDJSON lines `{"columns":[…]}`, `{"row":[n,[…]]}`, `{"eoq":{"time":t}}`, and `{"error":"…"}`.
  - The row number is a counter starting at 1, not the SQLite rowid.
  - `eoq.time` is meaningless (`mod.rs:347-350@v1.0.0`).
- **Read-only:** enforced with `prepped.readonly()`; a write is rejected with **400** `statement is not readonly` (`mod.rs:322-330@v1.0.0`).
- **Errors:**
  - Before streaming starts: 400 for prepare errors and 500 for connection or binding errors, with a JSON body.
  - After a 200: an `{"error"}` line, then end of stream.
- **Timeout:** `?timeout=<secs>`, default 60, applies to each row fetch (`mod.rs:299-302@v1.0.0`).
- No `corro-query-id` header is set here, despite the doc comment at `lib.rs:22-24`.

### 3.6 Subscriptions

`crates/corro-agent/src/api/public/pubsub.rs` and `crates/corro-types/src/pubsub.rs@v1.0.0`.

- **Endpoints.** `POST /v1/subscriptions` (body: one statement) and `GET /v1/subscriptions/{id}`.
  - Query params are only `from=<change_id>` and `skip_rows=true|false` (`pubsub.rs:30-36`).
  - Headers: `corro-query-id` and `corro-query-hash` (`pubsub.rs:109-114,736-741`).
- **Events:**
  - The initial snapshot is `columns`, then `row`s, then `eoq{change_id}`.
  - Each change is `{"change":["insert"|"update"|"delete", rowid, [cells], change_id]}`. The doc example at `doc/api/subscriptions.md:146-147` has the wrong order.
  - Change ids are contiguous per subscription.
- **Resume.** `GET …?from=N` resumes after change N. Only about the last 500 changes are kept, pruned every 300 s (`crates/corro-types/src/pubsub.rs:927-938,1202`). Resuming further back gives `subscription already deleted older changes, min change id: N` (`:486-494`).
  - A subscription with no listeners is removed after **10 minutes** (`pubsub.rs:134`).
  - After a restart, a subscription is restored only if it shut down gracefully (`crates/corro-types/src/pubsub.rs:956-958,1346`; `crates/corro-agent/src/agent/setup.rs:224-277`).
- **⚠ A lagging client's stream simply ends, with no error event** (`pubsub.rs:759-762`). Clients must treat a clean end of stream as "resume".
- **Deduplication** is by the exact SQL text after parameters are inlined (`crates/corro-types/src/pubsub.rs:58-62,125-132`).
- **SQL shape restrictions:**
  - Accepted but wrong after changes: aggregates, LIMIT, and top-level ORDER BY.
  - Panics the handler: a JOIN to a table that isn't in Corrosion's schema (`crates/corro-types/src/pubsub.rs:748-750`).

  Known gaps are also tracked in issues #183 (dropped events), #537 and #539 (missed changes), and #625 (quoted or differently cased columns).

### 3.7 `POST /v1/updates/{table}`

- **Events:** primary-key notifications only — `{"notify":["update"|"delete",[pk…]]}`. Inserts are reported as `update` (`crates/corro-types/src/updates.rs:289-297@v1.0.0`).
- **No resync:** there is no snapshot, no change id, and no resume.
- **Delivery:** events are batched for up to 600 ms or 1000 rows.
- **Lag:** a lagging client is cut off silently (`crates/corro-agent/src/api/public/update.rs:212-215@v1.0.0`).
- **Not used in this milestone.**

### 3.8 `GET /v1/health`

`lib.rs:283-307@v1.0.0` and `mod.rs:529-602@v1.0.0`.

- **Parameters:** `gaps`, `p99_lag`, `max_queue`, `queue_size`, `failure_status` (default 503).
- **Body:** `{"response":{"gaps","members","p99_lag","queue_size"}}` or `{"error":"…"}`.
- **⚠ It returns the failure status with `{"error":"no p99 lag information available"}` whenever no remote change arrived in the last ~120 s** (`util.rs:1150-1155`; `setup.rs:171`). That covers any single-node or idle cluster.
- **meshuptime therefore calls it with `?failure_status=200`, treats it as a replication signal only, and never uses it for readiness.**

## 4. Configuration

- **Loading** (`crates/corro-types/src/config.rs:376-386@v1.0.0`).
  - The TOML file is read, **then environment variables override it, with no prefix and a `__` separator.** Keys are lowercased and values stay strings; this is config crate 0.13.4.
  - So `DB__PATH` overrides `db.path`, and a stray `LOG`, `DB` or `API` variable collides with a whole section.
  - **We always start Corrosion with a clean environment.**
- **Sections we use** (`config.rs:84-601@v1.0.0`):
  - `[db]`: `path`, `schema_paths`, `subscriptions_path`, and `cache_size_kib` (default `-1048576`, a 1 GiB page-cache ceiling; the docs warn below about 100 MiB).
  - `[gossip]`: `addr`, `external_addr`, `client_addr` (default `[::]:0`), `bootstrap`, `tls`, `plaintext`, `max_mtu`, `idle_timeout_secs`, `disable_gso`, `member_id`.
  - `[api]`: `addr` (one value or a list), `authz.bearer-token`, `endpoint_name`, `pg`.
  - `[admin]`: `path`.
  - `[telemetry]`: `prometheus.addr` and `open-telemetry`. These keys are kebab-case: the value is `"from-env"`, not the documented `"from_env"`.
  - `[log]`: `format` (`plaintext|json`) and `colors`.
  - `[perf]`: includes `wal_threshold_mb = 5120` and sync backoff 1–15 s.
  - `[reaper]`.
- **The admin socket is mandatory.** `admin.path` defaults to `/var/run/corrosion/admin.sock` (`config.rs:347-349@v1.0.0`). If the agent cannot create or bind it, it shuts down; observed in §11. **meshuptime always sets `admin.path`.**

## 5. Peer transport and security

- **Gossip.** Gossip runs over **QUIC/UDP** on `gossip.addr`, and peers are **dialed by IP** (`crates/corro-agent/src/transport.rs:307-309@v1.0.0`).
- **Server certificates:**
  - The dialed IP must appear as an **iPAddress SAN** on the peer's server certificate.
  - The address a node advertises is `external_addr`, falling back to `gossip.addr` (`crates/corro-types/src/agent.rs:161-167@v1.0.0`). A wildcard bind therefore needs `external_addr`.
- **`insecure`.** It only applies when `ca_file` is absent, and then skips *all* server verification. Without TLS you must set `plaintext = true`, or the agent does not start (`crates/corro-agent/src/api/peer/mod.rs:155-158,237-265,316-370@v1.0.0`).
- **mTLS** (`peer/mod.rs:180-204,267-288@v1.0.0`):
  - `[gossip.tls.client]` makes client certificates **mandatory** (rustls `WebPkiClientVerifier` without `allow_unauthenticated`), and requires `ca_file`. One CA signs both server and client certs.
  - Without `[gossip.tls.client]`, any peer may connect.
  - Certificates are read once at startup. **There is no CRL, so revocation means rotating the CA.**
- **`corrosion tls`** (`crates/corro-types/src/tls.rs:17-101@v1.0.0`):
  - The CA is P-384 and valid 5 years.
  - Server certificates are P-384, CN `r.u.local`, with **exactly one IP SAN**, valid 365 days.
  - Client certificates have an empty DN, no SAN, and are valid 365 days.
  - Files are written to the current directory.
- **Cluster identity is not authentication** (`crates/corro-types/src/actor.rs:261,315@v1.0.0`):
  - `gossip.member_id` (config) isolates *membership* (`crates/corro-types/src/members.rs:96-109`).
  - `cluster_id` (stored in `__corro_state`, default 0) isolates *data* (`crates/corro-agent/src/agent/uni.rs:75-77`; `peer/mod.rs:1436-1447`). It **resets to 0 when the database is wiped** (`setup.rs:123-132`).

## 6. Membership, admin and metrics

- **Membership.** SWIM via foca.
  - `__corro_members` (`crates/corro-types/src/agent.rs:360-369@v1.0.0`) stores member state. It is readable through `/v1/queries` only because nothing blocks it — it is **not a documented API, and we don't use it.**
  - The only documented ways to list members are the CLI (`corrosion cluster members`) and the `members` count in `/v1/health`.
- **Admin socket.** Length-delimited JSON over a Unix socket, with no authentication beyond file permissions (`crates/corro-admin/src/lib.rs:60,106-214@v1.0.0`). Used only by operators.
- **Prometheus metrics** (`doc/telemetry/prometheus.md@v1.0.0`) include `corro_gossip_members`, `corro_gossip_cluster_size`, `corro_sync_*`, `corro_db_table_rows_total`, `corro_db_table_checksum`, and `corro_build_info`. Operators scrape them directly from `telemetry.prometheus.addr`, which must stay private.

## 7. Schema

- **Where it comes from.** Schema is read from `db.schema_paths` at startup (`crates/corro-agent/src/agent/run_root.rs:111-114@v1.0.0`) and on `corrosion reload`, which re-reads the files but not the config (`crates/corro-admin/src/lib.rs:220-228`).
- **How it is applied:**
  - Directories are read non-recursively, `*.sql` only, sorted by path (`crates/corro-utils/src/lib.rs:8-80`).
  - Tables missing from the files are **kept** (`util.rs:1440-1447`).
  - The whole apply is one transaction (`util.rs:1453-1477`).
- **Accepted statements:** only `CREATE TABLE` and `CREATE INDEX`. An index must come after its table: in the same file, or in a file that sorts later (`crates/corro-types/src/schema.rs:674-745`).
- **Rejected:**
  - unique indexes;
  - NOT NULL columns without a DEFAULT;
  - column `REFERENCES`;
  - expressions in the primary key;
  - **any change to an existing column definition**, including its type, default or constraints;
  - dropping a column;
  - adding a primary-key column.

  (`schema.rs:113-203,287-672`.) cr-sqlite additionally rejects nullable primary keys, inline `UNIQUE`, and `AUTOINCREMENT`.
- **⚠ The agent starts even when the schema fails to apply**; it only logs `could not execute schema` (`run_root.rs:112-114@v1.0.0`). **The application must verify the schema itself.**

## 8. Replication semantics

- **CRDT merge** (`doc/crdts.md@v1.0.0`): per column, highest `col_version` → larger value → site_id. Row existence follows a causal length.
- **Atomic remote apply.** A local transaction gets one `db_version`. It is broadcast in chunks of about **8 KiB** (`crates/corro-types/src/change.rs:182`; `crates/corro-types/src/broadcast.rs:684`) and applied **atomically** on each receiver:
  - Complete messages apply inside a savepoint.
  - Partial chunks are buffered and applied in one transaction once complete (`util.rs:1160-1172,1241-1256,1288-1292`; `766-861`).
- **Sync.** A periodic loop backs off from 1 s to 15 s with jitter and contacts 3–10 peers per round (`util.rs:419-465`; `crates/backoff/src/lib.rs:87-125`; `handlers.rs:1115-1147`).
  - Peers exchange heads and needs per actor (`crates/corro-types/src/sync.rs:79-87,127-245`).
  - Versions that have since been overwritten arrive as `Empty`.
  - **No time- or size-based truncation was found**, so a long-partitioned node can still catch up. The exception is the optional reaper (`reaper.rs:139-147`).
- **SWIM re-announce.** After a partition, re-announce backs off from 5 s to 120 s for 10 attempts, then repeats every 300 s (`handlers.rs:231-233,274`; `crates/corro-agent/src/agent/mod.rs:34`; `bootstrap.rs:10-52`). **Convergence after a heal can take minutes.**
- **Wiped database.** It gets a new site id, so a new actor, and fetches everything (`setup.rs:75-84`; `sync.rs:226-241`). `cluster_id` resets to 0.

## 9. Mixed schema versions

When node A writes to a column or table that node B lacks:

- **Whole version rolled back.** B's apply fails with an ordinary SQLite error, and the **whole version** is rolled back, including rows B could apply (`util.rs:701-743,1032-1057`; cr-sqlite `changes_vtab_write.rs:480-488`, `tableinfo.rs:94-101`).
- **Stalled re-delivery.** The version is not booked, so it is re-requested, but **an in-memory "seen" cache suppresses re-delivery** until the cache passes `processing_queue_len` (20000) or the agent restarts (`handlers.rs:996-1012,1064-1071,974-977`). This is issue #620; the fix, PR #619, was unmerged on 2026-12-05.
- **Chunked versions** are retried every 60 s, one per tick (`util.rs:479,556-576`).
- **Nothing is permanently lost**, but recovery can stall until restart. → **Roll the schema out to all nodes, restart them, and only then deploy writers** (§12; `docs/architecture/schema-rollout.md`).

## 10. Operations

- **Backup and restore.**
  - `corrosion backup <path>` runs `VACUUM INTO` and strips node identity (`crsql_site_id`, `__corro_members`, `__corro_subs`).
  - `corrosion restore <path>` refuses to run while the agent answers on the admin socket.
  - Upstream's reseed procedure (`doc/reseeding.md@v1.0.0`) bumps `cluster_id` and restores every node.
  - **A raw copy of a volume duplicates the actor id and must never be used.**
- **Temp directory.** `/tmp` (TMPDIR) must be writable and must allow exec, for cr-sqlite.
- **Resource defaults to benchmark, not blindly cut:** `db.cache_size_kib` (1 GiB ceiling), `perf.wal_threshold_mb` (5 GiB), and the channel and queue sizes in `[perf]`.

## 11. Characterized behaviour (observed against the real binary)

| Date | Observation | How |
|---|---|---|
| 2026-12-05 | Binary `--version` prints `corrosion 0.2.0-beta.0` | `target/corrosion/v1.0.0/aarch64-apple-darwin/corrosion --version` |
| 2026-12-05 | One node on macOS arm64 starts. cr-sqlite loads with `TMPDIR` set to a private dir. `{"query","params"}` with positional params inserts and reads back. The first transaction returns `version=1` | `cargo xtask corrosion smoke` → `smoke OK (tx version=1, row=["a","b"])` |
| 2026-12-05 | Without `admin.path` the agent logs `Starting Corrosion admin socket at /var/run/corrosion/admin.sock`, shuts down its loops, and exits `Permission denied (os error 13)` | `cargo xtask corrosion smoke --no-admin-path` |
| 2026-12-05 | A fresh node logs `WARN … No existing cluster member state to load!  This seems sus` (benign) | smoke log |
| 2026-12-05 | `/v1/transactions` with an unknown table → **500** `{"results":[{"error":"rusqlite: no such table: nope (actor_id: None, version: None)"}],"time":0.0,"version":null,"actor_id":"<hex>"}`. Error bodies also carry `actor_id` | `crates/corrosion-client/tests/live.rs` `error_messages_characterized` |
| 2026-12-05 | Unknown column → 500 `rusqlite: table kv has no column named zzz (…)` | same |
| 2026-12-05 | Truncated statement → 500 **`rusqlite: incomplete input (…)`**, not "syntax error". The classifier was extended to cover it | same |
| 2026-12-05 | Syntax error → 500 `rusqlite: near "WHERE": syntax error in INSERT INTO kv (k) VALUES (1) WHERE at offset 30 (…)`. **The message embeds the SQL text**, so it must never reach API clients | same |
| 2026-12-05 | `/v1/queries` with an unknown column → **400** `{"error":"no such column: zzz in SELECT zzz FROM kv at offset 7"}`, which also embeds SQL | same |
| 2026-12-05 | `/v1/queries` with an INSERT → 400 `{"error":"statement is not readonly"}`; nothing is written | `queries_reject_writes` |
| 2026-12-05 | A failing second statement rolls back the first (whole transaction atomic) | `transaction_is_atomic` |
| 2026-12-05 | `version` increases per write on one node; `actor_id` is constant, 32 hex characters. An UPDATE matching no row, or `ON CONFLICT DO NOTHING` on an existing row → `rows_affected: 0`, `version: null` | `version_and_actor_id_returned`, `no_op_write_has_null_version` |
| 2026-12-05 | Parameter round-trips are byte-exact: Unicode, quotes, `'; DROP TABLE kv; --`, i64::MIN/MAX, REAL 0.1, NULL | `params_round_trip_all_types` |
| 2026-12-05 | Missing or wrong bearer token → 401 | `wrong_token_is_unauthorized` |
| 2026-12-05 | Single-node `/v1/health?failure_status=200` → 200 `{"error":"no p99 lag information available"}`, reported as `db_ok` with no lag | `single_node_health_has_no_lag` |
| 2026-12-05 | Subscriptions deliver `update` and then `delete` change events. A delete carries the old cells | `subscription_snapshot_change_and_delete` |
| 2026-12-05 | After a **graceful** agent restart, the client's reconnect produced a fresh snapshot: `Reset`, then rows, then `Ready{change_id:0}`, then new changes from id 1. It was not an in-place resume, yet the materialized view converged to the table | `subscription_survives_corrosion_restart` |
| 2026-12-05 | `crsql_changes` is readable through `/v1/queries`. Corrosion's own chunk-size estimate per version (per change: column name + value + 24 B; plus each table and primary key once) measured **6516 B** for the largest valid monitor create (4096-byte `spec_json`, 200 four-byte-character name, 128-character principal), **6273 B** for the largest update and **3787 B** for the largest valid registration (labels padded to the 2048-byte limit). All are under the 8192 B chunk with ≥ 1 KiB to spare (#628) | `crates/storage-corrosion/tests/live_store.rs` `largest_valid_write_fits_one_chunk` |
| 2026-12-05 | Before the 2048-byte labels limit, a valid registration (32 labels of 64 four-byte characters) carried ~16 KiB of `labels_json`, i.e. a multi-chunk version | `meshuptime-domain` `labels_are_limited_in_serialized_bytes` |
| 2026-12-05 | The guarded upsert `ON CONFLICT(node_id) DO UPDATE … WHERE excluded.seq > seq` behaves as in plain SQLite on a CRR table (`rows_affected` 0 when ignored). After a node's database is wiped, its heartbeat row merges per column with the old actor's (the old `seq` keeps its higher `col_version`); clock-derived `seq` values keep landing and replicate again ~2.3 s after the restart. With a per-boot counter they were ignored until the counter caught up (reviewer reproduction) | storage contract `heartbeat_seq_never_regresses`; `wiped_node_heartbeats_keep_replicating` |
| 2026-12-05 | With a schema file lacking a column, the agent starts and `pragma_table_info` simply lacks the column; the app's structural check reports `monitor_revisions.op_id` missing | `schema_status_detects_missing_column` |
| 2026-12-05 | A stopped agent surfaces as connection refused on every attempt, so reads and writes map to `Unavailable`, never to an ambiguous write | `stopped_corrosion_maps_to_unavailable` |

| 2026-12-05 | **Per-column merge, not last-writer-wins.** Row `x` written on two disconnected nodes: node 0 updated `a` twice and `c`='zeta' once; later, node 1 updated `a`, `b` and `c`='alpha' once each. After heal both nodes hold `a`=node 0's (col_version 3 > 2), `b`=node 1's (2 > 1), `c`='zeta' (tie on col_version, larger value wins although 'alpha' was written later): a row neither node wrote. Converged 1.3 s after the restart | `crates/storage-corrosion/tests/live_cluster.rs` `crdt_column_merge_characterization` |
| 2026-12-05 | mTLS: a peer with a server certificate from the mesh CA but no client certificate is refused at the handshake by nodes with `[gossip.tls.client]` and exchanges no rows for 30 s, while the enrolled peer replicates; the same peer replicates into a node *without* `[gossip.tls.client]` (negative control). A peer whose server certificate comes from another CA replicates in neither direction even without client auth: Corrosion needs both directions to authenticate | `mtls_requires_client_certificates` |
| 2026-12-05 | Standalone→mesh: a single plaintext node with data, restarted with mTLS, a new gossip port, `external_addr` set and a fresh peer as bootstrap, replicates its data to the peer and receives the peer's writes | `standalone_to_mesh_upgrade` |
| 2026-12-05 | Additive schema change with a rolling restart: an added nullable column is created on restart, existing rows read it as NULL, a write that sets it replicates, and explicit column lists keep v1 readers working | `schema_v2_additive_upgrade_with_restart` |
| 2026-12-05 | Compaction deletes (one 5-row transaction on any node) replicate to every node; the head and the remaining chain are unchanged and a second run deletes nothing. Three loopback nodes converge on a write in ~0.5 s | `compaction_replicates_and_head_unchanged`, `three_nodes_replicate_monitor_writes` |

Rows above that cite `live.rs` come from the client integration tests (Task 18); rows citing `live_store.rs`, `live_cluster.rs` or the storage contract come from the storage integration tests (Tasks 22–23). Rerun them on every pin bump.

## 12. Limitations and mitigations

| # | Limitation (v1.0.0) | Mitigation in meshuptime |
|---|---|---|
| L1 | Per-column CRDT merge is not time-based; mutable rows from multiple writers merge column by column | One writer per row; immutable monitor revisions; deterministic head selection (ADR-0004/0005) |
| L2 | Write outcome is unknown after a timeout; write-lock waits up to 5 min | Client deadlines; every write idempotent (pre-generated or deterministic ids, `ON CONFLICT DO NOTHING`, guarded upserts); ambiguous writes surface as 503 `write-outcome-unknown` with the resource id (ADR-0006) |
| L3 | #596: delete → re-insert → update of the same PK can permanently diverge clusters of 3+ nodes | Never re-insert a deleted PK; revision ids are random; identity rows are never deleted; no `INSERT OR REPLACE` |
| L4 | #624/#543: `COMMIT`/`BEGIN`/`END`/`ROLLBACK` inside requests corrupt booking or the read pool | Static reviewed SQL; the client guard rejects tx-control, DDL, multiple statements, and `RETURNING`; a lint test covers every SQL constant |
| L5 | #628: partially received chunked versions can stay partial | Keep every write well under 8 KiB of changes (`spec_json` ≤ 4096 bytes, 16 KiB body limit on monitor routes) |
| L6 | #620: a version that writes an unknown column stays unapplied until restart | Schema-first rollout to every node, with restart; nodes advertise their schema version; writers are gated later (Phase 4) |
| L7 | The agent starts even if the schema fails to apply | The app's structural schema check (`pragma_table_info`); not ready while incompatible |
| L8 | `/v1/health` returns 503 on idle or single-node clusters | Use `?failure_status=200`; signal only, never readiness |
| L9 | A subscription stream ends silently on lag; ~500-change retention; event drops and missed changes (#183, #537, #539, #625) | Subscriptions are hints: resume on EOF, resync on 404, "min change id" or a gap; periodic snapshot reconciliation; single-table queries; lowercase unquoted identifiers |
| L10 | No API TLS; bearer token compared non-constant-time; env overrides with no prefix | The API is reachable only on a per-node private network or loopback; token read from a file; clean environment for the agent |
| L11 | The admin socket is mandatory and has no auth | Always set `admin.path` on a private 0700 tmpfs |
| L12 | cr-sqlite needs an exec-capable temp dir | Container `/tmp` tmpfs mounted with `exec` |
| L13 | Gossip TLS identity is IP-based (one IP SAN per server cert); no CRL; certs read at startup | Static gossip addresses with `external_addr`; certs per node IP; CA rotation plus restart for revocation; documented partition caveat |
| L14 | #569: a member's address change can freeze ring recalculation | Stable gossip addresses |
| L15 | Neither `member_id` nor `cluster_id` is authentication | mTLS (`[gossip.tls.client]`) for every non-toy mesh |
| L16 | `corro-client` has no auth, no timeouts, and the #591 NDJSON bug | Our own client (ADR-0001) |
| L17 | DDL through `/v1/transactions` is accepted but never replicated | Client guard rejects DDL; schema comes only from files |
| L18 | Raw volume clones duplicate the actor id | Documented: back up with `corrosion backup` only |
| L19 | 1 GiB default page-cache ceiling and 5 GiB WAL threshold on small hosts | Benchmark (B3/B4) before tuning; document the results |

## 13. Where the docs and the source disagree

1. The `change` tuple order in `doc/api/subscriptions.md:145-147` is wrong. Actual: `[type, rowid, cells, change_id]`.
2. The docs say a lagging subscriber gets an error; the stream actually just ends.
3. The docs omit `skip_rows`, `corro-query-hash`, `/v1/health`, `/v1/table_stats`, and `GET /v1/subscriptions/{id}` from the README route list.
4. `doc/api/README.md` mentions a `transaction` query param that doesn't exist; only `timeout` exists.
5. `doc/config/README.md` says "TOML only", but environment overrides apply.
6. `doc/config/gossip.md` says `insecure` skips only the CA check; it skips all verification, and only without `ca_file`.
7. `doc/cli/reload.md` says reload re-reads the config; it re-reads only the schema files.
8. `doc/config/telemetry.md` gives `"from_env"`; the real value is `"from-env"`.
9. `doc/schema.md` omits these rejected changes: column definition changes, foreign keys, and startup-time failure handling.
