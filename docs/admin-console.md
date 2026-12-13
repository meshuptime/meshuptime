# Admin console

The console (`apps/web`) is a React SPA. The root `compose.yaml` runs it against a one-node orchestrated mesh: a
`node` service (meshuptime supervising its own post-quantum Corrosion) and a `web` service (Caddy) that serves the SPA
and reverse-proxies `/api/*`, `/docs*`, `/openapi.json`, `/livez` and `/readyz` on one origin, so cookies, CSRF and
passkeys work without CORS.

## Run it

```sh
docker compose up --build -d     # the first build compiles meshuptime and Corrosion: slow, needs network
docker compose ps                # node healthy, web running
curl -s localhost:8080/api/v1/auth/config   # "setup_required":true on a fresh volume
```

Open <http://localhost:8080>.

## First run

No command is needed. On its first start the node generates a bootstrap token and logs it once, in its "bootstrap token
generated" line at INFO. A `log.filter` above `info` hides it. The log is JSON by default; read the `bootstrap_token` field:

```sh
docker compose logs --no-color node | grep -o '"bootstrap_token":"[^"]*"' | cut -d'"' -f4
```

Open `http://localhost:8080/setup` (the console sends you there from `/login` while no user has a passkey), enter the
token and a username, and register a passkey. Finishing the passkey signs you in and revokes the token.

The Tokens page lists active bootstrap tokens under the Bootstrap kind: `bootstrap (generated)` or
`bootstrap (file)`. Revoked bootstrap tokens are not listed.

- **Headless:** the same token is a bearer credential. Use it against the API to create users and cluster tokens, then
  revoke it with `DELETE /api/v1/tokens/{id}` (`GET /api/v1/tokens?kind=bootstrap` lists it).
- **Log gone, or no passkey yet and the token is lost:** set `auth.bootstrap_token_file` to a random file of at least 32
  bytes and restart, or use the CLI, which needs no token:

  ```sh
  docker compose exec node meshuptime users create-admin --username admin --config /etc/meshuptime/config.toml
  # enrollment token: mue_...
  ```

  Open `http://localhost:8080/enroll#token=<token>` and register a passkey. The CLI is also the recovery path for a lost
  administrator after setup.

Removing or replacing a token file does not revoke the old credential. A settled founder that lost only its database
does not generate a new token; it waits for a peer before provisioning a file. Recover a wiped mesh of one with the
CLI. See [ADR-0024](adr/0024-first-run-setup.md).

## Settings

Copy `.env.example` to `.env` to override. `WEB_PORT` (default 8080) is the host port, bound to 127.0.0.1; set it if
something else holds 8080, such as `.dev/run.sh` (or stop that first). The default `MU_ORIGINS` already includes
`http://localhost:<WEB_PORT>`; only if you override `MU_ORIGINS` do you need to add it yourself. Passkeys need
`MU_RP_ID` plus every browser origin in `MU_ORIGINS`.

`MU_SUBNET` and `MU_NODE_IP` set the compose network and the node's address on it. Set these only before the first
start. To change them later, run `docker compose down -v` first. This wipes the node's data, including users and
monitors. (The node's cluster identity and certificate are tied to the address it first started with; on an existing
volume it loops on "configuration refused" and stays unhealthy.)

**Running two copies side by side** (for example two git worktrees): set `COMPOSE_PROJECT_NAME` in each copy's `.env`
(it overrides the top-level `name:` and scopes containers, images, volumes and the network), plus a distinct `WEB_PORT`
and a distinct `MU_SUBNET` / `MU_NODE_IP`. Images are tagged `<project>-node` and `<project>-web`; they no longer use
the `meshuptime/node:dev` tag that `cargo xtask image` and the cluster tooling build.

## Pointing the console at your nodes

The browser talks to one origin only: the console's Caddy. Caddy proxies the API to whatever you configure. Set these
on the `web` service (in `.env`, or inline with `docker compose up -d --no-deps --force-recreate web`):

