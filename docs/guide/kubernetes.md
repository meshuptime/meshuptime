---
sidebar:
  order: 4
---

# Kubernetes

The Helm chart in `deploy/helm/meshuptime` runs a mesh of full members as a StatefulSet. Each member runs the server
and supervises its own Corrosion agent ([ADR-0017](../adr/0017-unified-mesh-orchestration.md)); members form, join
and scale the mesh from configuration. The design is in [ADR-0021](../adr/0021-kubernetes-deployment.md), and
every value is in the chart README (`deploy/helm/meshuptime/README.md`).

The commands below assume namespace `meshuptime` and release name `meshuptime`, so the chart's resource prefix `<f>`
is `meshuptime` (members `meshuptime-0`, `meshuptime-1`, …). A release name that does not contain `meshuptime` gives
`<release>-meshuptime`. You need Kubernetes 1.30 or newer, a StorageClass that provides volumes, and a Helm that
installs OCI charts. Every pod meets the PodSecurity `restricted` profile, so the namespace can enforce it
(`pod-security.kubernetes.io/enforce=restricted`).

## Install

The chart never generates secrets. Create them first, in the release's namespace.

**1. The authority bundle.** It holds the mesh's cluster id and CA private key, and is created offline with a
`meshuptime` binary (or the node image):

```sh
meshuptime authority create --out bundle.json      # mode 0600; refuses to overwrite
kubectl create namespace meshuptime
kubectl -n meshuptime create secret generic meshuptime-authority --from-file=bundle.json=bundle.json
```

