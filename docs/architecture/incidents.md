# Incidents and notifications

An outage seen by the mesh becomes one incident, and the incident becomes notifications: signed webhooks, Slack,
Discord and email. People open incidents by hand and schedule maintenance. There is no coordinator: every node can
do every part, and replicated rows decide who does it. Decisions and alternatives:
[ADR-0019](../adr/0019-incidents-and-notifications.md). Health itself: [monitoring](monitoring.md).

## Incidents

Published [status pages](status-pages.md) show incidents that affect their components.
Manual titles and messages are public there. Channels can also opt in to `announcement`:
first publication with `notify` uses the same outbox and delivery guarantees, with
`announcement_id` in place of `incident_id`.

An incident is a row written once (`incidents`) plus events appended by the nodes that act on it
(`incident_events`, one writer per row). Its state is a fold over the events in `(clock, event id)` order, so every
node that holds the same events shows the same incident, whatever order they arrived in.

| Kind | Opened by | Lifecycle |
|---|---|---|
| `auto` | the node that owns the monitor, when the monitor is down | `provisional` → `open` → `resolved` (→ `open` again) |
| `manual` | a person (`POST /api/v1/incidents`) | `open` → `resolved` (→ `open` again) |
| `maintenance` | a person (`POST /api/v1/maintenance`) | phase `scheduled` → `in_progress` → `completed`, or `cancelled` |