| Topology | Setting |
| --- | --- |
| The local compose node (default) | nothing (`MU_API_UPSTREAMS=node:8080`) |
| One remote node | `MU_API_UPSTREAMS=10.0.0.11:8080` |
| Several nodes | `MU_API_UPSTREAMS="10.0.0.11:8080 10.0.0.12:8080 10.0.0.13:8080"` |
| A DNS name with several A/AAAA records | `MU_API_DNS=meshuptime.internal.example.com` and `MU_API_PORT=8080` (re-resolved every 30 s; overrides the list). Needs at least two records: for one node use `MU_API_UPSTREAMS` |
| A load balancer or VIP | `MU_API_UPSTREAMS=https://lb.internal`: one entry; the balancer does the fan-out and **must keep a client on one node** (see below) |

A bare `host:port` is plain HTTP. For a TLS endpoint such as a balancer on 443, write `https://host` (Caddy then speaks
TLS to it; `lb.internal:443` would send plain HTTP to a TLS port). Keep plain-HTTP links on a private network.

**One upstream** (the default, a single remote node, or a balancer) is a plain proxy with no health checks and no
cookie. A node that is alive but not ready (it answers 503 on `/readyz`) stays reachable, so the console can still show
its health.

**Several upstreams** get these, via the `mu_lb` cookie and Caddy's checks:
- Caddy checks `GET /readyz` on each every 5 s (2 s timeout) and drops a failing node until it passes again; a node that
  fails a request also sits out for 30 s.
- A request is retried on another node only when no connection could be made, so a request that reached a node (a
  heartbeat ping, a write) never runs twice.
- Clients stick to one node through the `mu_lb` cookie (an HMAC keyed with `MU_LB_SECRET`, so it does not reveal node
  addresses; random per start unless you set it, which you should when running several `web` instances), so a passkey
  ceremony, whose state is in one node's memory, and a session's own writes stay together. When that node goes down
  the next request moves to another one; sessions are replicated, so the user stays signed in.

When every node drops out of the pool at once (a mesh-wide warm-up or an upgrade), every proxied path, `/readyz`
included, answers 503 until a node passes `/readyz` again, and up to 30 s after a failed request. Query a node directly at those times.

