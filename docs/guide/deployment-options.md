---
sidebar:
  order: 3.5
---

# Deployment options

Start with a full member: the `meshuptime` server and its own post-quantum Corrosion agent. The same binary runs
on a laptop or across Kubernetes clusters. You can also enroll a [dedicated API or worker](../architecture/orchestration.md#api-and-worker-members)
that uses a full member’s private Corrosion API instead of storing another replica.

| Option | Use it for | How it starts | Guide |
|---|---|---|---|
| Docker Compose, one node | Trying meshuptime, or a mesh of one you grow later | `docker compose up --build`: one node and the admin console | [Quick start](quick-start.md#one-node-and-the-admin-console) |
| Docker Compose, a mesh on one host | Evaluating and testing a mesh: joins, partitions, recovery | `cargo xtask cluster up`: three nodes on one Docker host | [Quick start](quick-start.md#a-three-node-mesh-on-docker) |
| Hosts, one node each | Production across machines or providers | `meshuptime serve --init` on the first node, `serve --join` on the others | [Deployment](../architecture/deployment.md#a-new-mesh-step-by-step) |
| Kubernetes, with the Helm chart | Production on one or more clusters | `helm install`: members form or join the mesh from configuration | [Kubernetes](kubernetes.md) |

## Docker Compose: one node

The repository's `compose.yaml` builds two images and runs them:

- `node` runs `meshuptime serve --init`, so it is a mesh of one, with its own Corrosion agent;
- `web` serves the [admin console](../admin-console.md) with Caddy.

The founding node generates a bootstrap token and logs it once. Use it at `/setup` to create the first administrator,
or run `meshuptime users create-admin` ([admin console](../admin-console.md)). Other nodes can join this mesh of one
with enrollment packages.

## Docker Compose: a mesh on one host

`cargo xtask image && cargo xtask cluster up` starts three nodes from `deploy/compose/mesh.yml`:

- node-a runs `serve --init`;
- node-b and node-c run `serve --join`, with packages made on a running member.

`cargo xtask cluster partition` and `heal` cut a node off and bring it back. Every node shares one host, so this is
for evaluation and testing, not for monitoring that has to survive the host. [Development](../development.md) lists
the commands.

## Hosts, one node each

Run one node per machine, from the node image (`deploy/docker/node.Dockerfile`) or the two binaries, each with its
own configuration file.

1. The first node creates the mesh and its certificate authority with `meshuptime serve --init`.
2. Every other node joins with a package made by `meshuptime node enroll` on a running member.
3. Copy the authority to a second node, so that losing one machine never stops enrollment or certificate renewal.

Between nodes, allow UDP 8787 (gossip) and TCP 8790 (peer protocol). [Deployment](../architecture/deployment.md) has
the configuration, the firewall rules, upgrades and certificate rotation.

## Kubernetes, with the Helm chart

The chart in `deploy/helm/meshuptime` runs a StatefulSet in which every pod is a full member: the server and its own
Corrosion agent, keeping its identity on its own volume ([ADR-0021](../adr/0021-kubernetes-deployment.md)).

- **From configuration.** Members form the mesh, or join it, without manual enrollment steps:
  - you create the mesh's authority once, with `meshuptime authority create`, and supply it as a Secret;
  - new members join with a join token.
- **Optional components:**
  - the admin console;
  - a gateway (Gateway API `HTTPRoute` or `Ingress`);
  - network policies;
  - metrics.
- **Exposure.**
  - The default keeps the mesh inside one cluster.
  - The `loadBalancer` mode publishes it for meshes that span clusters or hosts. It requires source ranges.
  - A release can also join an existing mesh.
- **Requirements.**
  - Kubernetes 1.30 or newer;
  - a StorageClass, for one ReadWriteOnce volume per member;
  - a Helm that installs OCI charts.
- **Locked down.** Every pod the chart runs meets the PodSecurity `restricted` profile, so the release's namespace
  can enforce it (`pod-security.kubernetes.io/enforce=restricted`).
- **Tested.** An end-to-end suite runs the chart on k3d, in a namespace that enforces `restricted`: install,
  restart, scale, wipe, upgrade, network policy, LoadBalancer exposure and a second release joining.

Not supported yet:
- pods that only serve the API or only run checks;
- mounting notification secrets;
- `hostNetwork` exposure.

The [Kubernetes guide](kubernetes.md#not-supported-yet) has the full list.

## Images and charts

Release tags publish four images (node, web, app and Corrosion) and a Helm chart pinned to the node and web images.
See [GitHub Releases](https://github.com/meshuptime/meshuptime/releases) for available versions
and digests. To run a build from a checkout instead:

1. Build the images from a checkout: `cargo xtask image` builds the node image, and `compose.yaml` builds both.
2. Push them to your own registry.
3. Install the chart from the checkout, with `image` and `web.image` pointing at your registry. The chart README
   (`deploy/helm/meshuptime/README.md`) lists every value.
