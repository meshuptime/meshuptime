# Live events

Every node streams what changes on it, health, incidents and its view of the mesh, to browsers and API clients over
Server-Sent Events: `GET /api/v1/events`. A client keeps one connection per node and gets an event when something it
shows changed, instead of polling. Decisions and alternatives: [ADR-0020](../adr/0020-event-streams-and-sdk.md). The
TypeScript SDK's subscriber implements the client side: [the TypeScript SDK](../guide/typescript-sdk.md).

## How it works

Each node runs one event hub. Its sources are:

| Source | Reads | Publishes |
|---|---|---|
| health | the health watcher's snapshot of every monitor, every `incidents.evaluate_ms` (2 s) | `monitor.health`, `monitor.removed`, `health.reload` |
| incidents | the incident projection's change feed (rows read every 2 s, plus this node's own writes) | `incident.changed`, `incidents.reload` |
| mesh | this node's mesh view, every second | `mesh.member`, `mesh.local` |
| status board | completed board passes, including time-driven announcement transitions | changes, removals and reloads for pages and announcements |

- **Only changes.** A source compares what it reads with what it last reported and publishes only differences, so a
  quiet mesh sends nothing but keep-alives.
- **Bursts of health changes.** When one snapshot changes more than 128 monitors, the health source publishes one
  `health.reload` instead of an event per monitor. A node that joins or leaves changes `counted` for every monitor it
  probes; at thousands of monitors, an event each would overflow every stream's queue at once (all of them would
  `resync` and reconnect together) and push most of the ring out.
- **No subscription per client.** Clients subscribe to the hub, not to Corrosion: a thousand open streams cost the
  node one watcher, one projection and one mesh view.
- **After a start.** The health and mesh sources start from nothing, so their first reads report every monitor and
  every peer once (more than 128 monitors: one `health.reload`). The incident source starts at the end of the
  projection's first full load and announces nothing that load read: the incidents a node finds when it starts are
  its state, not news.
- **Ids.** Each event has the id `<boot>-<seq>`: the node's boot id (new at every process start) and a sequence number
  that starts at 1 and only grows.
- **Ring.** The hub keeps the last 1024 events of this boot, for clients that reconnect.
- **Queues.** Each stream has its own queue of 256 events. Publishing never waits: a stream whose queue is full is
  dropped from the hub, gets `resync`, and ends. Other streams are not affected.

The events repeat only what the REST reads of the same topic show: no probe messages, no per-probe detail, no targets,
no secrets.

## The wire format

`GET /api/v1/events?topics=health,incidents,mesh` answers `200`, `Content-Type: text/event-stream`,
`Cache-Control: no-cache` and `X-Accel-Buffering: no`. Nothing compresses or buffers it: each frame is written when
it is produced.

```text
id: 0193f6a2-4c1e-7d2b-9a51-3c2f0e8b7a10-42
event: monitor.health
data: {"monitor_id":"…","name":"api","state":"down","counted":3,"failing":3,"at":"2027-01-15T08:00:00.000Z"}

: keep-alive

event: end
data: {}
```

- An event is `id:`, `event:` (its kind) and one line of compact JSON `data:`. JSON escapes line breaks, so `data` is
  always one line.
- A control event is `event:` and `data: {}`, without an id, so a client's last id stays that of the last real event.
- A comment, `: keep-alive`, goes out every `keepalive_secs` (15 s).

## Topics and permissions

| Topic | Needs | Kinds |
|---|---|---|
| `health` | `monitors:read` | `monitor.health`, `monitor.removed`, `health.reload` |
| `incidents` | `incidents:read` | `incident.changed`, `incidents.reload` |
| `mesh` | `mesh:read` | `mesh.member`, `mesh.local` |
| `status_pages` | `status_pages:read` | `status_page.changed`, `status_page.removed`, `status_pages.reload` |
| `announcements` | `announcements:read` | `announcement.changed`, `announcement.removed`, `announcements.reload` |

- `topics` is a comma-separated list. Without it, a stream gets every topic its caller may read.
- An unknown topic is a 400 `invalid-request`, a topic the caller may not read a 403 `forbidden` naming the scope,
  before anything is streamed.
- A browser session works (`EventSource` sends the cookie), and so does an API token with `Authorization: Bearer`
  (use a fetch-based client, such as the SDK: `EventSource` cannot set headers).
- The board's first complete pass is a baseline. Later passes emit changes; more than 128
  changes in one topic yield one reload. An uptime-only change does not trigger a page event.
  Anonymous visitors use a separate, [page-scoped public stream](status-pages.md).

## Event kinds

Each `data` is documented as a component schema in the OpenAPI document, so generated clients can type it. Fields are
named as in the REST reads of the same topic, and instants are RFC 3339 strings, as everywhere in the API.

