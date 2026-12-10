# Monitoring

Every node with the `worker` role checks the monitors assigned to it, keeps its own history, and publishes one verdict
per monitor. Any node computes a monitor's health from those verdicts. There is no coordinator. Under the one-runner
modes, the default for new monitors, one node runs each check and the failure streak passes from node to node.
Decisions and alternatives: [ADR-0018](../adr/0018-monitoring-engine.md) and
[ADR-0023](../adr/0023-one-runner-scheduling.md). How health becomes incidents and notifications:
[incidents](incidents.md).

## Checks

| Type | Up when | Down when |
|---|---|---|
| `http` | the status is in `expected_status` (default 200–399), every `expect_headers` entry is present and contains its text, and the body contains `body_contains` (read up to 1 MiB) | refused, timed out, TLS error, or an assertion failed |
| `tcp` | a connection opens | refused or timed out |
| `tls` | the chain verifies against the system's trust store and the leaf expires in `min_days_remaining` days or more | invalid or expired chain, or expiring sooner |
| `dns` | a `record_type` query answers, containing every `expected` value | NXDOMAIN, no records, a mismatch, or an error answer (SERVFAIL, REFUSED) |
| `heartbeat` | a ping arrived within `interval_seconds + grace_seconds` | no ping in that time |

An HTTP monitor's request `headers` (an API key, say) are sent only to the URL's own origin: a redirect elsewhere,
or from HTTPS to HTTP, is followed without them.

Each check runs under the monitor's `timeout_ms`. A check that this node could not perform is a **probe error**, not a
failure: the target was refused by policy, the resolver did not answer, or the node had no free check slot. Probe
errors never count against the target or towards uptime. A resolver that does not answer within half the check's
timeout (or at all, for DNS checks) is a probe error too: it is this node's resolver that failed.

### Which addresses a probe may reach

Only globally routable addresses, by default. Loopback, private, link-local (including `169.254.169.254`), shared,
unique-local, multicast, documentation and reserved ranges are refused, and so is any IPv6 form that carries one of
those IPv4 addresses. The check is made on the addresses actually dialed, and again on every redirect.

To monitor internal services, open exact ranges:

```toml
[monitoring]
allow_targets = ["10.20.0.0/16"]
```

## Where checks run

The monitor's `policy` picks the nodes. Candidates are the registered workers that run checks (monitoring enabled,
a build with the engine) and that this node sees alive or suspect, plus itself.

| Policy | Who runs each check window |
|---|---|
| `round_robin` (the default for new monitors, except heartbeat monitors) | one node, rotating through the monitor's rank: window k runs on `rank[k mod n]` |
| `single` | one node, the first of the rank, every window; the next one takes over when it leaves |
| `replicated` | each of the top `replicas` candidates |
| `regions` | each of the top `per_region` candidates in each listed region |
| `all_eligible` | every candidate |

```json
"policy": {"mode": "round_robin"}
"policy": {"mode": "regions", "regions": ["eu-west", "us-east"], "per_region": 1}
```

A monitor written without `policy` is `round_robin`, except a heartbeat monitor, which is `all_eligible`: it is
pinged, never checked, so `round_robin` and `single` are refused for it (422 at `policy.mode`). POST and PUT replace
the whole configuration, so a PUT without `policy` sets that default too, whatever the stored policy was. Monitors
that already exist keep their policy, and a stored spec with no `policy` means `all_eligible`. `round_robin` and
`single` need spec version 3 and nodes on schema 6 or newer: older builds show such a monitor as unsupported and
never run it.

The choice uses weighted rendezvous hashing, weighted by `node.capacity`. Every node computes the same answer from
the same membership. A node joining or leaving moves only its own share: the other nodes keep their order in every
rank, so `replicated`, `regions`, `all_eligible` and `single` monitors move only to or from that node. Under
`round_robin`, though, the owners of later windows reshuffle, since window k goes to `rank[k mod n]` and n changed.
No mode promises exactly-once: during a partition two nodes may both check a monitor, which is accepted.

### One-runner modes

`round_robin` and `single` run each check window on one node, the window's owner. Nothing is claimed: every node
works the owner out for itself.

