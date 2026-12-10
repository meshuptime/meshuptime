# ADR-0023: One-runner scheduling

- Status: Accepted (2026-12-06). Implemented and tested: unit and property tests (placement, scheduler, pipeline,
  verdict tracker, health), the storage contract on memory and real Corrosion, and
  `three_nodes_round_robin_one_check_per_window` on three orchestrated nodes (`apps/server/tests/orchestration.rs`).
- Amends: ADR-0018 (Assignment, Verdicts, Replication, Health). Deviates on purpose from spec §14 (see Decision).
- Builds on: ADR-0004 (one writer per row, no primary-key reuse), ADR-0007 (liveness), ADR-0008 (schema-first
  rollout).

## Context

Under ADR-0018 every assigned node runs every window, and the default policy is `all_eligible`: a mesh of N nodes sends
N requests per monitor per interval to the target. `replicated{replicas: 1}` cuts that to one, but it pins the monitor
to one node for good, and each node keeps its own failure streak, so runs cannot move between nodes without the
streak starting over. The user wants each run made by one node, spread across the mesh, with "down after two
failures" meaning that two different nodes saw the failure.

## Decision

- **Two new policy modes**, both "one-runner": exactly one node runs each check window.
  - `round_robin`: consecutive windows go to consecutive nodes of the monitor's rank.
  - `single`: the first node of the rank runs every window; when it leaves, the next one takes over.
  - `replicated`, `regions` and `all_eligible` keep their meaning: every assigned node runs every window.
- **An agreed owner per window, without claims.**
  - A one-runner monitor has one phase for the whole mesh (`monitor_phase_ms`), so window k is the same wall-clock
    slot on every node.
  - `rank` sorts the candidates that can run the check by the weighted rendezvous score of ADR-0018. Candidates must
    advertise the `rotation` capability: a registration with `schema_version >= 6`.
  - The owner of window k is `rank[k mod n]` (`round_robin`) or `rank[0]` (`single`). Every node computes it from its
    own membership view. Nothing is written to claim a window.
  - Every node in the rank keeps a queue entry for the monitor (for `single`, only the first node). When an entry
    comes due, the node runs the check only if it owns the window, by its latest candidate view. Otherwise it skips
    the window quietly: the skip is not an overrun, and it is counted as
    `meshuptime_checks_skipped_total{reason="not_owner"}`.
  - **Ownership is decided by the scheduled window, never by "now".** A check released late keeps the owner of the
    window it was queued for, so a delay cannot hand one window to two nodes.
- **The startup settle gate.** A starting node sees only itself until liveness has classified its peers, so it would
  own every window. One-runner checks wait until the candidate view is settled: every registered peer that runs
  checks is classified (alive, suspect, down or left), or 3 heartbeat intervals have passed since the engine started.
  The gate replaces the design's "`assign_loop` drops its first, self-only tick"; multi-runner startup is unchanged.
- **The streak travels with the newest row.** Schema 6 adds `window_start_ms`, `failures`, `successes`, `errors` and
  `target` to `probe_states` (additive, defaulted). Only one-runner runs write them (see "Rolling out schema 6").
  - When its check for window k completes, the owner reads the monitor's rows and seeds its verdict tracker from the
    chain head: the newest fresh row about the same check (fingerprint) from an earlier window, whichever node wrote
    it. With no head, the tracker starts fresh. Each node still writes only its own row (ADR-0004).
  - A row whose streak columns disagree with its verdict (the counter of the verdict is not `consecutive`, or the
    target is not the verdict) did not have them written with it: a row from before schema 6, or a multi-runner row
    that kept the streak of an earlier one-runner run. Its verdict and `consecutive` stand in for the streak.
  - Every one-runner run is published, because the next owner needs it.
  - **`pending`.** A run whose streak has not decided yet publishes the new verdict `pending`. So "down" needs
    `fail_after` runs, which may come from different nodes, even for a monitor that fails from creation. Health never
    counts a `pending` row. (After a decision, hysteresis keeps the old verdict while the streak grows: the first
    failure of an `up` monitor is published as `up` with one failure in the streak.)
  - **Read failure.** If the rows cannot be read, the run is recorded in local history but not published: a fresh
    tracker would undo the chain's streak. That run is a gap, and the next owner continues from the last good head.
    It is counted as `meshuptime_checks_unpublished_total{reason="chain_read"}`.
  - If the previous run's row has not replicated yet, the owner continues from the newest row it can see. This is
    best effort.
