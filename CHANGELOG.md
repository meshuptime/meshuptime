# Changelog

All notable changes to this project are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Changed

- Public status pages highlight active incidents and maintenance, with expandable updates,
  mobile-friendly uptime charts and daily history available by keyboard or touch.
  The footer links to [meshuptime](https://www.meshuptime.dev/).
- The web image builds Caddy with `golang.org/x/net` v0.64.0 (CVE-2026-97044 and
  CVE-2026-97047). The standalone Corrosion image upgrades Debian's `login.defs` and
  `passwd` packages (CVE-2026-150246).

- Release tags publish Linux amd64 and arm64 images to GHCR and a matching digest-pinned Helm chart.
  Releases check all five version tags against the published digests without a registry login before native pulls.
  [GitHub Releases](https://github.com/meshuptime/meshuptime/releases) lists the published versions.
- Updated the SMTP and passkey dependency lockfile to the patched `lettre` and `p521` releases.
- The web image builds Caddy with `klauspost/compress` v1.20.2, fixing CVE-2026-116591.

- The admin console keeps monitor health and incident impact visible on phones. Incident details prioritize
  acknowledgement, then updates, and link back to the filters that opened them. Overview leads with reported health
  and incident impact rather than totals alone.

- The admin console groups navigation by task and uses a common page header, neutral themes, and a compact
  sidebar. Nodes keeps the last known data visible after a failed refresh and distinguishes that from an
  unavailable list, an empty mesh, or a missing node.

### Added

- The OpenTofu provider has a versioned release packager for Linux, macOS, and Windows.
  CI installs a packaged provider in a clean OpenTofu workspace and loads its schema.

- Public status pages now serve RSS and Atom feeds, page-scoped incident details and live
  updates. A domain-check endpoint lets a proxy admit certificates only for published domains
  and configured hosts. Compose exposes the public listener on loopback port 8081 by default.
- The authenticated event stream and TypeScript SDK support `status_pages` and `announcements`,
  including scheduled announcement transitions. See [operating public status pages](docs/architecture/status-pages.md).
- The console previews the themed public page, displays server-computed Overview counts and refreshes authorized
  views when mesh events arrive. See [the console guide](docs/admin-console.md).
- `GET /api/v1/system` reports the cluster ID. Optional OTLP/HTTP export sends the matched route, method and
  numeric status without sending request paths, headers or local log messages.
- `[http.principal_rate_limit]` optionally caps authenticated API requests per caller and node. A user's sessions
  and personal tokens share a budget. Requests above it receive `429` and `Retry-After`.

- **Persistence foundation:**
  - typed Corrosion client;
  - replicated schema with linting and compatibility checks;
  - monitor and node repositories;
  - mesh identity, heartbeats, liveness and readiness;
  - API skeleton with OpenAPI.
- **Authentication:**
  - users with roles;
  - passkey sign-in;
  - browser sessions with CSRF protection;
  - scoped API tokens, enrollment links, an audit log and rate limits.
- **First-run setup (ADR-0024):** `POST /api/v1/setup` starts the first administrator's passkey enrollment for the
  console's `/setup` flow. A full-admin `kind: bootstrap` credential is replicated and revocable. Supply a random
  token file, or let the founding node generate and log a token once. Schema 8 adds `credential_marks` so a
  revocation survives an insert on another node.
- **Post-quantum gossip transport (Phase 0, ADR-0016):**
  - Corrosion v1.0.0 patched for X25519MLKEM768 and ML-DSA-65, built reproducibly by
    `cargo xtask corrosion build-patched`;
  - the `meshuptime-pqtls` crate: policy, ML-DSA PKI, handshake probes, an activation gate and on-wire inspection;
  - live tests on real Corrosion processes.
- **Mesh orchestration (ADR-0017):**
  - `meshuptime init`, `node enroll` and `join`: one-time enrollment packages; every node generates its own
    ML-DSA-65 key, and members that are not authorities relay enrollment to one;
  - each full member supervises its own post-quantum Corrosion agent: adoption after a crash, rate-limited restarts,
    backoff and rollback to the last good configuration, and an activation gate on every start;
  - certificate renewal, permanent revocation enforced by signed CRLs (Corrosion patch 0002), and
    `authority export|import`;
  - API and worker members that hold no database replica;
  - `/api/v1/mesh` membership views and admin endpoints (`mesh:write`);
  - an all-in-one node image, a Compose mesh, distributed tests and benchmarks.
- **Monitoring engine (ADR-0018):**
  - HTTP, TCP, DNS and TLS checks and heartbeat monitors, under a target policy that keeps probes off internal
    networks unless `monitoring.allow_targets` opens them;
  - bounded scheduling (global and per-target limits, deadlines, jitter) with deterministic assignment for the
    `all_eligible`, `regions` and `replicated` policies;
  - node-local history with hourly rollups and retention; per-node verdicts replicated, health computed on read;
  - `GET /api/v1/monitors/{id}/health`, `/monitors/health`, `/observations`, `/uptime`, heartbeat tokens and
    `/api/v1/heartbeats/{token}`; monitors gain a `health` policy and HTTP `expect_headers`.
- **Incidents and notifications (ADR-0019):**
  - automatic incidents: every node evaluates health, one owner per monitor opens, confirms (after
    `incidents.confirm_secs` of continuous down), resolves and reopens them, and duplicates opened on two sides of a
    partition are merged after the heal;
  - manual incidents with updates, acknowledgement, resolve and reopen; maintenance windows, which put their
    monitors in the `maintenance` health state;
  - notification channels (signed webhooks, Slack, Discord, email) whose secrets stay in files on the delivering
    nodes (`[notifications.secrets]`, `[notifications.smtp]`);
  - a replicated outbox delivered at least once by one owner per notification, with retries, backoff, dead letters,
    rate limits, cooldowns and recovery notifications; `Idempotency-Key` and `Message-ID` for deduplication;
  - `/api/v1/incidents`, `/api/v1/maintenance`, `/api/v1/notification-channels` and `/api/v1/notifications`, with
    the scopes `incidents:*`, `notifications:*` and `status_pages:*`;
  - the `[incidents]` and `[notifications]` configuration sections, and incident and notification metrics.
- **Live events and the TypeScript SDK (ADR-0020):**
  - `GET /api/v1/events`: Server-Sent Events of health (`monitor.health`, `monitor.removed`, `health.reload`),
    incident (`incident.changed`, `incidents.reload`) and mesh (`mesh.member`, `mesh.local`) changes, from one event
    hub per node; each topic needs its read scope; payloads use the REST reads' field names and RFC 3339 instants;
  - a health evaluation that changes more than 128 monitors is announced as one `health.reload` instead of an event
    per monitor;
  - `Last-Event-ID` replays missed events from a ring of the node's last 1024, otherwise `resync`; a client that
    falls behind its queue of 256 gets `resync` and its stream ends;
  - streams end with `revoked` when their credential is revoked (checked every minute), with `end` after their
    lifetime and at shutdown;
  - the `[streams]` configuration section: at most 1000 streams per node and 100 per caller (or `max_streams`, if
    lower) by default, beyond which the answer is 429 `too-many-streams`; on Linux, API connections drop a peer that
    stalls for a minute;
  - `@meshuptime/sdk` (`sdk/typescript`): a typed client generated from the OpenAPI document, Problem Details
    errors, a paginator and an event-stream subscriber that reconnects with `Last-Event-ID` and jittered backoff
    (the first reconnect after 1-2 s); guide: `docs/guide/typescript-sdk.md`.
- **Status pages, the admin API:**
  - `/api/v1/status-pages` (create, list, get, replace, delete) and `GET /api/v1/status-pages/summary`, under
    `status_pages:read|write`. A page is one replicated config document of at most 4096 bytes: slug, title,
    description, home URL, draft or published, uptime days, up to 5 custom domains, up to 20 sections and 50
    components;
  - writes report every violation at once with its path (`page`, with the page's size, when it is too big), refuse
    unknown monitors, answer 409 `slug-taken` or `domain-taken` naming the value and 409 `limit-reached` past 200
    pages, and take `If-Match` and `Idempotency-Key` as channels do;
  - the server computes what the console shows: public component ids, monitor names (with `monitors:read`),
    conflicts after a partition (the page created first owns a contested slug or domain, and keeps it when it is
    edited), `monitor-missing` problems, the document's size and the public URLs. Lists filter by `public`,
    `conflicted`, `problems` and `q` and sort by slug, title or update time, with cursors bound to their sort and
    order; the summary counts pages and reports the cap;
  - documents are read through per-type heads (O(documents) rows), so an id of another document type is 404;
  - the page schema lists the reserved slugs (`x-reserved-slugs`) and the shape of a domain (`pattern`);
  - the public listener serves published pages, their feeds and live updates; its domain check lets a proxy
    verify a requested hostname.
- **Announcements, the admin API (same design, section D5):**
  - `/api/v1/announcements` (create, list, get, replace, delete), `GET /api/v1/announcements/summary[?page=]` and
    `POST /api/v1/announcements/{id}/expire`, under the new scopes `announcements:read|write` (viewers read, editors
    write; an API token minted with them does not authenticate on a node that predates them, so upgrade every node
    first). An announcement is a replicated config document of at most 4096 bytes: title, body, severity, `all` pages
    or up to 20 live ones, a draft or published flag, an optional window and a `notify` flag;
  - the server computes what the console shows: the state at read time (`draft`, `scheduled`, `active`, `expired`),
    page labels (with `status_pages:read`; `[]` for `all`), `page-missing` problems, the cap (500) in the summary,
    and the filters (`state`, `page`) and the order (`newest` or `oldest`, with cursors bound to it) of the list;
  - `expire` ends an announcement now by the server's clock and clears a start that would leave no valid window;
    a draft or an expired announcement is 409 `announcement-not-live`;
  - violations name `starts_at` and `ends_at`, and `pages.N` for an unknown page; the cap applies to creating
    only, so a replay, an edit and an expiry still work at or above it;
  - an id of another document type is 404 on every route, and a keyed create refuses an id another type holds;
    one write lock per store and document type, however many services are built over it.
- **Announcement notifications (same design, section D6; schema 7):**
  - an announcement's first publication with `notify` on (the first `set`, in replicated order, that is published
    with `notify` after an unpublished or absent one) notifies the channels that opt in with the new event
    `announcement`. It is not a default event, and a channel's `monitors` do not narrow it. Edits, and turning
    `notify` on after publication, never notify again;
  - one outbox row per opted-in channel, routed by the channel as it was at the publication, with an id derived from
    the publication event and the channel and a payload rendered from that event (`Announcement: {title}`; the body,
    its severity and its window), so every node writes the same row; the author writes them at once, any other node
    a minute later if they are missing, within 24 hours; delivery is the outbox's, at least once;
  - webhooks receive `event: "announcement.published"` with `announcement_id`; Slack, Discord and email show the
    title, the body, the severity and the window;
  - `GET /api/v1/notifications?announcement=<id>`, `announcement_id` on notifications, `announcement` among the
    events of notifications and channels, and `notified_at` on announcements (the publication's time, derived from
    the announcement's history; `null` when it has not notified);
  - schema 7 adds `notification_outbox.announcement_id`, which the new build writes on every outbox row. The node
    image bundles the schema with the binary, so a single `helm upgrade` (or a compose image bump) rolls both
    together. Notifications written by upgraded members during the roll stay unapplied on members not yet upgraded
    until those restart (our reading of upstream #620), so incident notifications owned by an older member wait for
    it to roll. Roll promptly, or build a schema-first image (old binary, new schema) and roll it first. Add
    `announcement` to channels once every node runs the build (`docs/architecture/schema-rollout.md`).
- **Status pages, the public summary and the board (same design, sections D10–D13, D23):**
  - each page's public summary: overall, section and component states (from health, raised by open
    manual incidents), the incidents it shows (confirmed automatic and manual ones on its monitors, not
    merged: open, and resolved within 14 days, with up to 20 updates and the page's own component names),
    maintenance in progress and starting within 7 days, its active announcements, and uptime bars computed
    from the replicated incident history (confirmed outages and manual major or critical impact,
    maintenance removed), so every node with the same rows, health and clock serves the same bytes; it
    carries display names and published text only, with RFC 3339 times and a `status_etag` that ignores
    the bars;
  - every node keeps a catalog of live pages and announcements (a count probe every 5 s; heads reloaded
    on a change, after a local write, and every 5 minutes) and a board of per-page snapshots, recomputed on
    a change of health, incidents or catalog and every 15 s, at most once a second; metrics
    `meshuptime_status_board_recompute_seconds` and `meshuptime_status_pages{state}`;
  - `GET /api/v1/status-pages/{id}/preview` (the summary a page serves now, drafts included) and
    `POST /api/v1/status-pages/preview[?id=]` (an unsaved page's summary, problems, size and the claims
    that would clash; validated like a create, never written, no cap);
  - `live` on pages and list items (the board's state of the page: overall, component counts, what it
    lists, its ETags; `null` until computed), `by_overall` in the summary, and `overall=` on the list;
  - 409 `slug-taken` and `domain-taken` bodies list every clashing value in `conflicts`
    (`[{path, value}]`, `path` `slug` or `domains.N`).
- **Status pages, the public listener (same design, sections D14–D19, D23–D25):**
  - a new crate, `meshuptime-public-web`, on its own listener, `status_pages.listen` (`0.0.0.0:8081`), opened only
    where `status_pages.enabled` is set (off by default: an upgrade opens no new port). It serves published pages
    as server-rendered HTML at `/{slug}` on default hosts (`status_pages.hosts`; any host when empty;
    `status_pages.default_page` at `/`) and at `/` on their own domains, their `summary.json` (the board's bytes,
    CORS `*`), the theme's assets at `/_assets/{version}/{file}` and `/_readyz` (ready once this node is and its
    board has computed);
  - drafts, unknown pages, conflict losers and their domains all get the same 404 (status, body and headers,
    apart from `Date` and `X-Request-Id`); responses carry no node header, fixed error bodies (problem documents
    on JSON routes, the theme's error page otherwise), the CSP `default-src 'none'; style-src 'self'; img-src 'self'
    data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'` and the security headers; only `GET` and
    `HEAD` are served (405);
  - caching: weak ETags with `If-None-Match` and 304, `public, max-age=30, stale-while-revalidate=60,
    stale-if-error=600` on pages and JSON (configurable), a year on fingerprinted assets, 10 s on 404s, `no-store`
    on 429, 503 and `/_readyz`; gzip and Brotli; rendered pages kept in a 32 MiB LRU;
  - limits: per client address (an IPv4 address or an IPv6 /64) 600 requests a minute with a burst of 200
    (`status_pages.rate_limit`), the client named by `X-Forwarded-For` only from `status_pages.trusted_proxies`
    (`X-Forwarded-Host` is never read); 256 requests in flight (`max_concurrency`; beyond, 503 `overloaded`) and a
    10 s timeout; it drains with the API at shutdown;
  - the theme: an embedded default branded from `site/` (the mark, the favicon and the brand colours; light and
    dark; states in words as well as colour; no script) and an override directory, `status_pages.theme_dir`
    (`templates/` and `assets/`; no JavaScript, dotfiles or symlinks; at most 200 files, 2 MiB each, 10 MiB in all),
    rendered by minijinja with HTML escaping for every template, strict undefined values and a fuel bound, and
    validated at startup on every node, against the largest page the summary's bounds allow too: a theme that does
    not load stops startup, naming the file and the line; a page the theme fails to render answers the fixed 500
    from one render until its summary changes;
  - `GET /api/v1/status-pages/{id}/preview.html` (`status_pages:read`): the page in this node's theme under a
    "Preview — not published" banner, framable from the same origin only, with its assets at the public
    `GET /api/v1/status-pages/assets/{version}/{file}`; `urls.default` on pages and list items, the page's full
    link on the default host when `status_pages.public_url` names it (`null` otherwise);
  - the `[status_pages]` configuration section (`MESHUPTIME__STATUS_PAGES__HOSTS` and `__TRUSTED_PROXIES` take
    comma-separated lists), and the metrics `meshuptime_public_http_requests_total{route,status_class}`,
    `meshuptime_public_http_request_duration_seconds{route}`, `meshuptime_public_rate_limited_total{route}` and
    `meshuptime_status_render_errors_total{template}`;
  - a board pass reads monitor identities without holding its lock, so a preview never waits for a slow read, and
    keeps a page's snapshot (its bytes and ETag) when the page's summary did not change.
- **The console's API requests:**
  - `GET /api/v1/notifications` lists newest first with `order=newest` and filters by event with `on`;
  - incidents, listed and in detail, carry their latest `message`;
  - `GET /api/v1/incidents` lists newest first with `order=newest` (a cursor works only with its own `order`) and
    filters maintenance windows by `phase` (comma-separated: `scheduled`, `in_progress`, `completed`, `cancelled`;
    all lifecycles unless `state` is given);
  - `GET /api/v1/incidents/summary[?monitor=]` counts open incidents (total, by impact and by kind) and scheduled
    and in-progress maintenance windows;
  - `GET /api/v1/monitors/summary` counts live monitors: enabled, disabled, conflicted, by type and by health;
  - audit events carry `target.label` and `actor_label`, the current names of their target and of a user actor,
    resolved when the log is read and shown only to callers who may read them elsewhere (usernames and passkey names
    with `users:read`, token names with `tokens:read`); a failed lookup serves the page without labels and counts in
    `meshuptime_audit_label_failures_total`.
- Admin token list owner labels: each token of `GET /api/v1/tokens` carries `user_label`, its owner's current username,
  resolved when the list is read (one batched lookup per page) and shown only to callers who also hold `users:read`;
  absent once the user is deleted. A failed lookup serves the page without labels and counts in
  `meshuptime_audit_label_failures_total`.
- **Tooling:**
  - continuous integration (checks, unit and live tests, release build, container images);
  - `cargo xtask ci`;
  - container images for the server and the patched Corrosion.

### Changed

- CI uses the published `cargo-cache` component for dependency downloads. Only the unit job writes
  the shared download cache; build, tool, and Corrosion caches are unchanged.

- The admin Overview leads with monitor health and open incidents, distinguishes stale counts from unavailable data,
  and gives new operators a path to create their first monitor.
- CI caches the stripped post-quantum Corrosion binary and build fingerprint instead of the build tree.
- A sponsored full replica waits for observed replication before it joins the ready endpoints. Its receipt belongs
  to that database, so an ordinary restart can reuse it but a replacement cannot. Corrosion refreshes stale UDP
  flows when a peer moves behind a Service. A spent enrollment package on a fresh volume can obtain a new member
  identity; the old identity remains under operator control.
- Release image builds target Linux amd64 and arm64. CI runs runtime revision checks, scans the final filesystems
  and verifies the published indexes before releasing the chart. Retrying publication of identical chart bytes
  succeeds without moving a released chart tag.

- Bootstrap authentication now needs Corrosion. Removing **or replacing** the token file does not revoke the old
  token; revoke its credential via the API. A file beginning with `mus_`, `mut_`, `mue_`, `muc_` or `mub_`
  is refused at startup. Token listings include bootstrap credentials. `setup_required` stays true until a user
  has a passkey, including while a first enrollment is in progress.

- Maintenance windows report their lifecycle as of now: `resolved` (with `resolved_at` set to the end of the window
  or the time it was cancelled) once their phase is `completed` or `cancelled`, `open` before. `state=open|resolved`,
  the incident summary and `incident.changed` events follow it; a window that ends by the clock emits no event.
- Incidents are listed by `(opened_at, id)` instead of by id, so incidents whose ids and opening times disagree (keyed
  creations replayed on another node) may appear in a different place. Cursors carry the opening time; an older
  cursor for an incident this node does not hold is refused with 400 ("restart the listing") instead of ending the
  listing.

### Fixed

- Console metrics fit their panels, including fractional replication lag. Narrow screens keep names, maintenance
  times, and dialog actions readable. Nodes with the same name show distinct IDs, including when revoking a member.
- The app, node, and standalone Corrosion images update Debian glibc to fix CVE-2026-136270 on amd64
  and arm64. The app and node images remain distroless and run as non-root.
- CI reuses the versioned `cargo-deny` cache instead of trying to reinstall a restored binary.
- Every OpenAPI operation has a unique id: `list_tokens` and `create_enrollment` were used twice, which broke the
  generated TypeScript without `skipLibCheck` and typed one path as the other.
- A notification not tried yet shows `next_attempt_at` as now, not its writer's creation time.
- `join` no longer fails with `enrollment-invalid` when an authority consumed the token but the joiner lost the answer.
  That happened when the authority's storage failed while it answered, a write's outcome was unknown, or the reply
  never came.
  - Within the same `join` run, the joiner retries first an endpoint whose answer was unknown: it answered
    `unavailable`, or it took the request and never answered. A connect or TLS failure doesn't count. Meanwhile the
    joiner holds another endpoint's spent-token refusal for about 30 s, checked between rounds: a round already in
    progress finishes first. It never holds past the run's retry window, and then returns the refusal unchanged.
  - The same certificate comes back, never a new one, only from the authority that consumed the token. That is
    guaranteed on a direct retry. Through a relaying member it happens only when the member forwards to that authority,
    which is always the case in a mesh with one authority. It must be within 15 minutes of the consumption (less if the
    token expires sooner), and not after that authority restarts. That authority holds at most 256 answers, oldest
    consumption dropped first. The retry must carry the same token, node id, public key and addresses. The certificate
    must still be the node's newest, and the node must not be revoked.
  - Limits: the relay itself has no preference for the authority that consumed the token. Another authority, a
    restart, or a new `join` run (which makes a new key) gets the spent-token refusal.
  - In join mode, a spent package's fallback to the sponsors may come about 30 s later (checked between rounds: a round
    already in progress finishes first).
  - The token stays spent for anyone else.