- Window k starts at the same time on every node: the phase belongs to the monitor, not to the node.
- The rank is the candidates that can run the check, sorted by rendezvous score. Each node in it keeps the monitor
  queued (for `single`, only the first). When a window comes due, the node runs the check only if it owns that
  window in its current view, and otherwise skips it (`not_owner`). Ownership is decided by the window, not by the
  time the check starts.
- Round robin ignores capacity weights when it shares the runs: each of n nodes runs one window in n. Consecutive
  windows always run on different nodes when there are two or more.
- A starting node runs no one-runner check until its view has settled: every peer that runs checks is classified,
  or three heartbeat intervals have passed.
- While nodes disagree about who is alive (until a silent node is seen down, 30 s with the default liveness
  settings), a window can run twice or be skipped.
- The failure streak travels with the published row. When its check for window k completes, the owner reads the
  rows and continues the streak of the chain head: the newest fresh row about the same check from an earlier window,
  whichever node wrote it. It publishes its own row after every run. So under `round_robin` with two or more nodes
  and `fail_after: 2`, "down" normally means that two nodes saw the target fail, in consecutive runs. Probe errors
  leave the streak alone, though: if the runs in between are probe errors (with two nodes, the other node's run),
  the same node can confirm its own failure. A run whose streak has not decided yet, such as the first failure of a
  new monitor, is published as `pending`.
- If this node cannot read the rows, the run is kept in its history but not published (and counted, see Metrics),
  and the next owner continues from the last published run. If the previous run's row has not arrived yet, the chain
  continues from the newest row this node has.
- Each node's history and uptime cover only the windows it ran.

`GET /api/v1/monitors/{id}/schedule` shows how this node sees the schedule:

```json
{
  "monitor_id": "…",
  "mode": "round_robin",
  "rank": [{"node_id": "…", "name": "a", "region": "eu-west"}, {"node_id": "…", "name": "b", "region": "eu-west"}],
  "settled": true,
  "windows": [{"start": "2026-12-06T10:00:07.413Z", "owner": "…"}, {"start": "2026-12-06T10:00:17.413Z", "owner": "…"}],
  "assigned": [],
  "last_run": {"node_id": "…", "window_start": "2026-12-06T09:59:57.413Z", "verdict": "up", "observed_at": "…"}
}
```

It lists the current window and the next three. For the other modes, `rank` and `assigned` are the assigned nodes,
and the windows have no owner. They are only indicative there: they sit on the monitor's shared phase, while each
assigned node runs every window at a phase of its own.

## Health

| State | Meaning |
|---|---|
| `operational` | fresh verdicts count, and none is down |
| `degraded` | some verdicts are down, but not enough for the rule |
| `down` | the rule is met: `any`, a `majority` (the default), `all`, or every verdict in one of the listed `regions` |
| `unknown` | nothing counts; `reason` says why: `no_observations`, `stale`, `partitioned`, `probe_errors`, `revision_pending`, `insufficient_data` or `awaiting_first_ping` |
| `paused` | the monitor is disabled |
| `maintenance` | an in-progress maintenance window covers the monitor ([incidents](incidents.md#manual-incidents-and-maintenance)) |

A verdict counts only when all of these hold:

- it is fresh: newer than `freshness_seconds`, which defaults to three times the larger of the interval and 60 s,
  and may not be set below 60 s or the interval (whichever is larger) plus one interval;
- it is about what the current revision checks (a rename or a new health policy keeps earlier verdicts; a new
  target or timeout waits for verdicts about it);
- under the multi-runner modes, it comes from a node this node does not see as down; under the one-runner modes, it
  is the chain head (see below);
- it is not a probe error, and not `pending`.

Each node calls the target down after `fail_after` consecutive failures and up again after `recover_after`
successes (both default 2). Under the one-runner modes, the streak is carried from run to run, across nodes.

```json
"health": {"rule": "regions", "regions": ["eu-west"], "fail_after": 3, "recover_after": 2, "min_fresh": 2}
```

### One-runner monitors

Health is the **chain head**: the newest fresh row about what the current revision checks, whichever node wrote it,
even a node that is now down or gone. It is reported as `last_run`. The rule and `min_fresh` do not apply to one
verdict: validation rejects the `regions` rule and `min_fresh` above 1 with these modes. The other rows are listed
as `superseded`. A `pending` head makes health `unknown` (`insufficient_data`), and a `probe_error` head makes it
`unknown` (`probe_errors`).

### Verdicts and exclusions

| Verdict | Meaning |
|---|---|
| `up`, `down` | the node's streak has decided |
| `probe_error` | `fail_after` probe errors in a row: the node cannot check |
| `pending` | one-runner monitors: the node checked, but the streak has not decided yet; never counts |

| `excluded` | Why the verdict did not count |
|---|---|
| `other_revision` | it is about another target or timeout |
| `stale` | it is older than the freshness window |
| `partitioned` | this node sees its writer down or departed (multi-runner modes only) |
| `probe_error` | the node could not check |
| `pending` | the streak has not decided yet |
| `superseded` | one-runner monitors: a newer run, the chain head, decides |

A node **withdraws** its row when a multi-runner monitor moves away from it, and at startup for every monitor no
longer assigned to it. The row is updated to the verdict `withdrawn`, never deleted (deleting and re-inserting a key
hits Corrosion bug #596), and every reader skips it. A one-runner row is not withdrawn when its monitor moves: it may
be the chain head, so it stays and goes stale instead (the node's startup sweep withdraws it if the node restarts
before then). If the monitor moved because it became multi-runner, the row is withdrawn at once: there it would
count as this node's verdict.

Only one-runner rows carry the streak columns (`window_start_ms`, `failures`, `successes`, `errors`, `target`,
schema 6). Multi-runner rows are written without them, so nodes still on schema 5 can apply them during an upgrade
(ADR-0023, "Rolling out schema 6").

## API

| Endpoint | What |
|---|---|
| `GET /api/v1/monitors/{id}/health` | health plus every probe node's verdict and why it counted or not; for one-runner modes, the last run |
| `GET /api/v1/monitors/{id}/schedule` | this node's view of where the monitor runs: the rank, whether the view has settled, the owners of the current window and the next three, and the last run |
| `GET /api/v1/monitors/health` | health of every monitor, paged |
| `GET /api/v1/monitors/summary` | counts over the live monitors from this node's replica, in one pass: `total`, `enabled`, `disabled`, `conflicted` (conflicting revisions), `by_type` (every type, 0 included) and `by_health` (each health state, computed as the health endpoints do, as of now); a monitor whose head a newer build wrote has no readable spec, so it counts in `total` and `by_health` (and in `conflicted` if it has conflicting revisions) but not in `enabled`, `disabled` or `by_type` |
| `GET /api/v1/monitors/{id}/observations` | this node's checks, newest first (other nodes keep their own) |
| `GET /api/v1/monitors/{id}/uptime?hours=24` | this node's uptime from hourly rollups |
| `POST /api/v1/monitors/{id}/heartbeat-token` | a heartbeat monitor's ping token, shown once (the previous one stops working) |
| `POST` or `GET /api/v1/heartbeats/{token}` | a ping; any node accepts it, and the token is the only credential (120 a minute per address) |

## Configuration

```toml
[monitoring]
enabled = true                 # also needs the worker role in node.roles
max_concurrent_checks = 64
per_target_concurrency = 2
allow_targets = []
nameservers = []               # e.g. ["10.0.0.53:53"]; empty means the system's resolvers
retention_days = 7             # raw observations
rollup_retention_days = 400    # hourly uptime
assignment_interval_ms = 10000
```

History lives in `node.data_dir/telemetry/observations.db` (SQLite, WAL). It is never replicated: when a node is lost,
its history goes with it.

## Metrics

- `meshuptime_checks_total{type,outcome}`
- `meshuptime_check_duration_seconds{type}`
- `meshuptime_checks_skipped_total{reason}`, where `reason` is `overrun`, `capacity` or `not_owner` (a one-runner
  window that another node owns, or one that came due before this node's view settled)
- `meshuptime_checks_unpublished_total{reason}`, where `reason` is `chain_read`: a one-runner run this node made but
  did not publish, because it could not read the chain head (the run stays in its history)
- `meshuptime_monitors_assigned`
