# ADR-0021: Kubernetes deployment

- Status: Accepted (2026-12-06). Implemented and tested: the chart's golden renders, schema and policy checks
  (`cargo xtask helm test`), the server's config loader over every rendered node config, and an end-to-end run on k3s
  (`cargo xtask helm e2e`).
- Builds on: ADR-0013 (mesh security), ADR-0014 (readiness), ADR-0016 (post-quantum transport), ADR-0017 (orchestration),
  ADR-0018 (monitoring engine).

## Context

ADR-0017 made one full node run its own Corrosion agent and join a mesh from an enrollment package. On Kubernetes
that flow has to run from configuration alone: no operator types `serve --init` on pod 0 or copies a package to pod 1.
Pods also change IP on every restart, while gossip is addressed by IP and the IP is a SAN in each node's certificate.

## Decision

- **A mesh of full members only.** One StatefulSet (`mesh.replicas` members), each running the server and its own
  agent. A volume per member. The chart has no `api` or `worker` pods: `corrosion_api` stays on loopback, so a
  member without a replica has nothing to talk to.
- **A per-pod ClusterIP Service is each member's gossip identity.**
  - Gossip advertises an IP, Corrosion dials by IP, and the IP is a SAN in the certificate. A pod IP would change on
    every restart and force a new certificate.
  - Each pod gets a Service `<f>-<i>`. The node resolves its name once at startup
    (`orchestration.gossip_advertise_host`) and advertises the Service's IP.
  - Evidence from Phase 0: a pod restarted with a new pod IP kept its advertised address and needed no renewal.
  - The Services set `publishNotReadyAddresses: true`: the self-dial check runs before the API binds, so before the
    pod is Ready.
  - In `loadBalancer` mode each Service is a LoadBalancer with a pinned address and `externalTrafficPolicy: Local`, and
    the member advertises that address instead (a mesh across clusters). `sourceRanges` is required in that mode (see
    the join token below).
  - The per-pod Services carry `helm.sh/resource-policy: keep`, as the volumes are retained: a member scaled down and
    back up gets the same address, so it keeps its certificate and gossip identity and renews nothing.
  - One address family, `mesh.ipFamily` (IPv4 or IPv6): every listener binds `0.0.0.0` or `[::]`, the members'
    Services are single-stack in it, and the server refuses to start when a mesh listener's family differs from the
    advertised address's. Dual-stack is not supported.
- **The authority is supplied as a Secret.**
  - It is created offline with `meshuptime authority create --out <bundle>`, which refuses to overwrite a file.
  - Every pod imports it, so every pod is an authority and no pod is special.
  - `init` reuses the bundle's cluster id and CA, so a wiped volume never creates a second mesh.
  - Trade-off: the CA private key lives in a Kubernetes Secret, readable by anyone who can read Secrets in the
    namespace, and, because every member imports the bundle (`ensure_authority`), on every member's volume
    (`authority/ca.key`). ADR-0013 keeps the CA key off nodes; this deployment does not. Back the bundle up, and protect
    volume snapshots like it.
- **A narrow join token admits members.**
  - `orchestration.join_token_file`, at least 32 bytes, mounted from a Secret.
  - Accepted only on the enrollment listener (8791, server TLS), at `/enroll/v1/packages`.
  - Admits only `full` members, bound to the caller's node id. It refuses a node id that already belongs to a member or
    was revoked (409 `already-enrolled`).
  - Rate-limited together with `/enroll/v1/join`.
  - The joiner verifies the sponsor against the bundle's CA before it sends the token.
  - The token is admin-equivalent: a full member is trusted for every replicated write and can forge users and
    credentials (ADR-0013). In `clusterIP` mode 8791 stays inside the cluster. In `loadBalancer` mode the per-pod
    Services publish 8787, 8790 and 8791, so `mesh.exposure.loadBalancer.sourceRanges` is required (the chart refuses
    to render without it; the user's decision, 2026-12-07) and becomes `loadBalancerSourceRanges`. It lists the other
    clusters' egress source ranges and the ranges this release's own members reach their addresses from. The guide
    recommends the network policy with `spanningCIDRs` as a second layer.
  - Rotation: replace the Secret and roll the members. Joined members never present the token again, so nothing that
    runs is affected.
  - The bootstrap token goes back to what ADR-0015 made it: first setup only.
- **Auto-join** (`[orchestration.auto_join]`: `sponsors`, `may_init`, `package_file`, `deadline_ms`, `retry_ms`).
  - Order: an existing `state.json` means continue as a member. Otherwise `package_file`, if there is one. Otherwise
    the member works through the sponsors in rounds.
  - A package refused as spent (it expired, or the authority answers `enrollment-invalid`: unknown, expired or already
    used) falls back to the sponsors when there are any, so a join-mode `<f>-0` that lost its volume rejoins through
    its release's other members. A node that was given a package never founds a mesh. Every other package failure (an
    untrusted answer, another mesh, another node) stays final.
  - Only `may_init` (ordinal 0 in `init` mode) may found a mesh, only from the bundle, and only after a full round in
    which no sponsor gave any HTTP answer, and never once any sponsor has answered in any earlier round of the same
    process. A sponsor that answers, even with an error, means a mesh exists.
  - 401, 404, 409 and 422 are final. 429 and 503 are retried.
  - The chart sets `deadline_ms = (startupBudgetSeconds - 60) * 1000`, so the server gives up and the pod restarts
    cleanly before the startupProbe kills it in the middle of an admission. The deadline also bounds each join's
    retries while an authority is briefly unavailable: `meshuptime join` waits up to a minute (`JOIN_RETRY_WINDOW`),
    auto-join only until its deadline.
  - A joiner bootstraps gossip from the member that admitted it. Before, a fresh install could form islands.
