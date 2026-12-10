# ADR-0019: Incidents and notifications

- Status: Accepted (2026-12-06). Implemented and tested: unit and property tests per crate, the storage contract on
  memory and real Corrosion, and `three_nodes_open_one_incident_and_notify` on three orchestrated nodes
  (`apps/server/tests/orchestration.rs`).
- Builds on: ADR-0004 (single writer), ADR-0006 (idempotency), ADR-0007 (liveness), ADR-0015 (the append-only
  pattern of users, scopes), ADR-0018 (health).
- Guide: `docs/architecture/incidents.md`.

## Context

Any node can say whether a monitor is up (ADR-0018), but nothing told a person. Incidents and notifications have to
work without a coordinator and without trusting any one node to be up. One outage must not open one incident per
node or per region. A notification must not be lost when a node dies. Secrets must stay out of replicated rows.

## Decision

- **A1. An incident is an identity row plus append-only events.**
  - `incidents` is written once and never deleted. Each `incident_events` row is written once, by one node.
  - The state is a deterministic fold over the events in `(clock_ms, event_id)` order, so late and out-of-order
    events converge. The clock rule is the users' one: `max(now, newest seen + 1)`.
  - Events: `detected`, `confirmed`, `opened`, `update`, `acknowledged`, `resolved`, `reopened`, `merged`,
    `scheduled`, `cancelled`.
  - Lifecycle: `provisional` → `open` → `resolved` (→ `open` again on reopen). `merged` is terminal.
  - Maintenance is an incident of kind `maintenance`. Its phase (`scheduled`, `in_progress`, `completed`,
    `cancelled`) comes from its window and the time.
- **A2. Automatic incidents have one owner per monitor.**
  - Every node runs a health watcher, whatever its roles. Every `incidents.evaluate_ms` it computes every monitor's
    health, with in-progress maintenance windows giving the state `maintenance`.
  - The owner of a monitor's incidents is the top rendezvous-hash score over the registered nodes on schema 5 or
    later that this node sees alive or suspect, plus itself. Only the owner writes.
  - `down` with nothing unresolved: reopen the newest incident resolved automatically within `reopen_secs`, or open
    a provisional one. Still down `confirm_secs` later: `confirmed`, and only then notified. Operational for
    `resolve_secs`: `resolved`. `unknown`, `paused`, `maintenance` and `degraded` change nothing.
  - Every rule reads replicated state, except how long the monitor has been operational or down, which every node's
    watcher tracks itself. A change of owner needs no hand-over.
- **A3. Duplicates from partitions are merged.**
  - Each side of a partition has its own owner, so one outage can open two incidents.
  - After the heal the owner merges every unresolved automatic incident of the monitor into the canonical one, the
    smallest `(opened_at, incident_id)`. The `merged` event has a deterministic id, so two owners write the same row.
  - Merged incidents leave default lists. Acknowledgements and updates are not carried over.
- **A4. Channels are config documents, and secrets stay on the nodes.**
  - A channel is a `config_docs` identity plus append-only `config_doc_events` (`set` with the whole canonical JSON,
    or `deleted`). The latest by `(clock_ms, event_id)` wins.
  - Types: `webhook` (URL, optional `secret_ref` for an HMAC-SHA256 signature), `slack` and `discord` (a `url_ref`:
    the webhook URL is the credential), `email` (up to 10 recipients).
  - Channels name secrets by reference. `[notifications.secrets]` maps a ref to a file on each node that should
    deliver. SMTP settings are node configuration.
  - Each node publishes the refs it holds (names only), and whether it has SMTP, in its own `node_notifiers` row.
