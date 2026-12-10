# meshuptime Helm chart

Runs a mesh of full [meshuptime](../../../docs/index.md) members on Kubernetes: a StatefulSet in which every pod runs
the server and its own post-quantum Corrosion agent, forms or joins the mesh from configuration, and keeps its identity
on its own volume. Optional components: the admin console, a gateway (Gateway API `HTTPRoute` or `Ingress`), network
policies and metrics.

- Guide: [Kubernetes](../../../docs/guide/kubernetes.md) (install, first admin, exposure, scaling, recovery, upgrades).
- Design: [ADR-0021](../../../docs/adr/0021-kubernetes-deployment.md).
- Needs Kubernetes 1.30 or newer and a Helm that installs OCI charts.

## Install

The chart generates no secrets. Create the authority bundle and the join token first (the guide has the commands), then:

```sh
helm install meshuptime oci://ghcr.io/meshuptime/charts/meshuptime \
  --version <X.Y.Z> --namespace meshuptime \
  --set mesh.authority.existingSecret=meshuptime-authority \
  --set mesh.joinToken.existingSecret=meshuptime-join-token
```

Pin both the chart version and its digest (`helm pull … --version X.Y.Z` prints the digest; `helm push` printed it at
release). Release tags `vX.Y.Z` publish the node and web images and this chart at version `X.Y.Z`, with the image
digests stamped into `values.yaml` (`image.digest`, `web.image.digest`), so an installed chart pulls exactly the images
it was released with.

Installing from a checkout of this repository instead: it has no digests, and its default tag (the chart's
`appVersion`) is not a release tag. Set `image.tag` and `web.image.tag` to the matching release tag,
or supply both image digests.

## Security

- Every pod the chart runs, members and console alike, meets the PodSecurity `restricted` profile: uid and gid
  65532, `runAsNonRoot`, a read-only root filesystem, all capabilities dropped, no privilege escalation and the
  `RuntimeDefault` seccomp profile. Label the release's namespace `pod-security.kubernetes.io/enforce=restricted`;
  the end-to-end suite installs into a namespace that enforces it.
- The join token is admin-equivalent. It admits a full member, and a full member can forge any replicated row, users
  and credentials included (ADR-0013). Rotating it: replace the Secret and roll the members; joined members never use
  it again. The guide has the commands.
- `mesh.exposure.mode: loadBalancer` publishes gossip (8787), the peer protocol (8790) and the enrollment listener
  (8791, where the join token is accepted). `mesh.exposure.loadBalancer.sourceRanges` is therefore required in that
  mode: list only the other clusters' egress source ranges and the ranges this release's members reach their own
  addresses from (on kube-proxy clusters, the pod CIDR). Turn on `networkPolicy` with `spanningCIDRs` as well.
- Every member holds the CA key on its volume as well as in the authority Secret. Protect volume snapshots like the
  bundle.
- The members' volumes and their own Services (`<f>-<i>`) are kept on scale-down and on `helm uninstall`, so a member
  that returns keeps its identity and address. Delete them by hand when a member is gone for good:
  `kubectl delete pvc,service -l app.kubernetes.io/instance=<release>,app.kubernetes.io/component=mesh` after an
  uninstall.

## Values

`values.yaml` documents every value; `values.schema.json` validates them and rejects unknown keys (except under
`mesh.config`). The table below lists them by path. `cargo xtask helm test` checks that it names every top-level value
in the schema and no path the schema lacks.