- **Joining an existing mesh** (`mesh.bootstrap.mode: join`). Ordinal 0 joins with a package minted on the existing
  mesh; the other ordinals auto-join through this release's own members. The set of tokens that can admit members is
  the union of every release's tokens.
- **No secrets are generated by the chart.** Every Secret is named by an `existingSecret` value. The chart renders only
  config and wiring.
- **Releases are reproducible.** Base images are pinned by index digest. A `vX.Y.Z` tag publishes the images and the
  chart at version `X.Y.Z`, with the image digests stamped into `values.yaml`, as a byte-identical OCI artifact.

## Alternatives considered

| Decision | Alternatives | Why this one |
|---|---|---|
| Per-pod Service IP as identity | Pod IP; a hostname in the certificate | The pod IP changes on restart. Corrosion dials an IP and needs it in the certificate, and Phase 0 showed the Service IP is stable. |
| Authority from a Secret | Pod 0 creates it and others copy it; an operator | Needs no coordination and survives any wipe: `init` can only ever rebuild the same mesh. Costs a CA key in a Secret. |
| A join token on 8791 | Mint a package per pod; reuse the bootstrap token | Pods start unattended and in any order. The token admits only `full` members for their own node id and can be rotated alone. |
| `sourceRanges` required in `loadBalancer` mode | Optional; rely on the network policy | 8791 admits a full member for the admin-equivalent token. Failing closed at render time beats an address open to the internet by default. |
| Kept per-pod Services | Recreate them on scale-up | A recreated Service gets a new ClusterIP: the member would renew its certificate and change its gossip address (Corrosion #569). Costs Services left behind after uninstall, like the volumes. |
| Founding only after a silent round | Always found on ordinal 0 | A restarted pod 0 with a wiped volume must not start a second mesh while the others are up. |
| Members only | `api` and `worker` pods | They need a Corrosion API that is loopback-only today. |

## Consequences

- `mesh.replicas` is the only way to scale. `kubectl scale` past it crash-loops on the missing
  `/etc/meshuptime/<pod>.toml`. Scaling down keeps the volumes and the per-pod Services; both outlive
  `helm uninstall` too, and are deleted by hand.
- A member that loses its volume re-enrolls under the same pod name with a new node id. The old id stays in the mesh
  as a ghost until someone revokes it. `already-enrolled` means the requested identity is known or revoked.
  Check the surviving members before replacing a volume; a lost answer can be retried by the same join process.
- A pod scaled down for longer than the certificate validity (`cert_validity_ms`, 30 days) cannot renew itself.
  Deleting its PVC makes it auto-join as a new member. Self-renewal of an expired certificate is a follow-up.
- A join-mode `<f>-0` that loses its volume finds its package spent and rejoins through its release's other members,
  as a new node (its old id needs revoking). With `mesh.replicas: 1` there is no other member, and the Secret needs a fresh
  package.
- Deleting ordinal 0's volume while no other member is up makes it found a fresh, empty database for the same mesh.
  Recover the other members first.
- The CA key is on every member's volume as well as in the Secret, which widens ADR-0013's consequence: reading any
  member's volume is enough to mint certificates.
- `persistence.size` and `storageClass` cannot change after install (immutable `volumeClaimTemplates`); the guide
  shows the orphan-and-upgrade workaround.
- A wiped member must verify sync before becoming Ready. Other members may still have UDP mappings for the
  old pod; the patched agent rotates stale outgoing flows so healthy peers can reconnect without a restart.
- Passkey ceremony state lives in one member's memory, so a browser must stay on one member. The `web` component does
  that with the `mu_lb` cookie; without it the gateway must give session affinity.

## Follow-ups (not part of this decision)

- `api` and `worker` pods, which need a remote-capable Corrosion API.
- A replicated WebAuthn challenge store, so stickiness is no longer needed.
- Corrosion's logs on stdout.
- An end-to-end run in CI in a cluster namespace.
- `hostNetwork` exposure.
- Self-renewal of an expired certificate.
- Forwarded client addresses: configure `web.trustedProxies` with the gateway hop; see
  [the Kubernetes guide](../guide/kubernetes.md). Untrusted peers cannot supply the client address.
- Mounting notification secrets (`notifications.secrets`, `notifications.smtp.password_file`) into the members.
- Dual-stack members.
