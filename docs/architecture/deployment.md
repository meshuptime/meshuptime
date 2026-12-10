# Deployment

meshuptime runs one process per node. A **full** node runs the server and supervises its own post-quantum Corrosion
agent ([ADR-0017](../adr/0017-unified-mesh-orchestration.md)). The mesh needs no coordinator, load balancer or
external database to operate.

## Modes

Public [status pages](status-pages.md) use a separate listener and their own readiness
probe. A public load balancer routes to this listener; the console routes to the admin API.

| Mode | What runs | When |
|---|---|---|
| **Mesh (orchestrated)** | `meshuptime serve` with an `[orchestration]` section; the process runs its own Corrosion agent | The default for anything beyond one machine, and for one machine you may grow later |
| **External Corrosion** | `meshuptime serve` without `[orchestration]`, pointed at a Corrosion API (`[corrosion]`) | Existing deployments, and development against a hand-run agent |
| **Scale-out roles** | `api` and `worker` members without a replica, against a full node's Corrosion API on a private network | When API or monitoring capacity must grow without growing the replication cluster; see [configuration and the live test](orchestration.md#api-and-worker-members) |

A single orchestrated node is a mesh of one: `meshuptime serve --init`. Adding nodes later is the same flow as day
one.

On Kubernetes, use the Helm chart (`deploy/helm/meshuptime`): the [Kubernetes guide](../guide/kubernetes.md) and
[ADR-0021](../adr/0021-kubernetes-deployment.md) cover it, including how members form and join a mesh from
configuration instead of the steps below.

## A new mesh, step by step

Every node needs the node image (or the two binaries) and a configuration file. The node image is
`deploy/docker/node.Dockerfile`, which contains `meshuptime`, the patched Corrosion and the schema.

```toml
[node]
name = "node-a"
region = "eu-west"
data_dir = "/var/lib/meshuptime"

[auth]
bootstrap_token_file = "/run/secrets/bootstrap.token"   # optional: >= 32 random bytes; without it the founder generates one

[mesh]
mode = "mesh"

[orchestration]
advertise_host = "203.0.113.10"   # what peers dial; gossip needs an IP (gossip_advertise if this is a name)
```

1. **First node:** run `meshuptime serve --init` (or `meshuptime init`, then `serve`). This creates the mesh, its
   ML-DSA-65 CA (this node is the authority), and the node's credentials, then starts Corrosion with them.
2. **Each other node:** on a running member, run
   `meshuptime node enroll --name node-b --out node-b.package` (or `POST /api/v1/mesh/enrollments`). Copy the
   package to the new node like a password, and run `meshuptime serve --join node-b.package` there.
3. **Copy the authority:** run `meshuptime authority export` on the first node and `authority import` on a second
   full node. Store the exported file like a root password, then delete it. With two authorities, losing one
   machine never stops enrollment or certificate renewal.
4. **First administrator:** open the console's `/setup` with the bootstrap token (your file's, or the one the first
   node logged once; `meshuptime init` writes the founder marker, and the first `serve` logs the token) and register a
   passkey, which revokes the token. Headless, use the token as a bearer credential and revoke it with
   `DELETE /api/v1/tokens/{id}`. `meshuptime users create-admin --username …` stays as the recovery path
   ([ADR-0015](../adr/0015-authentication-and-authorization.md), [ADR-0024](../adr/0024-first-run-setup.md)).

**Firewall.** Between nodes, allow UDP 8787 (gossip) and TCP 8790 (peer protocol). TCP 8791 (enrollment) is only
needed on the members named in packages, and only from joining nodes. Expose 8080 (API) as you need. Never expose
the Corrosion API (8788, loopback) or the metrics port (9464) publicly.

## Containers

`deploy/compose/mesh.yml` runs an orchestrated mesh on one Docker host. `cargo xtask cluster up` drives the init,
enroll and join flow; `partition`, `heal` and `down` are for testing.

The node containers are hardened:
- `read_only` root, `cap_drop: [ALL]`, `no-new-privileges`, `init: true`;
- a `stop_grace_period` long enough for the server to stop its agent;
- the data directory is a named volume owned by the image's `nonroot` user.

For one node per host, run the image with:
- host networking, or UDP 8787 and TCP 8790/8791 published;
- the configuration mounted at `/etc/meshuptime/config.toml`;
- secret files mounted read-only.

## Upgrades

On Kubernetes the chart rolls members one at a time; see [Upgrade](../guide/kubernetes.md#upgrade).

- **Application:** roll nodes one at a time. A node drains its API, stops its agent, and restarts on the new binary.
  The others keep serving.
- **Schema:** see [schema-rollout.md](schema-rollout.md). Additive only, and the schema reaches every node before any
  writer uses it.
- **Corrosion:** the patched build is pinned by source checksum and patch content (`xtask corrosion build-patched`).
  Upgrading it is a new image, rolled like the application.

## Certificates, revocation and rotation

- Node certificates are ML-DSA-65, valid 30 days, and renewed automatically at two thirds of their life. No operator
  action is needed while an authority is reachable.
- An expired node (offline too long) re-enrolls: `meshuptime node enroll --name <it> --node-id <its id>` on a member,
  then `meshuptime join` on it.
- Revoking (`meshuptime node revoke <id>`) is permanent. It is immediate on the peer protocol. Corrosion refuses the
  node once each member has installed the new revocation list, which happens on its next pass, with a staggered
  agent restart.
- The CA is valid ten years. Replacing it (for example after a CA key compromise) means new enrollments for every
  node, with a mesh-wide trust bundle carrying both CAs during the transition. It is not automated yet.

## Status pages and load balancers

Every node answers the API with its own view, and views converge within a second or so.
- **Sign-in:** a load balancer in front of several nodes needs session affinity between a passkey ceremony's start
  and finish (ADR-0015).
- **Health routing:** route by `/readyz` so a node that is warming up or isolated stops taking traffic.