- **A5. An outbox, an owner per notification, and delivery at least once.**
  - **Outbox.** For every notifiable event and every channel that routes it, there is one `notification_outbox` row.
    Its id is a hash of the event id and the channel id. Its payload is rendered at the event's clock, at most 2 KiB,
    with monitor names and never targets or probe messages. The event's author writes the rows. Any node repairs
    rows missing for events older than 60 s. The rows are identical whoever writes them.
  - **Ownership.** A notification is delivered by the top rendezvous score of its id over the nodes able to deliver
    its channel, plus this node if it can.
  - **Attempts.** Each attempt is an insert-only row: `delivered`, `retry`, `failed`, `suppressed` or `requeued`
    (a manual retry). The state is a fold over them. A new notification is sent at once. Retry `n` waits between
    half and all of `min(30 s × 2^(n−1), 1 h)` (equal jitter), so the first waits 15–30 s, and no less than
    `Retry-After`, itself capped at 1 h. After eight retries the notification is dead. 2xx delivers; 408, 425, 429,
    5xx and transport errors retry; other statuses fail.
  - **Limits.** A token bucket per channel and node (20 a minute, burst 5) defers sends without using an attempt.
    An `opened` notification within `cooldown_secs` of the previous one for the same monitor and channel is
    suppressed; recoveries still go out.
  - **Targets.** Webhook, Slack and Discord requests obey the node's target policy (`monitoring.allow_targets`),
    follow no redirects and stop after 10 s.
  - **Deduplication keys.** Webhooks carry `Idempotency-Key: <notification id>`. Emails carry
    `Message-ID: <notification id@meshuptime>`. Slack and Discord have none.
  - **Shutdown.** The incident and notification tasks stop first, before ADR-0014's sequence (readiness off, the
    `stopping` heartbeat, the HTTP drain). Peers take over a node's monitors and notifications as soon as they see it
    leave, so a node still acting then would act twice. Sends already started finish, and are recorded, while
    requests drain.
  - **Configuration.** `[incidents]` (`evaluate_ms`, `confirm_secs`, `resolve_secs`, `reopen_secs`) applies to every
    node. `[notifications]` (`enabled`, `cooldown_secs`, `secrets`, `smtp`) is per node: secret files are read once at
    startup, and a missing or empty one stops the server. A node with notifications off runs no dispatcher.
- **A6. API and permissions.**
  - New scopes `incidents:read|write`, `notifications:read|write` and `status_pages:read|write`.
  - Viewers read incidents and status pages. Editors also write them. Admins hold every scope: only they read or
    manage notification channels and notifications.
  - Routes: `/api/v1/incidents` (list, get, open, updates, acknowledge, resolve, reopen), `/api/v1/maintenance`
    (schedule, reschedule, cancel), `/api/v1/notification-channels` (CRUD with `If-Match`, test send) and
    `/api/v1/notifications` (list, retry).
  - Added for the console under the user's rule that everything is API driven (2026-12-07): incidents listed by
    `order` and filtered by maintenance `phase`, `GET /api/v1/incidents/summary` (open incidents by impact and by
    kind, maintenance windows scheduled and in progress) and `GET /api/v1/monitors/summary`.

## Rulings made during implementation

These changed behaviour compared with the design text. The ledger records each one.

- **Confirmation needs continuous down.** The watcher also tracks since when the monitor has been down in its
  current run of `down` evaluations. Confirming needs `now − max(episode start, down since) ≥ confirm_secs`.
  Reopening needs the monitor down for `confirm_secs` too; until then nothing is written. The design's "a blip
  produces none" needed this: counting from the episode start alone confirmed a monitor that flapped.
- **A person's reopen holds.** The automatic resolve counts operational time from the incident's detection or
  latest reopen at the earliest. Otherwise a person's reopen of an incident whose monitor is healthy was resolved
  again by the next evaluation. Cost: such a reopen is resolved automatically `resolve_secs` later if the monitor
  stays healthy.
- **Clock floor and merge rows.** A later event of an incident takes a clock of at least `opened_at + 2`, so only
  the creator's first rows can sort before a merge (`opened_at + 1`). `merged` also applies to a resolved incident.
  Without this a lagging clock could order a resolve before the merge and leave a permanent duplicate.
