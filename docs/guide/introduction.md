---
sidebar:
  order: 1
---

# Introduction

A monitor can check your service from several regions while its status page still runs on one host. If that host
goes offline, visitors lose the page even if other probes are still checking. We built meshuptime so a team that
runs its own monitors can also serve incident updates from another region.

meshuptime is built the other way round. You run the same node binary on several machines, ideally at different
providers or in different regions, and join them into a **mesh**:

- **No leader, no central database, no consensus.** Each node keeps a full replica of the control-plane state
  (monitors, nodes, users) in a local SQLite database replicated by [Corrosion](https://github.com/superfly/corrosion),
  a gossip-based CRDT replicator.
- **Every full node serves the API.** Put a load balancer in front, or talk to the nearest node. A write commits on
  the node that receives it; other regions see it after replication.
- **Full nodes can serve the status page, too.** Enable their [public listeners](../architecture/status-pages.md)
  and route visitors to a healthy one. If Frankfurt goes offline, a node in London can still serve HTML and JSON
  from its own replica. You run DNS, TLS and routing; replicas can show different updates while a link is down.
- **Failures are local.** Losing a node, a provider or a link between regions does not stop the other nodes. When the
  network heals, the replicas converge on their own.
- **Encrypted, post-quantum transport.** Nodes gossip over mutually authenticated TLS with an X25519MLKEM768 key
  exchange and ML-DSA-65 certificates.

## What exists today

meshuptime is in early development. Built and tested:

- replicated persistence on Corrosion, with the schema, monitor and node repositories;
- mesh membership, heartbeats, liveness and readiness;
- the HTTP API (OpenAPI 3.1), with users, passkey sign-in, sessions and scoped API tokens, including cluster tokens
  that belong to no user, for scripts and services;
- the post-quantum gossip transport, proven against real processes;
- the monitoring engine: HTTP, TCP, TLS expiry, DNS and heartbeat checks. By default the nodes take turns, and a
  failure is checked again from another node before a site is marked down; a monitor can instead be checked by every
  node, with its health decided from all of their verdicts ([monitoring](../architecture/monitoring.md));
- [incidents and notifications](../architecture/incidents.md): an outage the mesh agrees on becomes one incident,
  confirmed only after it lasts, and alerts go out by signed webhook, Slack, Discord or email; people can also open
  incidents and schedule maintenance;
- [live events](../architecture/events.md) (Server-Sent Events of health, incident and mesh changes) and a
  [TypeScript SDK](typescript-sdk.md) generated from the OpenAPI document;
- the [admin console](../admin-console.md), a browser app that uses only the public API;
- a [Helm chart](kubernetes.md) that runs the mesh on Kubernetes;
- [public status pages](../architecture/status-pages.md): each enabled node serves HTML, JSON, RSS and Atom feeds
  from its replica. Visitors see the component names you choose, incident updates and announcements. The
  [API](../../openapi/openapi.json) controls which monitors and domains a page publishes.

Build from a checkout or choose a version from
[GitHub Releases](https://github.com/meshuptime/meshuptime/releases). See [project status](../project-status.md)
for the supported features.

## Who it is for

- Teams that want their monitoring to survive the outage it is reporting on.
- Operators who already run machines at more than one provider and want checks from several vantage points.
- Anyone who needs a self-hosted status backend with no external database to run.

## Licence

Dual-licensed under Apache-2.0 or MIT, at your option.