- **Health is the chain head.** For one-runner monitors the verdict is the newest fresh row on the head revision's
  fingerprint, whatever the liveness of the node that wrote it. The other rows are listed with the new exclusion
  reason `superseded`. The `any`/`majority`/`all` rule and `min_fresh` do not apply to one verdict, so validation
  rejects the `regions` rule and `min_fresh > 1` with a one-runner mode. A `pending` head is `unknown`
  (`insufficient_data`), and a `probe_error` head is `unknown` (`probe_errors`). Health and `/schedule` report the
  head as `last_run`.
- **Rows are kept when a monitor moves.** A one-runner monitor that leaves a node does not withdraw that node's row,
  because the row may be the chain head and a `single` handover must continue from it. The row ages out by freshness
  and is `superseded` meanwhile, unless the node restarts first: its startup sweep withdraws the rows of monitors no
  longer assigned to it. A monitor that leaves the node because it became multi-runner has no chain, and its row
  would count as this node's verdict: that row is withdrawn at once (the assignment loop tells the pipeline which
  live monitors are multi-runner). Rows of deleted monitors are withdrawn only by the startup sweep, at the node's
  next start.
- **Withdrawal by update, not delete.** Rows are never deleted any more: a withdrawn row is updated to
  `verdict = 'withdrawn'`, and readers skip it. Deleting a key and re-inserting it hits Corrosion bug #596, and
  rotation and failover would make that common. A later publish revives the row with an ordinary upsert.
- **Default and compatibility.**
  - `round_robin` is the default for monitors written through the API without a `policy` (ruling R13), except
    heartbeat monitors, which get `all_eligible`. Heartbeat monitors are pinged, never checked: a one-runner mode
    would do nothing for them but force spec version 3, and older builds would then refuse their pings
    (409 `spec-unsupported`). Validation refuses `round_robin` and `single` for them (422 at `policy.mode`).
  - POST and PUT replace the whole configuration, so a PUT without `policy` also sets this default: a stored
    `all_eligible` HTTP monitor becomes `round_robin`. The API reference says so.
  - Stored specs keep their policy, and nothing rewrites them. A stored spec with no `policy` still reads as
    `all_eligible`, which is what older builds meant by it.
  - This deliberately departs from spec §14, which makes all-eligible checking the first mode, because it is
    simple and partition-tolerant. For new monitors, one request per window outweighs one verdict from every node.
    `all_eligible` stays available.
  - The new modes need spec version 3. Older builds see such monitors as unsupported and never run them, and they
    quarantine `pending` and `withdrawn` rows.
- **`GET /api/v1/monitors/{id}/schedule`** shows this node's view: the mode, the rank, whether the view has settled,
  the owners of the current window and the next three, and the last run. For the multi-runner modes the windows are
  indicative: they sit on the monitor's shared phase, while each assigned node runs at a phase of its own.
- **No mode promises exactly-once.** While nodes disagree about who is alive, a window can run twice or not at all.

## Alternatives considered

| Decision | Alternatives | Why this one |
|---|---|---|
| Agreed owner, no claims | A job queue where nodes claim each run (rejected by the user, 2026-12-06) | Claims cost extra replicated writes per run and add latency, because a node must wait for its claim to replicate. Corrosion has no atomic claim, so claims still would not give exactly-once. |
| Rotation (`round_robin` as the default) | Sticky only: `single` or `replicated{1}` | One vantage point forever: "down after two failures" would mean the same node failed twice, and its own network problems would decide alone. With per-node streaks a failover also restarts the streak. `single` remains available. |
| Publish `pending` | Publish nothing until a streak decides, and let each owner fall back on its own streak | A monitor that fails from creation would need `fail_after` failures on one node, about `fail_after × n` windows, seen from one vantage point. The user chose "two failures means two nodes agreed". |
| Withdraw by update | Delete the row | Corrosion #596: deleting and re-inserting a primary key can permanently diverge a cluster. |
| Settle gate | Drop the first self-only assignment tick | Dropping one tick does not cover a view that is still incomplete on the next tick. The gate waits for the view itself. |