- **A merge is judged against the duplicate's own history.** Because the merge sorts before the duplicate's own
  confirmation, the state before it is always provisional, and a merge never notified: a duplicate announced as
  opened on its side never got a `resolved`. A merge is now notified when folding the duplicate's events without
  merges gives `open`, and only the merge that applies (the first) is. The API shows a merged duplicate with that
  history too (`confirmed_at`, `resolved_at`…), its lifecycle `merged`. Cost: one extra `resolved` when the
  duplicate's own resolve arrives after the merge was announced.
- **Channel history routing.** An event is routed by the channel as it was at the event's own clock. A channel that
  was off, narrower or not yet created never hears of the event later, and every node decides the same rows.
  Routing by the current channel replayed a day of stale alerts when a channel was enabled or widened.
- **Freshness by local observation.** A peer counts as able to deliver only while this node has seen its
  `node_notifiers.updated_at` change within the last 5 minutes. Each node republishes its row every minute.
  Comparing two nodes' clocks would make a skewed node eligible forever or never.
- **Only a deleted channel fails its notifications.** A channel the dispatcher cannot read (its rows have not
  replicated yet, or a newer release wrote a version this build cannot parse) is neither owned nor failed by that
  node, which logs it once. Failing it as removed made a rolling upgrade or replication lag lose notifications for
  good. Cost: a notification whose channel never reaches any node stays pending until it leaves the 7-day window.
  And such a node still counts as able to deliver the channel for its peers, whose view of its `node_notifiers` row
  is fresh: when it wins a notification's ownership, no node sends that notification until it can read the channel.
  That is a delay, not a loss.
- **The reconciler waits for the projection.** No incident is decided until the incident projection has completed
  one full load. Otherwise an incident not read yet looks absent, and every restart would open duplicates.
- **Incremental reads are bounded by the local clock and keyed.** The projection and the dispatcher start each
  incremental read at `min(newest seen, now) − 10 min`, so one future-stamped row cannot blind them, and page with a
  keyset cursor `(created_at_ms, id)`, strictly after the last row read, so a page full of rows sharing one timestamp
  cannot stop them advancing. Both also reread everything every 5 minutes.
- **`deliverable_by` is not filtered by freshness.** A channel's `deliverable_by` (API) lists every node whose
  `node_notifiers` row, as last published, covers the channel. Freshness is judged by watching a row change over
  time, which one stateless read cannot do. Cost: a node that has stopped, or turned notifications off, stays listed
  with its last row, while dispatchers stop counting it 5 minutes after that row last changed.
- **A keyed create derives its first event's id from the key**, as it does the incident or channel id. A retry
  that lands on another node before the first write replicated then writes the same `opened`, `scheduled` or `set`
  row rather than a second one, which could undo later changes and announce maintenance twice.
- **Only admins read channels and notifications.** The implementation first granted `notifications:read` to viewers
  and editors; the design gives channels to admins, and a channel shows its webhook URL (a query token included)
  and its email recipients. Cost: an editor who wants to see where alerts go needs an admin.
- **Equal jitter.** The design asked for full jitter (a wait anywhere from zero to the backoff). Retries use equal
  jitter, between half and all of it, so a retry never fires right after a failure. Cost: slightly slower first
  retries (15–30 s rather than 0–30 s).
- **A new notification is due at once.** A notification with no retry since it was created or requeued is sent
  on the owner's next pass, whatever the row's `created_at` says: that is its writer's clock, and a writer whose
  clock runs ahead must not delay delivery on nodes whose clocks are right. Retry jitter is seeded from the random
  half of the attempt id (bytes 8–16), since the first half of a UUIDv7 is the same for attempts written in one
  millisecond. Cost: none.
- **Test sends reach disabled channels.** The dispatcher's `channel disabled` failure skips test notifications:
  testing a channel before enabling it is what a test send is for, and the API promises it. Cost: a disabled
  channel receives the test message someone explicitly asked for.
