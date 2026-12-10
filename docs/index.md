# Documentation

meshuptime is an open-source, decentralized uptime monitor and status page backend. You run identical nodes on
different hosts or providers and join them into a mesh. There is no leader and no central database: every node holds
a full replica of the control-plane state, serves the API, and keeps working when other nodes fail or the network
splits.

> **Public status pages are available from source.** Each node can serve [live HTML, JSON, RSS and Atom](architecture/status-pages.md)
> for your published components and their incidents, maintenance and announcements. Configure the page through the API or
> [admin console](admin-console.md). See [project status](project-status.md) for supported features
> and [GitHub Releases](https://github.com/meshuptime/meshuptime/releases) for versioned builds.

## Start here

- [Introduction](guide/introduction.md): what meshuptime is for and how it differs from single-server monitors.
- [Quick start](guide/quick-start.md): run one node with the admin console, or a three-node mesh on Docker.
- [Deployment options](guide/deployment-options.md): Docker Compose, hosts or Kubernetes, and when to use each.
- [Kubernetes](guide/kubernetes.md): install the Helm chart, create the first admin, expose, scale and recover a mesh.
- [Admin console](admin-console.md): the browser console, its settings and first sign-in.
- [Concepts](guide/concepts.md): nodes, the mesh, replication and what "eventually consistent" means here.

## Go deeper

- [Architecture overview](architecture/overview.md): crates, topology, data flow, control plane and data plane.
- [Monitoring](architecture/monitoring.md): the checks, which nodes run them, and how health is decided.
- [Incidents and notifications](architecture/incidents.md): outages become incidents, incidents become alerts.
- [Consistency model](architecture/consistency-model.md): the guarantee behind every operation.
- [Security model](architecture/security-model.md) and the [post-quantum transport](architecture/pq-transport.md).
- [Architecture decision records](adr/README.md): why it is built this way.
- [Live events](architecture/events.md): the Server-Sent Events stream of health, incident and mesh changes.
- [API reference](../openapi/openapi.json): the OpenAPI 3.1 document every node serves, and the
  [TypeScript SDK](guide/typescript-sdk.md) generated from it.
- [Developer guide](development.md): toolchain, Corrosion binaries, test tiers.