| Value | Default | Description |
|---|---|---|
| `nameOverride` | `""` | Overrides the chart name in resource names. |
| `fullnameOverride` | `""` | Overrides the whole resource prefix `<f>` (at most 50 characters). |
| `image.repository` | node image | The node image. |
| `image.tag` | `""` | Empty: the chart's `appVersion`. Set it (or the digest) when installing from a checkout. |
| `image.digest` | `""` | `sha256:…`; when set the image is pinned by digest and the tag is ignored. Stamped at release. |
| `image.pullPolicy` | `IfNotPresent` | |
| `imagePullSecrets` | `[]` | Pull secrets for both images. |
| `clusterDomain` | `cluster.local` | Pods advertise `<f>-<i>.<namespace>.svc.<clusterDomain>`. |
| `mesh.replicas` | `3` | Full members. Scale only through this value, never `kubectl scale`. |
| `mesh.region` | `default` | `node.region` of every member. |
| `mesh.zone` | `""` | Optional failure domain inside the region (`orchestration.zone`). |
| `mesh.ipFamily` | `IPv4` | `IPv4` or `IPv6`: listeners bind `0.0.0.0` or `[::]`, and the members' Services are single-stack in it. No dual-stack. |
| `mesh.bootstrap.mode` | `init` | `init`: ordinal 0 founds the mesh from the authority bundle when no member answers. `join`: ordinal 0 joins an existing mesh with a package. |
| `mesh.bootstrap.joinPackage.existingSecret` | `""` | Join mode: the Secret holding an enrollment package (valid at most 7 days, works once). Once spent, ordinal 0 rejoins through the release's other members. |
| `mesh.bootstrap.joinPackage.key` | `package` | Key in that Secret. |
| `mesh.authority.existingSecret` | `""` | Required. Secret holding the bundle from `meshuptime authority create`. |
| `mesh.authority.key` | `bundle.json` | Key in that Secret. |
| `mesh.joinToken.existingSecret` | `""` | Required. Secret holding the join token (at least 32 bytes) members admit each other with. Admin-equivalent. |
| `mesh.joinToken.key` | `token` | Key in that Secret. |
| `mesh.bootstrapToken.existingSecret` | `""` | Optional bootstrap token of your own (at least 32 random bytes). Unset, `<f>-0` generates one and logs it once. Either way it is revoked by console setup, or by `DELETE /api/v1/tokens/{id}`. |
| `mesh.bootstrapToken.key` | `token` | Key in that Secret. |
| `mesh.exposure.mode` | `clusterIP` | `clusterIP`: each pod's own Service is its address, inside the cluster. `loadBalancer`: each pod's Service is a LoadBalancer (UDP 8787, TCP 8790/8791) for a mesh across clusters. |
| `mesh.exposure.loadBalancer.ips` | `[]` | One address per ordinal, at least `mesh.replicas`, all in `mesh.ipFamily`. Editing it rolls the members. |
| `mesh.exposure.loadBalancer.sourceRanges` | `[]` | Required in `loadBalancer` mode: the CIDRs that may reach the members' addresses (`loadBalancerSourceRanges`). |
| `mesh.exposure.loadBalancer.annotations` | `{}` | On every member's Service. |
| `mesh.exposure.loadBalancer.loadBalancerClass` | `""` | Empty: the cluster's default. |
| `mesh.persistence.storageClass` | `""` | Empty: the default StorageClass. `-`: none. |
| `mesh.persistence.size` | `5Gi` | Per member. |
| `mesh.persistence.accessModes` | `[ReadWriteOnce]` | |
| `mesh.passkeys.rpId` | `""` | WebAuthn relying party id; rendered only when set. Must be the same on every member. |
| `mesh.passkeys.rpName` | `meshuptime` | |
| `mesh.passkeys.origins` | `[]` | Every browser origin. With `web.enabled`, include `https://<hostname>` for each gateway host. |
| `mesh.trustedProxies` | `[]` | CIDRs whose `X-Forwarded-For` is trusted. With `web.enabled`, the console pods; otherwise the gateway's pods. |
| `mesh.rolloutPartition` | `0` | Keep ordinals below this number on the previous template during an upgrade. Lower it to zero to finish the roll. |
| `mesh.config` | `{}` | Server TOML keys merged under the chart's own (the chart wins). Unknown keys stop the server. To monitor in-cluster targets set `monitoring.allow_targets`. |
| `mesh.resources` | `{}` | |
| `mesh.nodeSelector` | `{}` | |
| `mesh.tolerations` | `[]` | |
| `mesh.affinity` | `{}` | Empty: prefer spreading members across nodes. |
| `mesh.topologySpreadConstraints` | `[]` | |
| `mesh.podAnnotations` | `{}` | |
| `mesh.podLabels` | `{}` | |
| `mesh.pdb.enabled` | `true` | |
| `mesh.pdb.maxUnavailable` | `1` | |
| `mesh.startupBudgetSeconds` | `300` | The startupProbe's budget: a multiple of 5, at least 120. Auto-join gives up a minute earlier. |
| `mesh.terminationGracePeriodSeconds` | `60` | A member's worst-case shutdown is about 42 s. |
| `web.enabled` | `false` | The admin console (Caddy) with sticky routing to the ready members. |
| `web.image.repository` | web image | |
| `web.image.tag` | `""` | Empty: the chart's `appVersion`. Set it (or the digest) when installing from a checkout. |
| `web.image.digest` | `""` | As `image.digest`. |
| `web.image.pullPolicy` | `IfNotPresent` | |
| `web.replicas` | `2` | |
| `web.cookieSecret.existingSecret` | `""` | Required with `web.enabled`: Secret holding the `mu_lb` cookie key (no whitespace, braces, quotes, backslashes or line breaks). |
| `web.cookieSecret.key` | `secret` | Key in that Secret. |
| `web.trustedProxies` | `[]` | CIDRs of gateways allowed to forward the client address to Caddy. Also configure `mesh.trustedProxies` for the web pods on the next hop. |
| `web.resources` | `{}` | |
| `gateway.enabled` | `false` | Exposes the API (and the console) outside the cluster. Never the mesh ports. |
| `gateway.kind` | `httpRoute` | `httpRoute` or `ingress`. |
| `gateway.hostnames` | `[]` | Host names served. |
| `gateway.httpRoute.parentRefs` | `[]` | The Gateways to attach to (required for `httpRoute`). |
| `gateway.httpRoute.annotations` | `{}` | |
| `gateway.ingress.className` | `""` | |
| `gateway.ingress.annotations` | `{}` | |
| `gateway.ingress.tls` | `[]` | `[{secretName, hosts}]`. |
| `gateway.timeouts.request` | `3600s` | Longest request; event streams are long-lived. |
| `networkPolicy.enabled` | `false` | Needs a CNI that enforces NetworkPolicy. |
| `networkPolicy.flavor` | `kubernetes` | `kubernetes` or `cilium`. |
| `networkPolicy.ingressFrom.namespaceSelector` | unset | Who may reach the API (and the console) besides the mesh: the gateway's namespace. Unset on both: nobody. |
| `networkPolicy.ingressFrom.podSelector` | unset | With both selectors set a peer must match both. |
| `networkPolicy.metricsFrom.namespaceSelector` | unset | Namespaces that may scrape 9464. Unset: nobody. An empty selector (`{}`, empty `matchLabels` or `matchExpressions`) is rejected. |
| `networkPolicy.spanningCIDRs` | `[]` | Other clusters' egress source ranges that may reach 8787/8790/8791. |
| `networkPolicy.dns.namespace`, `networkPolicy.dns.podLabels` | `kube-system`, `k8s-app: kube-dns` | Where member and web pods may send DNS queries on TCP/UDP 53. |
| `networkPolicy.egress.allowAll` | `true` | `false`: the pods reach only the mesh, `spanningCIDRs` and kube-dns. |
| `metrics.enabled` | `false` | A Service for port 9464. |
| `metrics.serviceMonitor.enabled` | `false` | A Prometheus Operator `ServiceMonitor`; needs `metrics.enabled`. |
| `metrics.serviceMonitor.interval` | `30s` | |
| `metrics.serviceMonitor.labels` | `{}` | e.g. the release label your Prometheus selects on. |

## Releasing and reproducibility

- Base images are pinned by index digest. Refresh them deliberately; the comment at the top of each Dockerfile in `deploy/docker/` says how.
- A `vX.Y.Z` tag (or `vX.Y.Z-<pre-release>`) publishes the images and the chart at version `X.Y.Z` to
  `oci://ghcr.io/meshuptime/charts/meshuptime`, with the image digests stamped in. The archive is
  byte-reproducible.
- Consumers pin both the version and the digest.

Development tooling: `cargo xtask helm tools|lint|test|package|e2e`. See the [developer guide](../../../docs/development.md#helm-chart).