- **`node_notifiers` is a single-writer upsert.** Every other incident and notification table is insert-only; a
  node's `node_notifiers` row is replaced by that node alone, every minute, like its `nodes` row. Exactly one
  writer per row still holds. Cost: none.
- **Secret files** are read with the configuration's rule: surrounding ASCII whitespace is trimmed, and an empty
  file is refused. The webhook signing key is the trimmed content.
- **Maintenance windows report an effective lifecycle.** A window is `resolved` once its phase is `completed` or
  `cancelled`, with `resolved_at` at the end of the window or at the cancel's clock, and `open` before. It is
  computed when the incident is read, so the fold stays independent of time, and the `state` filter, the summary and
  `incident.changed` events all use it: no consumer has to special-case maintenance. Cost: a window's lifecycle, like
  its phase, depends on the reading node's clock, so two nodes whose clocks differ disagree about it for that long;
  and a window that starts or ends by the clock writes nothing, so no `incident.changed` announces it. A resolved
  window has no `resolved_by`.
- **`phase` without `state` spans every lifecycle.** Completed and cancelled windows are resolved, so with the
  default `state=open`, `phase=completed` would always be empty. An explicit `state` still applies. Cost: none.
- **Incidents are listed by `(opened_at, id)`, and cursors carry the opening time.** Ids and opening times disagree
  when a keyed creation is replayed on another node, so the id alone sorted some incidents out of time order. A
  cursor that carries the opening time continues on a node that has not replicated its incident yet. A cursor issued
  before (without the time) is placed by looking its incident up; when this node does not hold that incident, the
  answer is 400 "this cursor names an incident this node doesn't hold; restart the listing", not an empty last page.
  Cost: the default order is no longer id order, so a listing paged across the upgrade can show twice, or skip, an
  incident whose id and opening time disagree; and an old cursor can need a restart.
- **A listed incident's `message` follows its newest `opened`, `update` or `scheduled` event**, even when that event
  has no message. The latest word is the newest one, and a rescheduled window that says nothing new should not
  repeat its old message. Cost: a list can show no message where an older event had one (a reschedule without a
  message clears it).

## Alternatives considered

| Decision | Alternatives | Why this one |
|---|---|---|
| One owner per monitor (rendezvous) and append-only events | every node opens incidents and they are merged on read; a deterministic incident id from the outage | Duplicates only across a partition, merged after it. Merging on read gives one incident per node, always. A deterministic id needs nodes to agree on the outage start, which they do not. |
| Identity plus append-only events, folded | a mutable incident row | One writer per row (ADR-0004), and concurrent changes settle the same way everywhere. |
| Channels as config documents | a channels table with mutable rows | The same append-only pattern; status pages (Part B) reuse the tables. |
| Secrets by reference in node files | secrets in replicated rows, encrypted | Nothing to leak from a replica, a backup or the API. The cost: each delivering node needs the files. |
| Outbox rows with deterministic ids, any node repairs | send straight from the reconciler | A notification survives the death of the node that saw the event. |
| An owner per notification over able nodes | everyone sends and receivers deduplicate | One send in the common case. Slack and Discord cannot deduplicate. |

## Consequences

- **Delivery is at least once, never exactly once.** A notification can be delivered twice when:
  - a node crashes, or cannot write the attempt row, after the provider accepted the message;
  - a provider accepts the message but answers after the 10 s deadline, which is recorded as a retry;
  - the owner changes while a send is in flight (a node joins or leaves, or two nodes briefly see different
    liveness);
  - a partition splits the mesh: each side owns the notification, and both send;
  - a node restarts: for its first one or two heartbeat intervals (`mesh.heartbeat_interval_ms`, 5 s by default)
    it sees its peers as `unknown`, counts itself the only candidate, and sends every notification due in that window
    that it can deliver, as the real owner may too.

  Webhook receivers can drop repeats by `Idempotency-Key`, and mail systems by `Message-ID`. Slack and Discord have
  no deduplication, so a repeat shows twice.
