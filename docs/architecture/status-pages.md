# Operating public status pages

Create a page on any member with `POST /api/v1/status-pages`. Set its title, slug, sections
and component display names. Each component refers to a monitor. Keep `public: false` until
the authenticated preview looks right, then replace the document with `public: true` and
its current `If-Match`. The console uses the same API. Use the list and summary endpoints
for counts, filters and conflicts; a lost claim does not delete the page.

## What a visitor sees

On a default host the page base is `/{slug}`; on a custom domain it is `/`.
Below either base the listener serves HTML, `summary.json`, `feed.rss`, `feed.atom`,
`incidents/{id}` and `events`. Unknown, unpublished and out-of-scope incident routes give
the same not-found response for their format. A configured `default_page` redirects the
default host's root to its slug. Custom domains take precedence. Only `Host` decides routing.

The public summary uses display names, service health, confirmed incidents, maintenance,
uptime and active announcements. **Manual incident titles, messages and updates are public**
on published pages covering the affected components. Keep internal notes elsewhere. Targets,
probe errors, monitor ids, credentials and node identities are not part of the public model.
Feeds contain up to 50 items from 90 days; the detail route shows up to 100 public updates.
Uptime bars use confirmed incident history, exclude maintenance and roll at minute boundaries.
The default theme shows the newest update for ongoing incidents and maintenance above the service
list. Open the earlier updates in place or follow the title to the full timeline. Hover over an
uptime bar to inspect one day, or select the chart with a tap, click or keyboard to see the daily
table in UTC. Set `uptime_days` to `0` to omit both the chart and table.

Create announcements with `POST /api/v1/announcements`. Choose `pages: "all"` or specific
page ids, and optionally `starts_at` and `ends_at`. Draft, scheduled, active and expired
are computed by the server. To notify, set `published: true` and `notify: true`, and add
`announcement` to the channel's `events`. A monitor selector does not narrow this event.
An edit or scheduled display change is not a second publication.

## Listener and proxy

```toml
[status_pages]
enabled = true                   # false by default
listen = "0.0.0.0:8081"          # private network, behind the public proxy
hosts = ["pages.example.org"]    # default host; set explicitly in production
public_url = "https://pages.example.org"
default_page = "services"        # optional
trusted_proxies = ["10.20.0.8/32"]
# theme_dir = "/etc/meshuptime/theme"
max_concurrency = 256
request_timeout_ms = 10000
max_age_secs = 30
feed_max_age_secs = 60
stale_while_revalidate_secs = 60
stale_if_error_secs = 600

[status_pages.rate_limit]
per_minute = 600
burst = 200
[status_pages.domain_check]
per_minute = 120
burst = 60
[status_pages.live]
enabled = true
max_streams = 2000
per_address = 20
lifetime_secs = 1800
keepalive_secs = 25
```

The Compose stack exposes `127.0.0.1:${STATUS_PORT:-8081}` through its web container.
Point public DNS at a proxy and route to the **public** listener of healthy nodes
(`GET /_readyz`); keep the admin and Corrosion ports private. Put a header-read timeout and
connection limit at the Internet edge: application work limits start after request headers.
Forward the original `Host` and set forwarded client addresses and scheme at trusted hops.
The public and admin trusted-proxy lists are independent. A public address is an IPv4
address or an IPv6 /64; clients behind one NAT share limits.

[`deploy/web/status-pages.Caddyfile`](../../deploy/web/status-pages.Caddyfile) is an on-demand
TLS example. Set `MU_PUBLIC_UPSTREAMS` to space-separated private public-listener addresses
and `MU_DOMAIN_CHECK_URL` to the private route `/api/v1/public/domains/check` on one healthy
node or load balancer. Caddy supplies `?domain=…`; only a configured host or a winning,
published domain returns 200. Persist Caddy's certificate storage.

## Caching, live updates and themes

Cache public HTML, summaries, incident pages and feeds by host, path and `Accept-Encoding`.
Respect `Cache-Control`, `Vary` and weak ETags. Public JSON and feeds allow cross-origin reads.
Do not buffer or cache `text/event-stream`. The first frame carries the current status digest;
on a changed digest the embedded script refetches the same page. The default theme keeps open
timelines and daily history tables expanded across live updates. There are no event ids or replay.
Disabling live mode removes the script and stream, leaving a 60-second meta refresh.
Cache versioned `/_assets/` URLs for a year. During a rolling theme or binary upgrade a
different node can briefly lack an older asset: use a shared edge asset cache or keep traffic
on matching versions until both HTML and asset requests have turned over.

The theme is read once from `templates/` and `assets/`. Replace `page.html`, `incident.html`,
`error.html`, `feed.rss.xml` or `feed.atom.xml` by name, or override their shared `base.html`.
The default overview and detail templates share `event.html` for incidents and maintenance.
The page context includes `page`, `summary`, `urls`, `theme`, `preview` and `live`; detail and
feed templates also get their public incident or feed context. Use the embedded templates
as examples. Filters include `paragraphs`, `datetime`, `short_date` (UTC day to `7 Dec`),
`rfc3339` and `rfc822`. HTML and XML are escaped; unknown values and runaway templates fail
validation. Overrides can supply CSS, images, fonts and text, but cannot replace `live.js`.
ConfigMap projection links must resolve inside the mounted theme. Limits: 200 files, 2 MiB per
file, 10 MiB total, and 2,000,000 fuel per render. Restart to change the theme.

See [ADR-0025](../adr/0025-status-pages-and-announcements.md) for conflict, notification
and version-skew decisions, and [live events](events.md) for admin subscriptions.