`merged` is the end of an incident that duplicated another (see [Partitions](#partitions-and-merging)).

### Automatic incidents

Every node, whatever its roles, evaluates every monitor's health every `incidents.evaluate_ms` (2 s by default),
with the same rules the health API uses. A monitor in an in-progress maintenance window is in the state
`maintenance`.

Each monitor's incidents have one **owner**: the top rendezvous-hash score of the monitor id over the registered
nodes that run schema 5 or later and that this node sees alive or suspect, plus itself. Only the owner writes. When
nodes join or leave, ownership moves without a hand-over, because every rule reads replicated rows except how long
the monitor has been operational or down, which every node tracks itself.

What the owner does for each monitor:

| Health | Unresolved incident | The owner writes |
|---|---|---|
| `down` | none | `reopened` on the newest incident resolved automatically within `reopen_secs` (once the monitor has been down for `confirm_secs`), else `detected`: a new provisional incident, at once |
| `down` | provisional | `confirmed` once the monitor has been down continuously, and the incident's episode has lasted, `confirm_secs`: the incident is open and notified |
| `operational` | provisional or open | `resolved` once the monitor has been operational for `resolve_secs`, counted from the incident's detection or latest reopen at the earliest |
| `unknown`, `paused`, `maintenance`, `degraded` | any | nothing |

- A blip produces no notification: a provisional incident is never announced, and a monitor that flaps faster than
  `confirm_secs` never confirms. It shows as `down` in health, but is not notified.
- Missing data (`unknown`) neither confirms nor resolves an outage.
- A person who reopens an automatic incident while its monitor is healthy keeps it open for `resolve_secs`; if the
  monitor stays operational the owner then resolves it again.
- A node decides nothing until its incident projection has completed its first full read
  (`meshuptime_reconcile_skipped_total` counts the skipped evaluations). Otherwise an incident not yet read would
  look absent, and a restart would open a second one.
- Incidents of a deleted monitor stay open until a person resolves them.
- For its first one or two heartbeat intervals after a restart (`mesh.heartbeat_interval_ms`, 5 s by default) a
  node sees its peers as `unknown` and owns every monitor. Its watcher's memory starts empty, so with the default
  timings it confirms, resolves and reopens nothing then. But a monitor that goes down in that window can get a
  provisional incident from it and another from its real owner. The later one is merged within seconds, as soon as
  an owner sees both; with the default `confirm_secs` that is before it could be confirmed, so it is never
  announced.

### Manual incidents and maintenance

- A manual incident has a title, an impact (`minor`, `major`, `critical`), 1–20 affected monitors and an optional
  first message. Updates set the progress (`investigating`, `identified`, `monitoring`) with a message, and may change
  the impact or the monitors. Anyone with `incidents:write` can acknowledge, resolve or reopen it.
- Automatic incidents take updates, acknowledgements, resolves and reopens from people too. When a person and an
  owner change the same incident at once (a resolve here, a reopen there), the fold order settles it, the same way on
  every node.
- Maintenance has a title, 1–20 monitors, a window of at most 30 days that starts within a year, and an optional
  message. It can be rescheduled (`PUT`) or cancelled. While the window is in progress its monitors are in the state
  `maintenance`: no incident opens, confirms or resolves for them.

#### The lifecycle of a maintenance window

A window's `phase` (`scheduled`, `in_progress`, `completed`, `cancelled`) and its `lifecycle` are computed when they
are read, from the reading node's clock:

- `open` while the window is `scheduled` or `in_progress`;
- `resolved` once it is `completed` or `cancelled`, with `resolved_at` set to the end of the window or to when it was
  cancelled (the cancel's ordering clock, within a few milliseconds of its event's `at`). There is no `resolved_by`.

The stored fold does not depend on time, so every node holds the same window. What changes with the clock is only
what it reports. Everything that reads a lifecycle uses this one: the `state` filter, the summary, `incident.changed`
events. A cancel is an event, so it is announced as `resolved`. A window that starts or ends by the clock writes
nothing, so no `incident.changed` is emitted for it (see [live events](events.md)). Two nodes whose clocks differ can
disagree about a window's phase for as long as they differ.

### Partitions and merging

During a partition each side has its own owner, so one outage can open an incident on each side. After the heal the
owner sees both and merges every unresolved automatic incident of the monitor into the canonical one, the earliest by
`(opened_at, incident id)`. The `merged` event has a deterministic id, so two owners that merge at once write the
same row.

- Merged incidents leave the default lists (`include_merged=true` shows them); `GET /api/v1/incidents/{id}` shows
  `merged_into`. A merged incident keeps what it went through on its side (`confirmed_at`, `acknowledged`,
  `resolved_at`), so it still shows whether it was announced.
- Acknowledgements and updates on the duplicate are not carried over to the canonical incident.
- The merge row is stamped just after the duplicate was created. After a partition longer than 10 minutes other
  nodes read it at their next full reread of incidents, within 5 minutes.
- Each side notifies its own incident as opened. The merge is notified as the duplicate's recovery (`resolved`,
  with the text "Merged into incident <id>.") when the duplicate was confirmed on its side and not resolved there;
  a duplicate that was never confirmed, or that its side already resolved, gets nothing more. Its `occurred_at` is
  the merge row's stamp, earlier than the duplicate's own `opened`.
- The merge row's author is the node that created the duplicate. That node writes the outbox rows if it sees the
  merge; otherwise any node's repair pass writes them within a minute, and dispatchers pick them up at their next
  full reread, within 5 minutes. A duplicate opened more than 24 hours before its merge is outside the outbox
  window, so after such a long partition the merge announces nothing.
- If the duplicate's own resolve replicates only after its merge was announced, receivers get a second
  `resolved` for it.

## Notification channels

A channel is a replicated document: a name, whether it is enabled, a target, the monitors it hears about (`all` or a
list) and the events it hears about (default: `opened`, `resolved`, `reopened`, `maintenance`; also `acknowledged`
and `updated`; and `announcement`, which is not a default event, for a status page announcement's first
publication, and which a channel's monitors do not narrow).

| Target | Replicated | On each delivering node |
|---|---|---|
| `webhook` | the URL; optional `secret_ref` | the signing key, in the file `secret_ref` names |
| `slack` | `url_ref` | the Slack webhook URL (it is the credential), in a file |
| `discord` | `url_ref` | the Discord webhook URL, in a file |
| `email` | 1–10 recipients | `[notifications.smtp]` |

Secrets are never replicated, never returned by the API and never logged. A node holds the secrets it should deliver
with:

```toml
[notifications]
secrets = { ops-slack = "/run/secrets/ops-slack-url", hook-key = "/run/secrets/hook-signing-key" }
```

Each file is read once at startup, with surrounding whitespace trimmed. A missing or empty file stops the server, and
the error names the ref, never the content. A ref name matches `^[a-z0-9][a-z0-9_-]{0,63}$`; a node holds at most 64.

Each node with notifications enabled publishes what it can deliver, in its own `node_notifiers` row: the names of the
refs it holds, and whether it has SMTP. It republishes the row every minute. A channel's `deliverable_by` lists the
nodes whose rows, as last published, cover it. A secretless webhook needs no secret, so every such node can deliver
it. The list is not filtered for freshness: a node that has stopped, or turned notifications off, stays listed with
its last row, although dispatchers stop counting it 5 minutes after that row last changed.

`POST /api/v1/notification-channels/{id}/test` queues a test notification (`incident.test`), delivered like any
other, to a disabled channel too, so a channel can be tried before it is enabled. A disabled channel gets nothing
else: its other notifications fail as `channel disabled`, and a deleted channel's as `channel removed`. A node that
cannot read a channel (its rows have not replicated there yet, or a newer release wrote a version it cannot parse)
neither delivers nor fails its notifications, and logs the channel once. Its peers still count it as able to deliver
the channel while its `node_notifiers` row covers it: a notification it owns waits until it can read the channel. That
is a delay, not a loss; it is most likely during a rolling upgrade, or just after the channel was created.

## Delivery

1. **Outbox.** Every notifiable event gets one outbox row per channel that routes it: a confirmed or manual open, a
   resolve of an open incident, the merge of a duplicate that was announced and not resolved (see
   [Partitions](#partitions-and-merging)), a reopen of an incident that was announced, an acknowledgement, an
   update, and maintenance scheduled, updated or cancelled. A channel routes an event as it was configured at the event's own
   time, so a channel enabled or widened later never replays old events. The row's id is a hash of the event and the
   channel, and its payload (at most 2 KiB) names monitors but never shows targets or probe messages. The node that
   wrote the event writes the rows; any node writes rows still missing a minute later.
2. **Owner.** The node that delivers a notification is the top rendezvous score of its id over the nodes able to
   deliver its channel: this node, if its providers can, and peers that this node sees alive or suspect and whose
   `node_notifiers` row covers the channel and changed within the last 5 minutes, as this node observed it.
3. **Attempts.** Each attempt is an insert-only row. A new notification is sent at once (its owner does not wait
   for the row's own time, which is its writer's clock). 2xx is delivered. 408, 425, 429, 5xx, timeouts and
   connection errors are retried: retry `n` waits between half and all of `min(30 s × 2^(n−1), 1 h)`, so the first
   after 15–30 s, the second after 30–60 s, and none after more than 1 h; and no sooner than `Retry-After` (capped at
   1 h). After eight retries the notification is dead. Other statuses, redirects (never followed) and targets refused
   by the policy fail at once. Email: 4xx replies and connection errors are retried, 5xx replies fail.
4. **Limits.** Each node sends at most 20 notifications a minute per channel (burst 5); a send over the limit waits,
   without using an attempt. An `opened` notification within `cooldown_secs` of the previous `opened` for the same
   monitor and channel is `suppressed`; its recovery still goes out.
5. **Targets.** Webhook, Slack and Discord requests go only to addresses the node's target policy allows
   (`monitoring.allow_targets`, as for checks), follow no redirects, use no proxy and stop after 10 s.

A dead or failed notification can be retried with `POST /api/v1/notifications/{id}/retry`. The owner picks a
requeued notification up within about 5 minutes.

### At least once

A notification can arrive more than once. These copies carry the same id:

- the delivering node crashes, or cannot record the attempt, after the receiver accepted the message;
- the receiver accepts the message but answers after the 10 s deadline (recorded as a retry);
- the owner changes during a send: a node joins or leaves, or two nodes briefly see different liveness;
- a partition: each side has its own owner and both send. Each side may also have its own incident (see above);
- a restart: for its first one or two heartbeat intervals (`mesh.heartbeat_interval_ms`, 5 s by default) a node sees
  its peers as `unknown` and counts itself the only owner, so it sends every notification due in that window that
  it can deliver, as the real owner may too.

Webhooks carry `Idempotency-Key: <notification id>`; email carries `Message-ID: <notification id@meshuptime>`.
Slack and Discord have no deduplication, so a repeat shows twice there.

The same change can also be announced twice under two different ids, which deduplication cannot catch. Two nodes
that both act as a monitor's owner each write the change as an event of their own, and each writes the outbox rows
for its own event before it sees the other's:

- an owner change: the new owner has not read the old owner's rows yet and confirms or resolves the incident again;
- a partition: each side owns the monitor and writes its own `confirmed`, `resolved` or `reopened`;
- a partition into three or more sides: as it heals in steps, two owners that see different canonical incidents can
  each merge the same announced duplicate, into different incidents, and each merge is announced as its recovery
  (`resolved`).

The incident itself is unaffected (the fold applies the first event and skips the second). The cooldown suppresses
a second `opened` for the same monitor and channel where one dispatcher sees both; a second `resolved` goes out.

### Webhook requests

`POST <url>`, `Content-Type: application/json`, `User-Agent: meshuptime/<version>`,
`Idempotency-Key: <notification id>`, and the body:

```json
{"id": "<notification id>", "event": "incident.opened", "occurred_at": "2027-01-15T08:00:00.000Z",
 "incident_id": "<uuid>", "monitor_ids": ["<uuid>"], "title": "Incident: api is down", "text": "..."}
```

`event` is `incident.` followed by `opened`, `resolved`, `reopened`, `acknowledged`, `updated`, `maintenance` or
`test`, or `announcement.published` for an announcement's first publication. `incident_id` is absent for test
and announcement notifications; an announcement's body carries `announcement_id` instead, and its `monitor_ids` is
empty.

#### Verifying the signature

When the channel has a `secret_ref`, the request carries `X-Meshuptime-Signature: t=<unix seconds>,v1=<hex>`. `<hex>`
is the lowercase hex HMAC-SHA256, keyed with the secret, of the string `<t>.<raw body>`. The key is the secret file's
content with leading and trailing ASCII whitespace removed, as UTF-8 bytes: a file holding `key\n` signs with `key`.

1. Split the header on `,` and read `t` and `v1`.
2. Compute `HMAC-SHA256(key, t + "." + raw_body)` over the bytes received, before parsing the JSON.
3. Compare it with `v1` in constant time.
4. Reject the request if `t` is more than a few minutes from your clock.
5. Drop a repeated `Idempotency-Key`.

```python
import hashlib, hmac, time

def verify(header: str, raw_body: bytes, key: bytes, tolerance: int = 300) -> bool:
    parts = dict(p.split("=", 1) for p in header.split(","))
    expected = hmac.new(key, parts["t"].encode() + b"." + raw_body, hashlib.sha256).hexdigest()
    fresh = abs(time.time() - int(parts["t"])) <= tolerance
    return fresh and hmac.compare_digest(expected, parts["v1"])
```

Slack and Discord receive one message: the title in bold, then the text. Markdown in the text is escaped, and
Discord mentions and link previews are turned off. Email is plain text, with the title as the subject.

## API

| Endpoint | Scope | What |
|---|---|---|
| `GET /api/v1/incidents` | `incidents:read` | incidents by `(opened_at, id)`, oldest first or with `order=newest` newest first, each with its latest `message`; filters `state`, `phase`, `kind`, `monitor`, `include_merged`; keyset cursor ([listing incidents](#listing-incidents)) |
| `GET /api/v1/incidents/summary` | `incidents:read` | counts for a header, as of now ([the summary](#the-summary)) |
| `GET /api/v1/incidents/{id}` | `incidents:read` | an incident with every event |
| `POST /api/v1/incidents` | `incidents:write` | open a manual incident (`Idempotency-Key` honoured) |
| `POST /api/v1/incidents/{id}/updates` | `incidents:write` | a progress update |
| `POST /api/v1/incidents/{id}/acknowledge` | `incidents:write` | acknowledge |
| `POST /api/v1/incidents/{id}/resolve` | `incidents:write` | resolve, with an optional note |
| `POST /api/v1/incidents/{id}/reopen` | `incidents:write` | reopen, with an optional note |
| `POST /api/v1/maintenance` | `incidents:write` | schedule a maintenance window |
| `PUT /api/v1/maintenance/{id}` | `incidents:write` | reschedule it |
| `POST /api/v1/maintenance/{id}/cancel` | `incidents:write` | cancel it |
| `GET /api/v1/notification-channels` | `notifications:read` | channels, with `deliverable_by` |
| `POST /api/v1/notification-channels` | `notifications:write` | create a channel |
| `GET`, `PUT`, `DELETE /api/v1/notification-channels/{id}` | `notifications:read` / `write` | read, replace or delete one (`If-Match` with its `etag`) |
| `POST /api/v1/notification-channels/{id}/test` | `notifications:write` | queue a test notification |
| `GET /api/v1/notifications` | `notifications:read` | notifications of the last 7 days and their delivery state (`pending`, `delivered`, `failed`, `dead`, `suppressed`), oldest first or with `order=newest` newest first (a cursor pages in its own order); filters `state`, `channel`, `on` (`test` for test sends); a pending one not tried yet shows `next_attempt_at` as now |
| `POST /api/v1/notifications/{id}/retry` | `notifications:write` | requeue a dead or failed notification |

Incident changes also stream live: topic `incidents` of `GET /api/v1/events` ([live events](events.md)).

### Listing incidents

- **Order.** By opening time, then id: `order=oldest` (the default) or `order=newest`. Ids and opening times can
  disagree when a keyed creation was replayed on another node, which is why the id alone is not the order.
- **`state`.** `open` (the default: provisional and open), `resolved` or `all`, by the lifecycle as read now: a
  maintenance window that has ended or was cancelled is `resolved`.
- **`phase`.** Maintenance windows in these phases now, comma-separated (`scheduled`, `in_progress`, `completed`,
  `cancelled`). Incidents that are not maintenance windows never match. Without `state`, a `phase` filter spans every
  lifecycle, since completed and cancelled windows are resolved; an explicit `state` still applies.
- **`message`.** Each incident carries its latest word: the message of its newest `opened`, `update` or `scheduled`
  event, in fold order. The newest one decides even when it has no message, so a reschedule without one clears the
  message an earlier event set. The note of a resolve or a reopen is not a message.
- **Cursors.** A cursor carries the last incident's id and opening time, so a node that has not replicated that
  incident yet still continues from the right place. A cursor pages only in the `order` it came from (400
  otherwise). A cursor issued before cursors carried the opening time is placed by looking the incident up; when this
  node does not hold it, the answer is 400 `invalid-request`, "this cursor names an incident this node doesn't hold;
  restart the listing". Waiting would not help: the cursor has nothing to place it by.

### The summary

`GET /api/v1/incidents/summary[?monitor=]` counts, on this node and as of now:

- `open.total`: the incidents the default listing returns (provisional or open, merged duplicates left out; a
  maintenance window counts until it has ended or was cancelled);
- `open.by_impact`: `critical`, `major`, `minor`, and `none` for incidents without an impact (automatic incidents no
  update gave one, and maintenance windows);
- `open.by_kind`: `auto`, `manual` and `maintenance`;
- `maintenance.scheduled` and `maintenance.in_progress`: windows that have not started, and windows under way.

With `monitor`, only the incidents of that monitor or naming it count, as `GET /api/v1/incidents?monitor=` lists them.

Viewers read incidents. Editors also write incidents and maintenance. Only admins read or manage notification
channels and notifications: a channel shows its webhook URL, which may carry a token in its query, and its email
recipients.

## Configuration

```toml
[incidents]
evaluate_ms = 2000      # how often every monitor's health is evaluated (100–60000)
confirm_secs = 60       # down this long confirms an incident and notifies (1–3600)
resolve_secs = 120      # operational this long resolves it (1–3600)
reopen_secs = 600       # an outage this soon after an automatic resolve reopens it (1–86400)

[notifications]
enabled = true          # off: this node delivers nothing and does not offer to
cooldown_secs = 300     # repeated "opened" for one monitor and channel (0 turns it off; at most 86400)
secrets = { ops-slack = "/run/secrets/ops-slack-url" }

[notifications.smtp]    # optional: without it this node sends no email
host = "smtp.example.com"
port = 587              # default 587
security = "starttls"   # or "tls" (implicit TLS, usually port 465); there is no plaintext option
username = "meshuptime" # with password_file, or neither
password_file = "/run/secrets/smtp-password"
from = "meshuptime <alerts@example.com>"
```

Every key can also be set from the environment, as `MESHUPTIME__INCIDENTS__CONFIRM_SECS=30`,
`MESHUPTIME__NOTIFICATIONS__ENABLED=false` or `MESHUPTIME__NOTIFICATIONS__SMTP__HOST=smtp.example.com`. A secret set
this way has a lower-cased name: `MESHUPTIME__NOTIFICATIONS__SECRETS__OPS_SLACK=/run/secrets/ops-slack-url` defines
the ref `ops_slack`.

Every node should use the same `[incidents]` settings: the owner of a monitor applies its own. Only nodes that should
deliver need `[notifications]` secrets and SMTP; a node without them still evaluates incidents and delivers secretless
webhooks.

## Metrics

- `meshuptime_incidents_total{transition}`: automatic incident changes this node wrote as an owner (`opened`,
  `reopened`, `confirmed`, `resolved`, `merged`)
- `meshuptime_reconcile_errors_total`: monitors whose incident changes could not be written (the next evaluation
  decides again)
- `meshuptime_reconcile_skipped_total`: evaluations skipped while the incident projection had not loaded yet
- `meshuptime_notifications_total{provider,outcome}`: attempts this node recorded (`provider`: `webhook`, `slack`,
  `discord`, `email`; `outcome`: `delivered`, `retry`, `failed`, `dead`, `suppressed`)
- `meshuptime_notifications_pending`: notifications this node sees that are neither delivered nor finished
- `meshuptime_dispatch_errors_total`, `meshuptime_outbox_errors_total`: dispatcher and outbox passes or writes that
  failed (the next pass tries again)
- `meshuptime_alerting_errors_total{task}`: incident projection reads (`projection`), health evaluations (`watcher`)
  and `node_notifiers` publications (`notifiers`) that failed; each is tried again
- `meshuptime_replicated_rows_invalid_total{table}` also counts invalid incident, channel and notification rows

## Shutdown

At shutdown a node stops deciding incidents and starting sends first, before it announces its departure: peers take
over its monitors and notifications as soon as they see it leave. Sends already in flight finish and are recorded
while HTTP requests drain.