| Kind | Schema | When | `data` |
|---|---|---|---|
| `monitor.health` | `HealthEvent` | a monitor's name, state, reason, counted or failing changed, or it appeared | `monitor_id`, `name`, `state`, `reason` (when `unknown`), `counted`, `failing`, `at` (when this node computed it) |
| `monitor.removed` | `MonitorRemovedEvent` | a monitor is no longer watched (deleted) | `monitor_id`, `at` |
| `health.reload` | `HealthReloadEvent` | one snapshot changed more than 128 monitors | `{}`: fetch `GET /api/v1/monitors/health` again |
| `incident.changed` | `IncidentChangedEvent` | an incident gained events, a note that leaves its state as it was included | `incident_id`, `kind`, `monitor_id` (automatic), `lifecycle`, `new_event_kinds` |
| `incidents.reload` | `IncidentsReloadEvent` | this node's hub missed incident changes (its feed lagged) | `{}`: fetch the incident list again |
| `mesh.member` | `MeshMemberEvent` | a peer's liveness changed, it appeared (`previous` null) or it left the view (`liveness` null) | `id` (the peer's node id), `name`, `region`, `liveness`, `previous` |
| `mesh.local` | `MeshLocalEvent` | this node's own storage reads started or stopped failing | `isolated` |
| `status_page.changed` | `StatusPageChangedEvent` | document version, status digest or overall state changed | `id`, `slug`, `public`, `overall`, `etag`, `at` |
| `announcement.changed` | `AnnouncementChangedEvent` | document version or computed state changed | `id`, `state`, `severity`, `at` |
| `status_page.removed`, `announcement.removed` | `StatusPageRemovedEvent`, `AnnouncementRemovedEvent` | document disappeared | `id`, `at` |
| `status_pages.reload`, `announcements.reload` | `StatusPagesReloadEvent`, `AnnouncementsReloadEvent` | many changes or source lag | `{}`: refetch the relevant views |

`incident.changed` says what to fetch, not the whole incident: read it with `GET /api/v1/incidents/{id}`.
`new_event_kinds` lists the kinds of the events it gained, each once, in fold order (all of its history when the
incident has just become readable on this node). Its `lifecycle` is the one the REST API reads at that moment: a
cancelled maintenance window is `resolved`.

On the incidents topic only written changes are events. A maintenance window that starts or ends by the clock writes nothing, so its phase
moves to `in_progress` or `completed` (and its lifecycle to `resolved`) without an `incident.changed`. A client that
shows phases reads them from the incident, or refreshes when a window's `starts_at` or `ends_at` passes.

## Control events

| Event | Meaning | What a client does |
|---|---|---|
| `resync` | events were missed: the `Last-Event-ID` is unknown, from another boot or no longer in the ring, or the client fell behind (its stream then ends) | refetch its snapshots, then go on (or reconnect, after a lag) |
| `end` | the stream reached its lifetime (`lifetime_secs`, 1 h), the node is shutting down, or the credential could not be checked (storage unavailable) | reconnect with its last id |
| `revoked` | the credential no longer authenticates, or no longer covers the topics, at a re-check (`recheck_secs`, 60 s) | stop; do not reconnect with that credential |

## Reconnecting

- Reconnect with the last `id` received, in `Last-Event-ID` (as `EventSource` does) or in `last_event_id` (the header
  wins).
- While the node still holds every later event (its last 1024, since it started), they are replayed first, in order,
  each once, then the stream goes on live.
- Otherwise the stream starts with `resync`.
- Ids belong to a node: after switching nodes, or after the node restarted, expect `resync`.
- Streams are not a durable log. Anything a client must not miss, it reads from the REST API after a `resync`.

The SDK's subscriber implements this contract, with backoff, jitter and `Retry-After`
([reconnect contract](../guide/typescript-sdk.md#reconnect-contract)).

## Limits and configuration

```toml
[streams]
max_streams = 1000     # streams this node serves at once (1-100000)
per_principal = 100    # streams one caller holds on this node (1-max_streams; unset: 100 or max_streams if lower)
lifetime_secs = 3600   # a stream ends with `end` after this long (60-86400)
keepalive_secs = 15    # a keep-alive comment this often (1-30)
recheck_secs = 60      # the credential is checked again this often (5-600)
```

Every key can also be set from the environment, as `MESHUPTIME__STREAMS__MAX_STREAMS=2000`.

- **Per node and per caller.** Beyond `max_streams` on the node, or `per_principal` for one caller, the answer is 429
  `too-many-streams` with `Retry-After: 10`. A caller is a principal: a user with all its sessions and API tokens
  together, or the bootstrap token. It is not 503: the deployed Caddy takes a node out of rotation for 30 s after three
  503s, for all its traffic.
- **Keep-alives.** Keep `keepalive_secs` well under the idle timeout of every proxy on the way, and under the SDK's
  60 s idle watchdog (hence at most 30).
- **Slots.** A stream holds its slots until it ends: at its lifetime, `revoked`, a `resync` after a lag, the client
  going away, or shutdown.
- **Stalled readers.** A client that stops reading fills the socket's buffers. The server then stops writing to it,
  and its lifetime and re-checks wait for the next write, so only the connection's end frees its slots. On Linux every
  API connection sets `TCP_USER_TIMEOUT` to 60 s, so the kernel closes a connection whose data stays unacknowledged,
  or unread behind a zero window, for a minute (Linux 5.11 or later for the zero window). Elsewhere the operating
  system's own timeouts apply, which can be far longer. The hub itself never waits for such a client: it drops its
  queue at 256 events.
- **Fixed.** The ring (1024 events) and the per-stream queue (256 events) are not configurable.

## Shutdown

At shutdown a node stops incidents and notifications, announces its departure while the API still answers, then ends
every open stream with `end` before HTTP requests drain, so streams do not hold the drain for its grace period and
clients reconnect to another node at once. A stream opened after that point ends as soon as it starts. The sources
stop with the node's background tasks.

## Metrics

- `meshuptime_event_streams`: streams subscribed to this node's hub
- `meshuptime_events_published_total{topic}`: events the hub published (`health`, `incidents`, `mesh`)
- `meshuptime_event_clients_lagged_total`: streams dropped because their queue was full (they were sent `resync`)
- `meshuptime_event_streams_refused_total{limit}`: streams refused with 429 (`node`: `max_streams`; `principal`:
  `per_principal`)

Each re-check also counts in `meshuptime_auth_requests_total`, like any authentication.
