# ADR-0025: Publish status pages from each node

**Status:** Accepted. **Date:** 2026-12-08.

A status page should still work when the console, the writer of the last edit, or another
region is unavailable. The administrative API owns the configuration; the public listener
serves a projection of it. Neither the console nor a separate database is in the read path.

| Decision | Consequence |
|---|---|
| Store each page or announcement as one 4096-byte config document with append-only events. Delete wins; otherwise the latest `(clock, event_id)` wins. | A reader sees an entire edit, but concurrent edits do not merge field by field. Large pages must be split. Existing notification channels keep their own implementation. |
| The earliest `(created_at, doc_id)` owns a disputed slug or domain, including a draft's claim. | Both sides of a partition can temporarily accept a claim. On healing the loser loses that route, remains editable and shows a conflict. No distributed lock is needed. |
| Cap live configuration at 200 pages and 500 announcements on the accepting node. Drafts use the same limits and claims. | The limits are admission checks, not distributed quotas. Old announcements should be deleted when no longer needed. Private pages require an operator-controlled access boundary. |
| On each node a catalog of winning heads, incident projection and health watcher feed an in-memory board. Use confirmed incident history for uptime and exclude maintenance. | Public requests read no storage. Health can change before an incident confirms; the bars are not a count of probe failures. Clock and replication differences can temporarily change what two nodes see. |
| Build HTML, summaries, incident details and feeds from public fields; publish manual incident text for affected components. | Incident UUIDs and chosen text are visible; targets, monitor ids and probe detail are not. There is no per-update visibility flag. |
| Terminate TLS at the proxy and admit custom certificates by checking published domain ownership. Serve `/{slug}` on explicit default hosts, `/` on a page's own domain. | Operators configure DNS, the proxy and trust boundaries. A domain may not validate until its claim has reached the node answering the check. |
| Use one embedded, escaped, budgeted theme per node, overridable at startup. Give pages short-lived weak validators and assets immutable versioned URLs. | Theme changes require a restart. CDN freshness and differing asset versions during a rollout affect what visitors see. |
| Use a digest-only watch for each published page, and scoped `status_pages` and `announcements` topics on the authenticated hub. Use independent public stream limits. | Anonymous clients get no replay or identifiers of other pages. Uptime-only changes need no live update. Announcement state can change on the clock without a write. |
| Publish an announcement notification on its first eligible publication; channels opt in via the `announcement` event. Outbox delivery stays at least once ([ADR-0019](0019-incidents-and-notifications.md)). | An edit does not notify again. Under partition, different first publications can produce different ids; a delivery can also repeat with the same id. Consumers should deduplicate on notification id. |
| Keep public serving off by default; use the same board for authenticated previews even when the listener is off. Add `announcement_id` to the outbox in schema 7. | Upgrading opens no new listener. Old nodes do not understand the new scopes, channel event or outbox source. Follow the [schema rollout](../architecture/schema-rollout.md) before enabling notification writers. |

Static export, edge-only nodes, private incident notes and repeat
announcement notifications would require separate decisions. See [the operator guide](../architecture/status-pages.md)
for routes, limits and rollout advice.
