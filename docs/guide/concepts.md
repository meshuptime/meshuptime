---
sidebar:
  order: 3
---

# Concepts

## Node

A node is one `meshuptime` process with its own Corrosion agent and its own SQLite replica. Every node runs the same
binary, holds the same control-plane state and serves the same API. A node's identity (`node.json`) lives in its data
directory and is never copied between hosts.

## Mesh

The mesh is the set of enrolled nodes. Nodes find each other through Corrosion's SWIM membership and gossip over
UDP with mutual TLS. Each node also runs a mesh controller that applies the desired state (members, credentials,
addresses, revocations) without a permanent leader. See [ADR-0017](../adr/0017-unified-mesh-orchestration.md).

A **standalone** install is a mesh of one: the same code path, with gossip bound to loopback. Growing it into a mesh
is a configuration change and a restart.

## Control plane and data plane

- The **control plane** is small and replicated everywhere: monitor definitions and their revisions, node
  registrations and heartbeats, users and tokens, incidents, status pages, announcements and notification state.
- The **data plane** stays local to the node that produced it: raw probe results, timings and logs. Only bounded
  summaries are replicated. See [ADR-0003](../adr/0003-control-plane-vs-data-plane.md).

## Checks and health

Worker nodes run the checks (HTTP, TCP, TLS expiry, DNS) and publish a verdict after each run. By default the nodes
take turns (`round_robin`): every node works out the same owner for each check window, only that node runs the check,
and the failure streak passes to the next owner. So with two or more nodes and the default of two failures before
`down`, a failure is checked again from another node before the monitor is marked down. `single` keeps a monitor on
one node, which hands over when that node leaves.

A monitor can instead be checked by every node it is assigned to (`all_eligible`, `replicated` or `regions`). Its
health then comes from all the fresh verdicts: `down` when a majority are, or `any`, `all`, or every node in one
region. Heartbeat monitors are pinged rather than checked, so they always work this way. A node that could not perform
a check reports a probe error, which never counts against the target. See [monitoring](../architecture/monitoring.md),
[ADR-0018](../adr/0018-monitoring-engine.md) and [ADR-0023](../adr/0023-one-runner-scheduling.md).

## Incidents and alerts

When a monitor goes down, the node that owns it opens one incident. It is confirmed, and notifications go to the
channels you set up (signed webhooks, Slack, Discord or email, delivered at least once), only if the outage lasts the
monitor's confirmation time, so short blips never notify. If a network split makes two nodes open the same incident, the duplicates merge once the network heals.
Maintenance windows put a monitor in `maintenance` instead. See [incidents and notifications](../architecture/incidents.md)
and [ADR-0019](../adr/0019-incidents-and-notifications.md).

## Public status pages

A page is a list of monitors grouped into named sections. Visitors see the component names you publish, the
state of each, and relevant incidents and announcements. Probe targets and private monitor names stay on the
admin API. Point a proxy at the nodes' public listener (`status_pages.listen`): `/<slug>` serves HTML and
`/<slug>/summary.json` serves the same public information for software. An unpublished draft is available only
through the admin preview. Visitors can subscribe to `feed.rss` or `feed.atom` below the page, open an incident's
update history, or leave the HTML page open for live changes. A custom domain serves the page at `/`.
An on-demand TLS proxy can check that a domain belongs to a published page before issuing a certificate;
see [operating public status pages](../architecture/status-pages.md#listener-and-proxy).

## Writes and consistency

A write is committed on the node that receives it, which can read it back immediately. Corrosion then broadcasts it
to the other nodes, and a periodic sync repairs anything missed. Other nodes see it **eventually**, usually within
seconds. Every row has exactly one writer, and monitor configuration is a history of immutable revisions with a
deterministic "head", so nodes that hold the same revisions always agree. The
[consistency model](../architecture/consistency-model.md) states the guarantee for each operation.

## Liveness and readiness

Each node publishes a heartbeat. Every node decides for itself which peers are alive, from what it observes
locally, instead of asking a leader ([ADR-0007](../adr/0007-membership-and-liveness.md)). `GET /readyz` turns
ready once the node can read, write a heartbeat and has passed its schema check.

## Trust

Enrolled nodes are fully trusted; the security boundary is enrollment. Gossip uses mutually authenticated TLS with
post-quantum key exchange and signatures ([ADR-0016](../adr/0016-post-quantum-gossip-transport.md)), and a removed
node's certificate is revoked. The [security model](../architecture/security-model.md) lists the trust boundaries.