**DNS mode** has no active checks, because Caddy runs those only on static upstreams. A node is benched, for 30 s, only
after it fails a request or answers 503 three times within that window (`max_fails 3`, so the API's transient 503s, such
as `timeout` or `overloaded`, don't bench a node at once), and a client pinned to it moves to another node then. Until
then a node that is up but not ready still receives traffic; use a static list if you need active checks. DNS mode needs
at least two A/AAAA records: with one, a benched node leaves nothing to fall back to, so use `MU_API_UPSTREAMS` for a
single node.

**A load balancer in front of the nodes must provide affinity** (a client stays on one node). Otherwise passkey sign-in
fails about (N-1)/N of the time, because the ceremony state lives in one node's memory, and observations on the monitor
page come from mixed nodes. The Host header the console sends to a TLS balancer isn't configurable.

**Long-lived connections.** Each visible signed-in tab holds one Server-Sent Events stream (`GET /api/v1/events`, see
[Live updates](#live-updates)) open through Caddy and anything behind it. Every load balancer or proxy on that path must
allow for it:
- **Idle or read timeouts** (the longest gap between bytes): keep any at **60 s or more**. The node sends a keep-alive
  comment every 15 s and nothing else while nothing changes, so a quiet stream is idle for up to 15 s at a time, longer
  if the node or the network is slow.
- **A limit on a response's total duration**: **at least an hour**, the stream's lifetime (the node then ends it and
  the console reconnects). A shorter limit still works, but every cut is a reconnect and a refetch of the open views.
- **No buffering** of `text/event-stream` responses (the node sends `X-Accel-Buffering: no`). A buffering proxy looks
  like a stalled stream: the console drops it after 45 s of silence and falls back to polling.

The console's Caddy needs no change: it flushes event streams as they arrive, and the API is proxied uncompressed.
Behind a balancer that cuts the stream the console still works, but falls back to polling.

**Serve the console over HTTPS** (HTTP/2) if people keep several tabs open. Over plain HTTP/1.1, as in the quickstart
(`http://localhost:8080`), a browser allows six connections per host across all its tabs, and each visible tab's stream
holds one, so a handful of tabs can starve the API requests. A tab hidden for 45 s closes its stream (see below), which
limits this but does not remove it.

On remote nodes, add the console's address to `http.trusted_proxies`, or rate limits and logged client IPs collapse to
the proxy's address.

Why the browser must not call nodes directly: the session cookie is host-only (`__Host-`, `SameSite=Lax`), so it is
sent to exactly one host, and a passkey ceremony's begin and finish requests must reach the same node (affinity). One
console origin avoids both and needs no CORS.

Every browser origin must be in `auth.passkeys.origins` (`MU_ORIGINS` in this compose) on **every** node, because any
node may finish a ceremony; `MU_RP_ID` must match everywhere too.

**SPA on a CDN.** A CDN can host the static files (`apps/web/dist`) only if the same origin also routes `/api/*`,
`/docs*`, `/openapi.json`, `/livez` and `/readyz` to the console or to the API, because the SPA makes same-origin
requests with the session cookie. A separate API origin is not supported today: the SPA would need a configurable API
base and `credentials: 'include'`, plus CORS on the nodes.

To test the settings against a running stack: `deploy/web/test-upstreams.sh`.

## Live updates

The console follows the node's event stream (`GET /api/v1/events`), one stream per signed-in tab, for the topics the
session may read: monitor health (`monitors:read`), incidents and maintenance (`incidents:read`), mesh membership
(`mesh:read`), status pages (`status_pages:read`) and announcements (`announcements:read`).
A session that may read none of them opens no stream. An event only tells the console what changed; it
then refetches the affected views that are open from the API, so what you see is always what the REST reads return.
Refreshes run one round at a time: the first event refreshes at once, and what arrives meanwhile is one more round, at
least 2 s after the previous one finished (a round that has not finished in 30 s is given up, and the next one starts
its refetches again).

| Event | Refreshes |
| --- | --- |
| `monitor.health`, `monitor.removed`, `health.reload` (many monitors changed at once, for example a node joined or left) | monitor health (the list column and each monitor's card), the monitor summary, the monitor lists and details. The monitor-name lookup the incident views use is marked stale, and refetched when next used |
| `incident.changed`, `incidents.reload` | every incident view: incident and maintenance lists, details, both summaries, the Overview's newest open incidents and a monitor's incident section |
| `mesh.member`, `mesh.local` | the Mesh page, the Overview's mesh card and the Nodes pages (and the node names on monitor pages) |
| `status_page.changed`, `status_page.removed`, `status_pages.reload` | the status page list, details, preview data, summary and page picker |
| `announcement.changed`, `announcement.removed`, `announcements.reload` | announcement lists, detail, summary and the announcements shown on a page |
| `resync` (events were missed, or another node answered) | every view of every subscribed topic, including monitor observations, uptime, revisions and the name lookup |

The badge in the top bar, next to the serving node, says **Live** while the stream is open and **Polling** otherwise;
hover it for the reason (connecting, reconnecting, the node's stream limit, a tab that was in the background, or a
session that may not stream).

**Polling** is the fallback, and the safety net:
- Without the stream these poll every 10 s: monitor health (list column, each monitor's card) and the monitor summary,
  incident and maintenance lists and details, both summaries, the Overview's newest open incidents, nodes, the Mesh
  page and the Overview's mesh card, the status page and announcement summaries, system health, observations and
  the notification log. Uptime polls every 60 s.
- Some views never poll: the monitor list rows and a monitor's detail, the audit log, users, tokens and channels. They
  refresh after your own actions, on a live event where one covers them (the monitor list and detail, for health), and
  when the tab regains focus.
- While a topic is live, the views it covers re-check only once a minute. Data the events don't carry keeps the 10 s
  poll: the Mesh page and the Overview's mesh card (replication telemetry and peer readiness; the Nodes pages do follow
  the mesh topic), a monitor's own health card (per-probe verdicts), observations, system health and the notification
  log. Uptime stays at 60 s.
- A maintenance window that starts or ends by the clock sends no event, so a live list can show its new phase up to a
  minute late.

**Reconnecting.** The node ends a stream after an hour, or when it shuts down: the console reconnects after a short,
jittered delay and resumes from the last event it saw (the node replays what was missed, or answers `resync`). A stream
silent for 45 s (three missed keep-alives: a laptop that slept, a network change, a proxy that dropped or buffers it) is
treated as lost and reconnected, and so is a request that has no response headers after 15 s. A network failure backs
off up to a minute between attempts, and the browser coming back online retries at once. A node at its stream limit (429
`too-many-streams`, 100 per user per node by default) is retried after its `Retry-After`, which a tab shown again also
honours. Meanwhile pages poll every 10 s. When the credential is revoked or no longer covers the topics, the console
stops streaming and refreshes the session; a request the node rejects (400, for example a topic an older node does not
know) is not retried. Signing out closes the stream.

**Background tabs.** A hidden tab holds its refreshes until it is shown again, and after 45 s hidden it also closes its
stream. Showing it reconnects at once from the last event id, and the views refresh.

## Monitoring

The **Overview** puts monitor health and the latest open incidents first, followed by infrastructure, publishing,
and recent activity. Sections appear only when your account can read them. A fresh installation shows **Create
monitor** to operators with `monitors:write`. Monitor health separates reported failures from unknown health.
Open incidents highlight the reported impact counts; the rows link to their details and **Breakdown** expands the
open incident and maintenance counts.

The **Live** badge describes the event connection, not the freshness of every section. When a read fails, the
Overview marks any retained values **Stale** and shows when the console last fetched them. A failed first read
shows **unavailable**, not zero. The node ID in the top bar identifies the last node to respond, which may differ
from the node that supplied an earlier cached response.

If two nodes share a name, the console adds the last eight characters of their IDs to tell them apart. It shows
the full IDs if those endings also match. Check the full ID in the **Revoke** dialog before removing a member.
Replication lag is shown in milliseconds for values below one second. A dash means the node reported no sample.

Monitors are checked by the nodes the monitor's placement selects; each node records what it saw.

- **Observations** are the individual check results one node recorded: outcome (`up`, `down`, or `couldn't check`),
  latency, HTTP status and failure detail. The detail page shows them newest first, "as checked by node X". They come
  from the node the console is talking to, so a different upstream can show different rows. The line under the latency
  chart is the API's average and maximum over the last 24 hours of that node's hourly rollups; the plotted points are
  only the checks loaded so far.
- **Uptime** is that same node's ratio of `up` over `up + down` for the chosen window (the console offers 24h, 7d and 30d). A check the node
  couldn't run (a probe error) is counted separately and is not downtime. With no checks yet the card says so.
- **Health** is the mesh-wide verdict (`operational`, `down`, `unknown`, ...) combined from every checking node's
  latest verdicts under the monitor's **health policy**, as this node computes it. `unknown` carries a reason, for
   example not enough fresh verdicts. The list column follows [live updates](#live-updates) (or polls every 10 seconds
   without them); the Overview shows the API's own `by_health` counts from `GET /monitors/summary` (this node's view).
   Monitor name and health stay visible on narrow screens. **Config updated** is the configuration revision time,
   not the last time the check ran.
  The System panel's check-runner note is separate: it reflects `monitoring.status` (whether this node runs checks),
  not monitor health.
  With `status_pages:read` the Overview also shows a Status pages card (the API's `published`, `drafts`, `conflicted`, `max`
  and `by_overall` from `GET /status-pages/summary`; `by_overall` counts only pages this node has computed) and, with
  `announcements:read`, an Announcements card (active, scheduled and draft from `GET /announcements/summary`). Both
  reuse the list pages' summary queries, so a refresh of those keys updates them.
- **Health policy** (optional, per monitor): the rule for combining nodes (any, majority, all, or per region), `Fail
  after` and `Recover after` (consecutive failures or successes before the state flips; default 2 each), the minimum
  number of fresh verdicts, and the freshness window. With the defaults a new 10 s monitor reads `operational` after
  about two checks, so allow up to a minute.
- **Heartbeat monitors** don't probe anything; the job being monitored pings them. Use *Issue ping token* on the
  monitor, then copy the ping URL (`<origin>/api/v1/heartbeats/<token>`) from the dialog. It is shown once, and issuing
  a new token revokes the previous one once it replicates. POST to the URL at least once per interval plus grace period or
  the monitor fails. Any node serves the ping.

**Internal targets.** By default probes refuse loopback, private, link-local and cloud-metadata addresses. Without
that, anyone who can create a monitor could make a node probe services that only the node can reach (SSRF). A monitor
aimed at such an address shows `unknown` with the reason "probe errors". To monitor internal targets on purpose, an
operator allows specific ranges: `[monitoring] allow_targets = ["10.0.0.0/8"]` in the node's config, or
`MESHUPTIME__MONITORING__ALLOW_TARGETS=10.0.0.0/8,192.168.0.0/16` (comma-separated CIDRs). Keep the list as narrow as
the targets need.

## Incidents, maintenance and notifications

These views need `incidents:read` (Incidents, Maintenance) or `notifications:read` (Channels, Notification log); each
action needs the matching `:write` scope. A page whose scope the session lacks is not in the sidebar. Everything here is
read from the node the console is talking to, and writes replicate to the other nodes asynchronously, so a just-created
item can briefly be missing (a 404) on another node; the detail pages retry for a moment.

### Incidents

*Incidents* lists incidents with filters for state (open by default, resolved, all), kind (`auto`, `manual`,
`maintenance`) and monitor. The console asks the API for newest first (by opening time, then id), so the latest
are on the first page. A maintenance window shows its phase (scheduled, in progress, completed or cancelled) and
its window instead of a lifecycle. Automatic incidents are opened by a node when a monitor's health goes down and
carry no title, so the console shows the monitor's name. A *provisional* incident has been detected but not yet
confirmed; an outage is confirmed (and notified) only once it has lasted `incidents.confirm_secs`.

The list keeps impact and time since opening in view on phones. **Back to incidents** on the detail page returns
to the filters used to open it.

An incident's page shows its monitors, who acknowledged it and when, and a timeline of events, oldest first. With
`incidents:write` you can:

- **Open incident** (on the list): a manual incident with a title, an impact (minor, major, critical), the affected
  monitors and an optional message.
- **Acknowledge**, **Post update** (a progress of investigating, identified or monitoring plus a message, optionally a
  new impact or a changed set of monitors), **Resolve** and **Reopen** (each with an optional note).

**Acknowledge** is the primary action until someone acknowledges the incident. **Post update** takes its place;
**Resolve** remains available throughout.

If an action is no longer possible (someone else resolved the incident first, say) the console says so and refreshes
the incident instead of showing an error. Maintenance windows also appear in this list, but are managed under
Maintenance.

The summary's kind counts (`auto`, `manual`, `maintenance`) are the API's own, so open incidents can be told from
maintenance windows that have not ended; the console never adds or subtracts them. Both the incident and maintenance
lists and the notification log are newest first. Live updates add new rows to the incident and maintenance lists
without a reload; the notification log is not covered by the stream and polls every 10 s.

A monitor's page shows this node's incident counts for that monitor (open by impact and by kind, maintenance scheduled
and in progress), its latest five incidents, and its scheduled or in-progress maintenance windows, all from the API,
and links to the incident list and to the maintenance list filtered to that monitor. The console shows only what the
API returns. The Overview shows the incident summary (open total by impact and by kind, maintenance scheduled and in
progress; this node's view) and the three newest open incidents, all from the API.

### Maintenance

*Maintenance* lists maintenance windows of every phase (scheduled, in progress, completed, cancelled). While a window
is in progress its monitors read as maintenance and open no automatic incidents. With `incidents:write` you can
**Schedule maintenance** (a title, the monitors, a start and an end, and an optional message), **Edit** a window that
has not ended (the API replaces every field, so the form always sends all of them) and **Cancel** it, which ends it
now. Times are entered in your local time, shown with the UTC instant on hover, and stored as UTC; the end must be in the future (an
in-progress window keeps its past start) and a window spans at most 30 days. A window that ended or was cancelled while you were looking at it cannot be
changed: the console says so and refreshes.

### Notification channels

A channel says where notifications go, for which events, and for which monitors. Four kinds:

| Kind | Target | Secret |
| --- | --- | --- |
| Webhook | an http(s) URL, which is stored and shown (so it must not hold credentials) | optional signing secret **name**: requests are signed (HMAC-SHA256) with it |
| Slack | none stored | the **name** of the secret holding the webhook URL |
| Discord | none stored | the **name** of the secret holding the webhook URL |
| Email | one to ten recipients | none (the sending node needs SMTP) |

Events are `opened`, `resolved`, `reopened`, `acknowledged`, `updated` and `maintenance`; a new channel defaults to
the first three plus `maintenance`. Monitors are all, or a chosen set. **Send test** on a channel's page queues a test
notification; it shows up in the notification log, never in an incident.

**How secrets work.** Channels are replicated to every node, so they can never hold a secret value. A Slack or Discord
channel, or a webhook's signing key, instead names a secret (`^[a-z0-9][a-z0-9_-]{0,63}$`), and each node that delivers
the channel holds the value itself. An operator sets this in the node's configuration, under `[notifications.secrets]`:
each entry maps a name to a file on that node whose contents are the secret.

```toml
[notifications.secrets]
ops-slack = "/run/secrets/ops-slack-webhook"   # a file holding the webhook URL
```

The shipped single-node compose config sets none, so add the table (and mount the files) before using Slack, Discord or
signed webhooks. Email needs a `[notifications.smtp]` table instead (`host`, `from`, optional `port`, `security`,
`username` and `password_file`). The console never asks for, shows or stores a secret value. Each node publishes the
names it holds, and a channel's **Deliverable by** column lists the nodes that can deliver it right now; a channel no
node can deliver says why ("Not deliverable yet") and its notifications wait. Notification delivery can be turned off
per node (`notifications.enabled = false`), and `notifications.cooldown_secs` (default 300) suppresses a repeated
`opened` notification for the same monitor and channel.

### Notification log

*Notification log* lists the notifications from the last 7 days, filtered by state (`pending`, `delivered`, `failed`,
`dead`, `suppressed`) and channel. The log is newest first and can also be filtered by event (`on`: `opened`,
`resolved`, `reopened`, `acknowledged`, `updated`, `maintenance` or `test`); a channel's *Send test* links to its
tests. A row shows its attempts, when a pending one is next due, what the latest attempt reported, and the incident it
belongs to (a test has none). With `notifications:write`, **Retry** requeues a `failed` or `dead` notification; if it
is no longer retryable the console says so and refreshes. A state is whatever the server reports: `delivered` means a
node handed it over, not that anyone read it.

### Audit log

*Audit log* (`audit:read`) lists account and user events, newest first. Actors and targets are shown by their current
name, which the API resolves when the log is read (`actor_label`, `target.label`), with the raw id beside it. A name is
a current one, not what it was at the time: a renamed user shows the new name. It is absent, and only the id shows,
for callers without `users:read` (usernames and passkey names) or `tokens:read` (token names), and once the actor or
target is deleted or erased. The console does no lookups of its own.

## Status pages and announcements

A *status page* is a public summary of chosen monitors, under names you pick. The console configures and previews
pages and announcements. Enable a full node's [public listener](architecture/status-pages.md) to serve
published pages. The console can preview a page even when the public listener is disabled.

### Status pages

*Status pages* (`status_pages:read` to see, `status_pages:write` to change) lists pages with a summary strip (total,
published, drafts, conflicted, with problems, the limit, and a count per overall state) and filters for status,
conflicts, overall state and a text search on slug or title. A page has:

- a **slug**, its path (`/slug`), unique among all pages, drafts included; a few words are reserved (`api`, `admin`,
  ...), and the form says so before the API does;
- a **title**, an optional **description** (line breaks allowed) and an optional **home URL** (http or https);
- **uptime days** (0 hides the uptime bars; blank means the default of 90);
- up to five **domains**, hostnames that serve the page at `/`;
- **sections**, each with one or more **components**: a monitor and the name visitors see for it (it starts as the
  monitor's own name). A monitor appears once per page. The order you give is the order shown.
- **Published** or **Draft**. A draft is never served; publishing is the same form with the box ticked.

The detail page shows the page, where it will be served (its path and domains), its size ("N of M bytes": a page has
a size limit, and a form over it shows "The page is too big"), its **problems** (a missing monitor, for example,
shown as the API words them) and its **conflicts**.

*Conflicts*: slugs and domains are claimed first come, first served. When another page owns a slug or domain you
asked for, the API refuses the save with a conflict and the form shows the message on that field; a page that has
lost part of its address to another (after a replication race) shows a notice naming what it lost and linking to the
page that owns it.

*Previews* never change anything. On the detail page, "What the public page shows now (preview)" is the public
summary as the API computes it from what is saved: title, sections and component states, active incidents and
maintenance, and the announcements shown. In the edit form, "Preview changes" computes the same summary from the
values currently in the form, unsaved, so you can see a title, a section or a component change before you save it.
Cancel and nothing was written.

*Rendered preview*: below the page details, the detail page frames the real page, as the public listener would
render it now in this node's theme, under a "Preview — not published" banner (`GET /api/v1/status-pages/{id}/preview.html`,
`status_pages:read`). It works for drafts and conflicted pages alike. The preview is loaded from the console's own
origin; the framed document runs no script and gets an opaque origin. "Refresh preview" asks for it again, and "Open preview in a new tab" shows it alone.
The JSON summary stays under it.

*Public link*: where the API gives a page's full link (`urls.default`, built from the node's `status_pages.public_url`),
the detail page and the list's slug column link to it, and each domain is a link too. When the nodes have no public
host configured the API answers `null`: the console then shows only the path and domains, with a note that the full
link appears once the nodes are configured with a public host. It never builds a link of its own. A draft's link and
domains carry the hint "(served once published)", and so does any claim the page has lost to another page ("(another
page holds this)"); the links themselves stay as the API gives them.

*Live state* is the board's own count for the page: the overall state (operational, degraded, partial outage, major
outage, maintenance, unknown), component counts and active incidents, maintenance and announcements. The nodes
compute it within about a second of a write; until then the page shows "Computing…" while the board catches up, and
"Not computed yet" once the bounded wait is over (the list shows the same in its Overall column). That is the API's honest answer, not an error.

### Announcements

*Announcements* (`announcements:read`, `announcements:write`) are notices shown on status pages. An announcement has
a title, a plain-text body (line breaks are kept; nothing is parsed or linked), a **severity** (info, warning or
critical), the pages it is **shown on** (all pages, including ones created later, or up to 20 chosen ones), an
optional **window** (starts and ends, at most a year long) and **Published**. Choosing pages needs
`status_pages:read`; without it an announcement can only be shown on all pages or keep the pages it has.

The **state** (draft, scheduled, active, expired) is computed by the server from the published box and the window; the
console never works it out from the dates. **Expire** ends an announcement now (it stays in the list as expired);
delete removes it for good. A page's detail lists the announcements scoped to it, and the Announcements list can be
filtered to one page.

*Notify* sends a notification once, when the announcement is first published; edits do not send it again. The detail
shows "Notified at publication" with the time the server did so, or says why it has not (Notify is off, it is not
published yet, or Notify was turned on after publication). Deliveries go through notification channels that
subscribe to the `announcement` event (a channel's monitor selection does not apply to announcements) and appear in
the notification log, which can be filtered to one announcement (`/notifications?announcement=<id>`) and links each
row back to it.

*API tokens* (`tokens:read`) shows each token's owner by name, with the raw id beneath it.

## End-to-end tests

To check console layouts without a running mesh, start `pnpm dev` in `apps/web`. In another terminal in the same
directory, run `E2E_BASE_URL=http://localhost:5173 pnpm exec playwright test e2e/layout.spec.ts`. These browser
tests supply their own API responses, including long fractional lag and same-name peers.

The other specs in `apps/web/e2e` run against the live compose stack. `incidents.spec.ts` drives the incident, maintenance, channel and notification-log views end to end: it opens,
updates, acknowledges, resolves and reopens a manual incident, schedules and cancels a window, and sends a test through
an email channel to `ops@example.invalid` (it asserts the notification appears in the log, never that it was
delivered). Incidents can't be deleted, so it resolves its incident and cancels its window, which remain in history; it
deletes its channel and monitor. It also checks that lists are newest first (this run's rows are on the first page),
that the Overview and the monitor page show its incident, and that an incident opened through the API in a second
request appears on the open incidents list within 5 seconds while the top bar says Live, which proves the event stream
(polling is a minute while live) and that Caddy streams it. `admin.spec.ts` also checks the audit log's actor name.
`status-pages.spec.ts` drives the status page and announcement views: it creates a draft page over its own monitor,
publishes it with a domain, checks that a second page with the same slug is refused on the slug field, shows the
preview and "Preview changes" (the title change is never saved), accepts either a live state or "Computing…" / "Not computed yet",
and creates, expires and notifies announcements through an email channel subscribed only to `announcement` (it
asserts "Notified at publication" and a log row, never delivery). It deletes everything it creates and needs a node
with the status page API.
`monitoring.spec.ts` monitors the node's own `http://127.0.0.1:8080/livez`, so start the stack with the e2e-only
override that allows loopback targets (never use it in production), then run the tests from `apps/web`:

```sh
docker compose -f compose.yaml -f deploy/compose/e2e.override.yaml up -d --build
cd apps/web
E2E_BASE_URL=http://localhost:8081 pnpm e2e     # use the host port from WEB_PORT (default 8080)
```

`setup.spec.ts` drives the no-CLI first-run setup and so needs a FRESH stack where setup is still required; it
skips unless `E2E_SETUP_TOKEN` is set, and skips if the stack is already set up. Run it alone, first, on a fresh
isolated project (the other specs assume an already set-up stack). Read the token from the node's log without echoing
it, so it stays out of shell history and the terminal:

```sh
export COMPOSE_PROJECT_NAME=mu-e2e-setup WEB_PORT=8082
docker compose up -d --build
export E2E_SETUP_TOKEN=$(docker compose logs --no-color node | grep -o '"bootstrap_token":"[^"]*"' | head -n1 | cut -d'"' -f4)
cd apps/web
E2E_BASE_URL=http://localhost:8082 pnpm exec playwright test e2e/setup.spec.ts
```

(If your log format quotes the field or colours it, adjust the `sed` pattern; check with
`docker compose logs node | grep -c "bootstrap token generated"`, never print the token itself.) The spec turns
traces, screenshots and video off, since a trace would capture the Authorization header, and never prints the token.

Without the override the monitoring spec fails with "the node refused the loopback target".
With a non-default `WEB_PORT`, `MU_ORIGINS` must include that origin or passkeys fail; compose defaults it to follow
`WEB_PORT`, so this matters only if you override `MU_ORIGINS`. The monitoring spec deletes the monitors it creates even
when it fails, and runs with traces and screenshots off because the heartbeat dialog shows a live ping token.

## Developing the SPA against the stack

```sh
cd apps/web
MU_API=http://localhost:8080 pnpm dev    # http://localhost:5173 is already in the default MU_ORIGINS
```

## Over a tailnet

Serve the stack over HTTPS and tell the node its public name:

```sh
tailscale serve --bg 8080
MU_RP_ID=<host>.<tailnet>.ts.net \
MU_ORIGINS=https://<host>.<tailnet>.ts.net \
MU_COOKIE_SECURE=true \
docker compose up -d
```

Plain-HTTP origins are accepted only for localhost, and then `MU_COOKIE_SECURE` must stay false.

Changing `MU_RP_ID` makes every existing passkey unusable (a passkey is bound to the relying-party ID it was created
for), so each user needs a new enrollment link afterwards.

## Stop

```sh
docker compose down       # keeps the data volume
docker compose down -v    # also wipes it (the cluster, users and passkeys)
```