- **The same change can be announced twice, under two ids.** Two nodes that both act as a monitor's owner can each
  write the same transition as an event of its own: after an owner change, before the new owner has read the old
  owner's rows (the two `confirmed`, or two `resolved`), and on the two sides of a partition. The fold applies the
  first and skips the second, but each author's outbox pass has already written rows for its own event, so
  receivers get two notifications with different ids that deduplication cannot catch. The cooldown suppresses a
  second `opened` for the same monitor and channel where one dispatcher sees both. A partition into three or more
  sides adds one case: as it heals in steps, two owners that see different canonical incidents can each merge the
  same announced duplicate, into different incidents, and each merge is announced as its recovery (`resolved`),
  under the merge rows' two ids.
- **A partition can open two incidents for one outage**, and both are notified as opened (the cooldown suppresses the
  second only where one dispatcher sees both). After the heal the duplicate is merged. The merge is notified as the
  duplicate's recovery (`resolved`, "Merged into incident …") when the duplicate's own events, the merges left out,
  leave it open: it was confirmed (so announced) and not resolved. A duplicate never confirmed, or already resolved
  on its side, gets nothing more. The merge row is stamped `opened_at + 1` of the duplicate and authored by the node
  that created it, so that node's author pass writes its outbox rows, and otherwise any node's repair pass does,
  within a minute; the dispatchers pick them up at their next full reread, within 5 minutes. The notification's
  `occurred_at` is that stamp, earlier than the duplicate's own `opened`. A duplicate opened more than 24 hours
  before the merge is outside the outbox window: its merge announces nothing. A resolve of the duplicate that
  replicates after the merge was announced gives a second `resolved`.
- **A restart can open a duplicate incident.** In the same window the restarted node owns every monitor. Its
  watcher's memory starts empty, so with `confirm_secs` and `resolve_secs` longer than the window (the defaults are
  60 s and 120 s) it confirms, resolves and reopens nothing then. But a monitor that goes down in that window can get
  a provisional incident from it and another from its real owner. The later one is merged as soon as a node that
  owns the monitor sees both, within seconds; with the default `confirm_secs` that is before it could be confirmed,
  so the duplicate is never announced.
- **A merge can take up to 5 minutes to show elsewhere after a long partition.** The merge row is stamped just after
  the duplicate's creation. When that is older than the 10-minute overlap, other nodes see it at their next full
  reload.
- **Incidents of deleted monitors stay open** until a person resolves them. The reconciler only looks at live
  monitors.
- **A requeued notification is picked up within about 5 minutes**, at the dispatcher's next full reread.
- **An outage that flaps faster than `confirm_secs` is never confirmed.** It shows as `down` in health, but it is not
  notified.
- **A node with notifications off delivers nothing and publishes no `node_notifiers` row.** A row it published
  earlier stops counting 5 minutes after its last change.
- **A channel hears only of events from its creation on**, and as it was configured when each event happened.
- **History is never deleted yet.** Incidents, incident events, outbox rows, attempts and channel document events
  are kept forever. Every node's incident projection holds every incident in memory and rereads all of them every
  5 minutes; the dispatcher rereads the last 7 days of outbox rows every 5 minutes. Memory and reload time grow with
  history until retention lands; retention (archiving or deleting resolved incidents and settled notifications past
  an age, without breaking the deterministic ids and the merge rule) is a follow-up. `incidents_of`, which the
  reconciler calls for every owned monitor on every evaluation, reads an index by monitor rather than every
  incident.
- **Payloads carry the monitor names the writing node knew.** Outbox rows are insert-only: once a notification's
  row exists, writing it again changes nothing. Two nodes that write it concurrently, with different names, end
  with one of the two payloads, the same on every node: Corrosion merges the rows column by column,
  deterministically.