Back `bundle.json` up before you delete it (see [Back up the authority](#back-up-the-authority)). Every member
imports it, so every member is an authority.

**2. The join token.** Members present it to each other when they auto-join. It must be at least 32 bytes:

```sh
openssl rand -hex 32 | tr -d '\n' > token
kubectl -n meshuptime create secret generic meshuptime-join-token --from-file=token=token
```

Treat the join token as an administrator credential. Whoever presents it to a member's enrollment listener (port
8791) is admitted as a full member, and a full member is trusted for every replicated write: it can forge any row,
users and credentials included ([ADR-0013](../adr/0013-mesh-security-and-trust.md)). Keep 8791 inside the cluster
(the default), and see [Rotate the join token](#rotate-the-join-token).

**3. A bootstrap token (optional).** It creates the first administrator, in the console or through the API. If you
make none, `meshuptime-0` generates one when it founds the mesh and logs it once (see
[First administrator](#first-administrator)). Make your own when you want a token you control, or can't read the logs
of the first start.

The token must be random and at least 32 bytes. A value that starts with a token prefix (`mus_`, `mut_`, `mue_`,
`muc_`, `mub_`) is refused, because its credential id is derived from it and shown in token listings and the audit log.

```sh
openssl rand -hex 32 | tr -d '\n' > bootstrap
kubectl -n meshuptime create secret generic meshuptime-bootstrap-token --from-file=token=bootstrap
```

**4. Install the chart.** Choose a chart version from
[GitHub Releases](https://github.com/meshuptime/meshuptime/releases) and verify its digest. For example:

```sh
helm install meshuptime oci://ghcr.io/meshuptime/charts/meshuptime \
  --version 0.1.0-rc.3 --namespace meshuptime \
  --set mesh.authority.existingSecret=meshuptime-authority \
  --set mesh.joinToken.existingSecret=meshuptime-join-token \
  --set mesh.bootstrapToken.existingSecret=meshuptime-bootstrap-token   # omit if you made no token
kubectl -n meshuptime rollout status statefulset/meshuptime
```

Use a values file for anything longer. Ordinal 0 founds the mesh from the bundle unless another member answers; the
others auto-join. A member is Ready once it has joined and synced.

**From a checkout.** The chart in this repository (`deploy/helm/meshuptime`) pins no image digests; a released chart
has them stamped in. Set both image tags to match an available release, or build and supply your own images:

```sh
helm install meshuptime ./deploy/helm/meshuptime --namespace meshuptime \
  --set image.tag=v0.1.0-rc.3 --set web.image.tag=v0.1.0-rc.3 \
  --set mesh.authority.existingSecret=meshuptime-authority \
  --set mesh.joinToken.existingSecret=meshuptime-join-token
```

`image.digest` and `web.image.digest` pin by digest instead.

## First administrator

No command is needed. One bootstrap token creates the first administrator, in the console or through the API
([ADR-0024](../adr/0024-first-run-setup.md)). It is revocable and listed with the other tokens.

**1. Get the token.**
- **Your own:** the Secret from step 3 of the install.
- **Generated:** with no Secret, `meshuptime-0` generates a token when it founds the mesh and logs it once, in its
  "bootstrap token generated" line. The log is JSON (the default; `mesh.config.log.format: pretty` changes it), so read
  the `bootstrap_token` field:

  ```sh
  kubectl -n meshuptime logs meshuptime-0 | grep -o '"bootstrap_token":"[^"]*"' | cut -d'"' -f4
  ```

  The token works on every member, because it is replicated. Only the founder logs it, and only once: a restart does not
  generate another. If the pod's container restarted, use `kubectl -n meshuptime logs meshuptime-0 --previous`.
  A `log.filter` above `info` suppresses this line; a later change of log level cannot recover it.

  An existing mesh created before first-run setup has no founder marker. Upgrading it does not mint or log a
  token. If no administrator has enrolled, supply your own Secret with `mesh.bootstrapToken.existingSecret` when
  upgrading; a member inserts the credential after it observes peer sync. Wait for **every member and the
  console** to finish upgrading before enrolling: older builds do not enforce bootstrap revocation.
  For an existing single-node mesh with no peer, use the local CLI recovery below.

**2. Create the administrator.**
- **In the console:** open `/setup` on the console, enter the bootstrap token and a username, and register a passkey.
  Finishing the passkey revokes the token. If the ceremony fails or the page reloads, enter the same token and username
  again to resume. With the console on and no gateway yet, use
  `kubectl -n meshuptime port-forward service/meshuptime-web 8080:8080` and open `http://localhost:8080/setup` (passkeys
  need the right origin; see [Passkeys](#passkeys)). `setup_required` in `GET /api/v1/auth/config` is true until any
  user has a passkey, and the console sends you to `/setup` while it is.
- **Headless:** use the token as a bearer credential, with no console. It can create users and cluster tokens (for
  Terraform, for example). Use `POST /api/v1/users` for a user or `POST /api/v1/tokens` for a cluster token.

**3. Revoke the token** when you no longer need it (see [Revoke the bootstrap token](#revoke-the-bootstrap-token)).
Console setup revokes the token it used. A headless token stays live until you revoke it.

**If it doesn't work.**
- `bootstrap-invalid` (401): the token is wrong or already revoked. Find or make another, as below.
- `setup-complete` (409): a user already has a passkey. Sign in at `/login`.
- `username-taken` (409): choose another username.
- Lost token, and the log is gone: set `mesh.bootstrapToken.existingSecret` to a Secret of your own and
  `helm upgrade`, or create the administrator on a member with the CLI, which needs no token:

  ```sh
  kubectl -n meshuptime exec meshuptime-0 -- \
    meshuptime users create-admin --username admin --config /etc/meshuptime/meshuptime-0.toml
  # enrollment token: mue_...
  ```

  Open `https://<your host>/enroll#token=<token>` and register a passkey. The CLI is also how you recover a lost
  administrator after setup.
- The bootstrap token works only while the mesh's storage is up: it is checked against the replicated store.

## Expose it

The members' API listens on 8080. The chart can put a gateway in front of it and, optionally, the admin console.

- **Gateway.** `gateway.enabled=true` with `gateway.kind: httpRoute` (a Gateway API `HTTPRoute`; set
  `gateway.httpRoute.parentRefs`) or `ingress`. `gateway.hostnames` lists the host names. The route never reaches the
  mesh ports (gossip 8787, peer 8790, enrollment 8791, metrics 9464).
- **Console.** `web.enabled=true` runs Caddy with the console and proxies the API to the ready members. It needs
  `web.cookieSecret.existingSecret`, a Secret with the key of its `mu_lb` cookie:

  ```sh
  openssl rand -hex 32 | tr -d '\n' > cookie
  kubectl -n meshuptime create secret generic meshuptime-web-cookie --from-file=secret=cookie
  ```

  The value must contain no whitespace, braces, quotes, backslashes or line breaks. A trailing newline from
  `--from-file` makes the console crash-loop, hence `tr -d '\n'` above. Rotating the Secret moves every browser to a
  new member once, and applies only when the web pods restart.
- **Trusted proxies.** With `web.enabled`, set `web.trustedProxies` to the CIDRs of the gateways that sanitize
  `X-Forwarded-For`. Caddy works from the nearest trusted hop outwards and sends one resolved client address to
  the API. Set `mesh.trustedProxies` to the console pod CIDRs so members honor it for per-IP login limits.
  Without the console, trust the gateway directly on the member. An empty trust list ignores forwarded addresses.
- **Sticky routing.** The console keeps each browser on one member with the `mu_lb` cookie. It has no active health
  checks: a member that fails or answers 503 three times within 30 s sits out for 30 s. With `mesh.replicas: 1` that
  leaves the console without an API for 30 s.

### Passkeys

WebAuthn checks the browser origin. Set the relying party in `mesh.passkeys`:

```yaml
mesh:
  passkeys:
    rpId: monitor.example.com        # the host name, or a parent domain of it
    origins: ["https://monitor.example.com"]
```

Every browser origin must be listed, and `rp_id` must be the same on every member (the chart renders the same value
for all). With `web.enabled` behind the gateway, the origin is `https://<hostname>` for each `gateway.hostnames`
entry; the chart checks that at render time. A passkey ceremony keeps its state in one member's memory, so a browser
must stay on one member.

**With `web` off,** nothing in the chart gives stickiness. The gateway must provide session affinity for the API,
otherwise passkey sign-in breaks intermittently.

## Spanning clusters and joining an existing mesh

By default each member's per-pod ClusterIP Service is its stable address, reachable inside the cluster only.

**Exposing members to other clusters** (`mesh.exposure.mode: loadBalancer`):

```yaml
mesh:
  replicas: 3
  exposure:
    mode: loadBalancer
    loadBalancer:
      ips: ["192.0.2.10", "192.0.2.11", "192.0.2.12", "192.0.2.13"]   # one per ordinal, at least mesh.replicas
      sourceRanges: ["198.51.100.0/24", "10.42.0.0/16"]               # required: who may reach them (below)
      annotations: {}                                                  # e.g. your load balancer's pool
networkPolicy:
  enabled: true
  spanningCIDRs: ["198.51.100.0/24"]                                   # the other clusters' egress sources
```

- Each member's Service is a LoadBalancer for UDP 8787 (gossip) and TCP 8790 (peer protocol) and 8791 (enrollment),
  with `externalTrafficPolicy: Local`. It never exposes the API.
- **`sourceRanges` is required in this mode**, and the chart refuses to render without it. It becomes each Service's
  `loadBalancerSourceRanges`. The addresses publish the enrollment listener, where the join token admits a full member,
  and the join token is admin-equivalent (see [Install](#install)). List only:
  - the other clusters' **egress source** ranges, what their members' traffic arrives as (not their LoadBalancer
    IPs);
  - the ranges this release's own members reach the addresses from. Members dial their own and each other's
    load-balanced address, and on kube-proxy clusters that traffic keeps the pod's address, so include the cluster's pod
    CIDR.
- Turn on `networkPolicy.enabled` as well, with `networkPolicy.spanningCIDRs` listing the other clusters' egress
  source ranges. The policy restricts the pods themselves, whatever the load balancer path does with source ranges.
- Every address in `ips` must be in `mesh.ipFamily` (see [IPv6](#ipv6)); the chart checks it.
- `ips[i]` belongs to member `i`. Keep spare addresses for scaling up; scaling into spares already listed rolls nothing.
- **Editing `ips` moves members.** It rolls every member, one at a time, and each member whose address changed
  advertises the new one and renews its certificate for it. An address change has been seen to freeze Corrosion's ring
  recalculation upstream (Corrosion #569, see [orchestration](../architecture/orchestration.md)), which is why
  addresses are pinned in the first place: move one member per upgrade, and check that the mesh view shows every member
  alive before the next. Members scaled away keep their Service and its address (see [Scale](#scale)).
- The chart requests each address as `loadBalancerIP`, which Kubernetes deprecates but MetalLB and Cilium still honour.

**Joining an existing mesh** (`mesh.bootstrap.mode: join`):

The new release's members must reach the existing members' gossip, peer and enrollment ports, and the other way round.
The package names the existing members' enrollment endpoints, their advertised addresses. In clusterIP mode those are
in-cluster DNS names (`<f>-<i>.<namespace>.svc.<clusterDomain>`), so from another cluster this in practice means the
existing release runs in loadBalancer mode with the new cluster's egress range in its `sourceRanges` (or some other
route between the clusters), and so does the new release, for the traffic back.

1. Mint a package for the new release's first pod on the existing mesh, through the enrollment API of any member. The
   node image is distroless (no shell, no `cat`, no `tar`), so `kubectl exec … cat` and `kubectl cp` do not work: use
   a port-forward. The call needs a bootstrap token or a session made in the last 15 minutes (`mesh:write`; API
   tokens cannot admit nodes). The name must be the new release's pod name (`<f>-0`), and a package works once, for at
   most 7 days (`ttl_minutes` up to 10080):

   ```sh
   kubectl -n meshuptime port-forward pod/meshuptime-0 8080:8080 &
   # The header comes from a file descriptor, so the token stays off curl's command line.
   curl -sS --fail-with-body -X POST http://localhost:8080/api/v1/mesh/enrollments \
     -H @<(printf 'Authorization: Bearer %s' "$(cat bootstrap)") \
     -H 'Content-Type: application/json' \
     -d '{"name": "new-meshuptime-0", "ttl_minutes": 60}' | jq -r .package > pkg
   kill %1
   kubectl create namespace other
   kubectl -n other create secret generic meshuptime-package --from-file=package=pkg
   rm pkg
   ```

   The answer is shown once (`Cache-Control: no-store`). `meshuptime node enroll --out <file>` mints the same package,
   but writes it to a file inside the pod, which you cannot read back out of a distroless image.
2. In the new release's namespace, create the same authority Secret from the same bundle, and its own join token.
3. Install with `mesh.bootstrap.mode=join` and `mesh.bootstrap.joinPackage.existingSecret=meshuptime-package`.
   Ordinal 0 joins with the package; the other ordinals auto-join through the new release's own members.

The new release does **not** need the old release's join token. Whoever holds any release's token can add a full
member, so the set of tokens that can admit members is the union of all releases' tokens.

If a join-mode `<f>-0` loses its volume, it finds its package spent (or expired), logs a warning and rejoins through
the release's other members, as a new node (revoke its old id, see
[A member lost its volume](#a-member-lost-its-volume)). It never founds a mesh. Only a release of one member (`mesh.replicas: 1`) has no other member to ask: put a fresh
package in the Secret first (step 1), then restart the pod.

## IPv6

`mesh.ipFamily` picks the one address family the members use: `IPv4` (the default) or `IPv6`.

- Every listener binds `0.0.0.0` (IPv4) or `[::]` (IPv6): the API (8080), metrics (9464), gossip (8787), peer (8790)
  and enrollment (8791). Corrosion's own API stays on `127.0.0.1:8788`.
- Every Service of the members is single-stack in that family, so a member's own Service name resolves to exactly one
  address, the one it advertises.
- In loadBalancer mode every `ips` entry must be in that family; the chart checks it at render time.
- The server refuses to start when a mesh listener (`gossip_listen`, `peer_listen`, `enroll_listen`) is in another
  family than the address it advertises. `[::]` counts as IPv6 only, because binding it fails where a pod has no IPv6.

The cluster must give pods and Services addresses in the family you pick. Dual-stack is not supported.

## Monitoring from the cluster

Every pod runs the monitoring engine. It probes only globally routable addresses unless you open ranges, so monitors for
in-cluster Services are refused until you list the ranges:

```yaml
mesh:
  config:
    monitoring:
      allow_targets: ["10.42.0.0/16", "10.43.0.0/16"]   # your pod and Service ranges
```

`mesh.config` is merged under the keys the chart owns (the chart's keys win). Unknown keys stop the server.

## NetworkPolicy

`networkPolicy.enabled=true` restricts what reaches the pods. `flavor` is `kubernetes` (a `NetworkPolicy`) or `cilium`
(a `CiliumNetworkPolicy`).

- API access comes from `networkPolicy.ingressFrom` (your gateway's namespace and pod selector), metrics from
  `metricsFrom`, and other clusters from `spanningCIDRs`.
- Leave a selector out to admit nobody. A selector must select something: `{}`, an empty `matchLabels` or an empty
  `matchExpressions` is rejected at render time, because Kubernetes reads an empty selector as "everyone".
- Egress is allow-all by default, because monitors probe arbitrary targets. With `egress.allowAll: false` the pods
  reach only each other (8787, 8790, 8791, 8080), `spanningCIDRs`, and cluster DNS.
- The web pods reach only the members' API (8080) and DNS. Set `networkPolicy.dns.namespace` and
  `networkPolicy.dns.podLabels` to select your cluster's DNS pods. The defaults select `k8s-app: kube-dns` in
  `kube-system`. A host-local DNS cache may also need a CNI-specific rule for its address.
- Cilium delivers Gateway traffic as the `reserved:ingress` entity, not as pods in the gateway's namespace, and
  `ingressFrom` can only name namespaces and pods. With the Cilium Gateway, add one `CiliumNetworkPolicy` beside the
  release that admits `fromEntities: [ingress]` to the console pods on port 8080 (verified on Cilium 1.20).

## Scale

Change **`mesh.replicas`** and run `helm upgrade`. Never `kubectl scale`: a pod the chart has not rendered a config for
(`/etc/meshuptime/<pod>.toml`) fails at startup. New members auto-join.

If someone did run `kubectl scale`, scale back with Helm and force the conflict. Helm 4 applies server-side, and
`kubectl scale` made kubectl an owner of the StatefulSet's `.spec.replicas`, so the next upgrade that changes
`mesh.replicas` fails with `conflict with "kubectl" with subresource "scale"`. Forcing sets the count back and takes
the field from kubectl; later upgrades need no flag:

```sh
helm upgrade meshuptime <chart> --namespace meshuptime --reset-then-reuse-values --force-conflicts
```

Scaling down keeps the removed members' volumes (PVC retention `Retain`) and their own Services `<f>-<i>`
(`helm.sh/resource-policy: keep`). Helm stops tracking those Services, but leaves them in place, so a member scaled
back up has its identity, its address and the certificate issued for it: it continues as the same node, and nothing
renews. Helm adopts the Service again on the way up. A member gone for good needs cleaning up by hand: revoke its id
(as below), then delete its volume and its Service:

```sh
kubectl -n meshuptime delete pvc data-meshuptime-<i>
kubectl -n meshuptime delete service meshuptime-<i>
```

A member scaled away for longer than its certificate's validity cannot renew itself when it returns; see below.

## A member lost its volume

A deleted PVC makes the pod re-enroll under the same name with a **new node id**. The old identity stays in the mesh as
a ghost. Revoke it from another member. The command runs on the member you exec into and reads that member's own
config, so when the one in trouble is `meshuptime-0`, change both the pod name and the `--config` file (to
`meshuptime-1` and `/etc/meshuptime/meshuptime-1.toml`):

```sh
kubectl -n meshuptime exec meshuptime-0 -- \
  meshuptime node revoke <old node id> --config /etc/meshuptime/meshuptime-0.toml
```

**Do not delete `meshuptime-0`'s volume while no other member is up.** Ordinal 0 founds the mesh when no member
answers, so it would start a fresh, empty database for the same mesh (the bundle's cluster id and CA). Bring the other
members back first, so it rejoins through them.

`GET /api/v1/mesh` and the console list the members and their ids.

A sponsor answers `already-enrolled` when the requested node ID is already a member or has been revoked.
A lost join reply can be retried by the same join process; the error alone is not a reason to discard a volume.
Check the ID against the surviving members. If it belongs to a decommissioned member and you intend to replace
its volume, revoke that old ID from a healthy member, then replace only the failed pod's PVC:

```sh
kubectl -n meshuptime exec meshuptime-0 -- meshuptime node revoke <id> --config /etc/meshuptime/meshuptime-0.toml
kubectl -n meshuptime delete pvc data-meshuptime-<i> --wait=false
kubectl -n meshuptime delete pod meshuptime-<i>
```

**Expired certificate.** A pod scaled down for longer than the certificate validity (`cert_validity_ms`, 30 days)
cannot renew itself when it returns. Delete its PVC and it auto-joins again; revoke the old id as above.

**Readiness after a lost volume.** An admitted full member stays out of the ready endpoints until it observes initial
replication. A restart alone does not clear that gate. Keep a healthy member reachable while replacing volumes.
Kube-proxy can retain the old UDP mapping for a per-member Service after the pod changes. Patched Corrosion rotates
its outgoing socket on a failed connection or a changed peer actor, so new attempts can reach the replacement pod.
The old identity still needs explicit revocation. `GET /api/v1/system` reports the cluster UUID of the replacement.
An older single-member release without a founder marker or a verified-sync receipt has no peer to verify against;
for that upgrade set `mesh.config.mesh.require_verified_warmup=false`. A newly founded single-member mesh uses the
founder policy automatically.

## Upgrade

The release tag pipeline's `chart` job provides `release-proof.json` beside the verified `.tgz`.
It records the tag and commit, all four image indexes and their Linux platform digests, and the
chart manifest and layer digests. For a vendored install, compare the package's SHA-256 to the
**layer** digest. The manifest digest identifies the OCI manifest, not the archive.

```sh
helm upgrade meshuptime oci://ghcr.io/meshuptime/charts/meshuptime \
  --version <new version> --namespace meshuptime --reset-then-reuse-values
kubectl -n meshuptime rollout status statefulset/meshuptime
# When web.enabled is true:
kubectl -n meshuptime rollout status deployment/meshuptime-web
```

**Volumes are fixed at install.** `mesh.persistence.size`, `storageClass` and `accessModes` go into the StatefulSet's
`volumeClaimTemplates`, which Kubernetes does not let change, so an upgrade that changes them fails. To grow the volumes
on a StorageClass that allows expansion, resize each PVC, then replace the StatefulSet object without touching its pods
and upgrade with the new size (the new StatefulSet adopts the running pods and their volumes):

```sh
kubectl -n meshuptime patch pvc data-meshuptime-<i> -p '{"spec":{"resources":{"requests":{"storage":"20Gi"}}}}'
kubectl -n meshuptime delete statefulset meshuptime --cascade=orphan
helm upgrade meshuptime <chart> --namespace meshuptime --reset-then-reuse-values --set mesh.persistence.size=20Gi
```

Moving to another StorageClass replaces volumes: after the same orphaning upgrade with the new `storageClass`, move
the members one at a time as in [A member lost its volume](#a-member-lost-its-volume) (delete the PVC and the pod, wait
for the member to rejoin, revoke its old id), starting with a member other than `meshuptime-0`.

Members roll one at a time, and a PodDisruptionBudget (`maxUnavailable: 1`, on by default) guards voluntary
disruptions. A configuration change rolls the members through the `checksum/config` annotation. Schema changes
are additive; [schema rollout](../architecture/schema-rollout.md) explains which writes can be held back
while versions are mixed.
The node image bundles the schema with the binary, so a single `helm upgrade` rolls both together. Where a release
adds a column the new build writes on every outbox row (schema 7), notifications written by upgraded members stay
unapplied on members not yet upgraded until those restart (verified against the pinned Corrosion binary), so incident notifications
owned by an older member wait for it to roll. Either roll promptly, or build a schema-first image (old binary, new
schema) and roll it first. Add `announcement` to channels only after every member runs the build.
`--reset-then-reuse-values` starts with the new chart's defaults (including its pinned images), then reapplies
your previous overrides. If you explicitly set `image.digest` or `web.image.digest`, update those overrides too.
`--reuse-values` alone keeps the **old chart defaults**: on a dry run from rc.1 it omitted the required
`web.trustedProxies` and `networkPolicy.dns` values. The schema rejects missing or renamed keys.

## Rotate the join token

Members present the join token only to be admitted; a member that has joined never uses it again, so rotating it
affects no running member. Replace the Secret's value, then roll the members so their enrollment listeners load the
new one (each reads it at startup):

```sh
openssl rand -hex 32 | tr -d '\n' > token
kubectl -n meshuptime create secret generic meshuptime-join-token --from-file=token=token \
  --dry-run=client -o yaml | kubectl apply -f -
rm token
helm upgrade meshuptime <chart> --namespace meshuptime --reset-then-reuse-values \
  --set-string mesh.podAnnotations.join-token-rotated="$(date +%s)"
kubectl -n meshuptime rollout status statefulset/meshuptime
```

A member that must join during the roll (after a lost volume, say) can meet a sponsor that still holds the old token.
It is refused (`invalid-join-token`), exits, and succeeds once the roll is done. In a mesh of several releases each
release has its own token; rotate each one.

## Revoke the bootstrap token

Console setup revokes the token it used. Revoke any other bootstrap token yourself once it has done its job, such as
one that created the first administrator headless, or a second one a resumed setup left live. Revoking applies to
every member within about a second and does not restart anything.

List the bootstrap tokens and delete the one to revoke, as an administrator or with a bootstrap token itself (a
port-forward to a member works; `GET /api/v1/auth/session` shows the id of the token you are calling with):

```sh
# Bash or zsh; TOKEN_FILE contains the token, ID is the credential id from the listing.
curl -fsS -H @<(printf 'Authorization: Bearer %s\n' "$(cat "$TOKEN_FILE")") \
  'http://localhost:8080/api/v1/tokens?kind=bootstrap'
curl -fsS -X DELETE -H @<(printf 'Authorization: Bearer %s\n' "$(cat "$TOKEN_FILE")") \
  "http://localhost:8080/api/v1/tokens/$ID"
```

A revoked token stays revoked. The Secret may stay mounted: a member that still has the file sees the revoked
credential and ignores it. To remove the file as well, drop the Secret from the release:

```sh
helm upgrade meshuptime <chart> --namespace meshuptime --reset-then-reuse-values --set mesh.bootstrapToken.existingSecret=""
kubectl -n meshuptime delete secret meshuptime-bootstrap-token
```

Removing **or replacing** the Secret does not revoke its old token. Revoke the replicated credential first.

**After recovering a lost founder.** If `meshuptime-0` lost its volume while no other member was up, it founded the
mesh again and may have generated and logged a new token, even though setup finished long ago. After such a recovery,
list the `bootstrap` tokens and revoke any you didn't expect. A founder that lost only its database, with its data
directory intact, never generates again. With no other member to sync from, recover a wiped mesh of one with
`meshuptime users create-admin`.

## Back up the authority

The bundle holds the CA private key. Lose every copy and a mesh whose members all lose their volumes cannot be
rebuilt; leak it and anyone can mint node certificates. Keep a copy in a secret store outside the cluster.

The key is not only in the Secret. Every member imports the bundle at startup, so every member's volume holds the CA
key too (`authority/ca.key` in its data directory). ADR-0013 keeps the CA key off nodes; this chart does not. Anyone
who can read a member's volume, or a snapshot or backup of it, can mint certificates, so protect volume snapshots and
backups like the bundle itself.

To read the bundle back from the cluster:

```sh
kubectl -n meshuptime get secret meshuptime-authority -o jsonpath='{.data.bundle\.json}' | base64 -d > bundle.json
```

Store the file like a root password and delete the local copy. Anyone who can read Secrets in the namespace can read the
key, so restrict that access.

## Metrics

`metrics.enabled=true` adds a Service for port 9464 (`/metrics`), and `metrics.serviceMonitor.enabled=true` a Prometheus
Operator `ServiceMonitor` (set `metrics.serviceMonitor.labels` to what your Prometheus selects on). With
`networkPolicy.enabled`, `networkPolicy.metricsFrom` names the namespaces that may scrape; empty means nobody.

## Uninstall

```sh
helm uninstall meshuptime --namespace meshuptime
```

The members' volumes and their own Services (`<f>-<i>`) outlive the release, on purpose: a reinstall with the same
values comes back as the same members at the same addresses. To remove them too:

```sh
kubectl -n meshuptime delete pvc,service -l app.kubernetes.io/instance=meshuptime,app.kubernetes.io/component=mesh
```

In loadBalancer mode the kept Services also keep their load-balanced addresses (and, on a cloud, their load
balancers) until you delete them.

## Not supported yet

- `api` and `worker` only pods. Every pod is a full member.
- Mounting notification secrets. `notifications.secrets` and `notifications.smtp.password_file` name files on each
  node, and the chart has no value yet to mount a Secret for them, so channels that need a node-local secret cannot
  be configured through `mesh.config`.
- A replicated WebAuthn challenge store, so browsers need stickiness today.
- Corrosion's own logs on stdout.
- `hostNetwork` exposure.
- Self-renewal of an expired certificate.