## Consequences

- Each run is seen from one vantage point. Under `round_robin`, a failure from the runner's own network is confirmed
  or refuted by a different node in the next window: with `fail_after >= 2` and two or more nodes, "down" involves
  at least two nodes, with two exceptions. Across a change of the rank, two consecutive windows can fall to one
  node. And probe errors leave the failure streak alone: if every run between two of a node's runs is a probe error
  (with two nodes, the other node's one run), the same node confirms its own failure. With `fail_after = 1`, or under
  `single`, one node decides.
- Per-node history and uptime are a sample: each node records only the windows it ran, about 1/n of them.
- Round robin shares runs equally and ignores capacity weights (they still order the rank, and `single` follows
  them).
- Replication: a one-runner monitor writes one row per run, mesh-wide (60 / interval a minute). Multi-runner modes
  write about one a minute per assigned node. For short intervals on small meshes, one-runner monitors write more
  often, while requests to the target drop by a factor of n.
- While views disagree (until a silent node is seen `down`, 30 s with the default liveness settings, or until a
  stopped node is seen `left`), a window can be skipped or run twice. Spec §14 prefers a duplicate to a gap. One-runner
  modes accept short gaps, and freshness (three times the larger of the interval and 60 s) keeps health from going
  `unknown` over a few missed windows.
- Each one-runner run does one local store read, in the pipeline task, one observation after another. This bounds
  how many one-runner runs a node can publish per second. Revisit it if that bound becomes a problem.
- A one-runner row of a monitor that moved away stays until it is stale, or until the node's startup sweep
  withdraws it. The row of a deleted monitor stays until the node that wrote it restarts, and it is read with the
  others (within the 100 000-row read limit) until then.
- During a rolling upgrade, one-runner monitors run only on nodes with schema 6 or newer. Older nodes do not run
  them, and they show the monitors as unsupported.

## Rolling out schema 6

The streak columns ship together with the build that writes them. That departs from the schema-first rollout
(`docs/architecture/schema-rollout.md`), which waits until every node has the schema, and it is safe only because of
who writes the columns (ruling R12):

- **One-runner rows are written whole**, streak included. Only nodes on schema 6 run or read one-runner monitors
  (spec version 3). A schema 5 node cannot apply such a change, which touches columns it lacks (upstream #620): it
  stays unapplied there, and the node logs `SQL logic error` for it.
- **Multi-runner rows** (`all_eligible`, `replicated`, `regions`) are written in their eleven pre-6 columns only, so
  schema 5 nodes keep applying them during the upgrade. The streak columns keep their values, or their defaults in a
  new row.
- **New rows.** cr-sqlite records every column of an inserted row, defaulted ones included (observed on Corrosion
  v1.0.0): a new multi-runner row written in one step never reached a schema 5 node, and the next update built a
  row there from only the columns it changed. So a node first creates a missing row, withdrawn (readers skip it),
  in a transaction of its own. That version is the one a schema 5 node leaves unapplied; the verdict write that
  follows is an update, carrying every column whose value is not the default.
  `schema_5_node_applies_multi_runner_probe_rows_from_schema_6` (`crates/storage-corrosion/tests/live_cluster.rs`)
  runs this against a node on the schema 5 shape.
- **One-runner and multi-runner writes never share a transaction**: a schema 5 node would lose the multi-runner rows
  in it too.
- **A policy switch.** A row keeps the streak of its last one-runner run while its monitor runs multi-runner. If the
  monitor becomes one-runner again, seeding sees that the streak disagrees with the newer verdict and restores from
  the verdict and `consecutive` instead.
- **Rows deleted before schema 6.** Older builds deleted the row of a monitor that moved away. When this build writes
  such a row again, it re-inserts a deleted key, which is what Corrosion #596 warns against. That happens once per
  row: this build never deletes probe rows.
- A monitor switched from one-runner to multi-runner while schema 5 nodes remain is a corner left open: its rows were
  created by one-runner writes those nodes never applied, so they build each row from later updates and may hold an
  incomplete one (quarantined as invalid) until they upgrade.
