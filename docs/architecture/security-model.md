# Security and trust model

Spec §22 asks for the trust boundaries and the consequences of a compromised enrolled node to be documented. This page
describes the current milestone. Items marked **(later)** are designed but not built yet.

## 1. Trust boundaries

```
 untrusted clients ──HTTPS(proxy)──▶ [B1] meshuptime public API  (session cookie, API token or bootstrap token)
                                          │
                                     [B2] per-node private network / loopback
                                          ▼
                                     Corrosion HTTP API (bearer token; never published)
                                          │
                                     [B3] gossip QUIC/UDP 8787, post-quantum mutual TLS (ADR-0016)
                                          ▼
                                     other enrolled nodes (fully trusted for control-plane writes)
```

- **B1 — public API** (ADR-0015).
  - **Callers.** Passkey users with roles sign in to browser sessions; automation uses scoped API tokens; the
    bootstrap token (user-defined or generated and logged once, ADR-0024) covers first setup, and the node's CLI
    covers recovery.
  - **Every operation declares its rule in OpenAPI.** A test checks all of them against nine kinds of caller.
    Public: `/livez`, `/readyz` (booleans only), `/openapi.json`, `/docs`, the sign-in and enrollment ceremonies, and
    the auth configuration.
  - **Reachable before sign-in, but not open: first-run setup.** `POST /api/v1/setup` is authenticated by the
    bootstrap token alone. It creates the first administrator while no user has a passkey, and finishing that
    administrator's enrollment revokes the calling bootstrap token. Any other credential gets 403; no token, or a
    wrong or revoked one, gets 401 `bootstrap-invalid`. It is rate-limited per client address before the token is
    checked, with the enrollment ceremonies' budget.
  - **Session cookies.**
    - `__Host-meshuptime-session` with `HttpOnly; Secure; SameSite=Lax; Path=/`.
    - State-changing requests need `X-CSRF-Token` (HMAC of the session token, never stored).
    - Sign-in and enrollment finish only accept JSON (login CSRF).
  - **Credentials are only ever stored as hashes.** Sessions, API tokens and enrollment links replicate as SHA-256
    hashes, never plaintext. Every one is compared in constant time.
  - **Personal access tokens cannot outgrow their owner.** Their scopes are intersected with the owner's current role.
    Cluster tokens (ADR-0022) have no owner: they are bounded by their scopes alone, outlive any user, and are listed
    and revoked by administrators. Neither kind can mint credentials.
  - **Sensitive actions need a sign-in within 15 minutes:** role and status changes, deletion, passkey removal and
    minting.
  - Errors use Problem Details and never contain SQL, internal errors or secrets.
  - Body limits, a request timeout, load shedding, per-IP sign-in rate limits and deny-by-default CORS are applied.
    An optional `[http.principal_rate_limit]` table also caps authenticated API traffic on each node. Set
    `per_minute` (1–100,000) and `burst` (1–10,000); omitted fields in that table default to 600 and 200.
    Leave the whole table out for no general quota. A user's sessions and personal tokens share one bucket;
    each cluster token has its own, and bootstrap credentials share the bootstrap actor's bucket. Requests
    above budget return `429 rate-limited` with `Retry-After` in seconds. Health probes and anonymous routes
    do not spend it. The existing sign-in, setup, ping, public-page and concurrent-stream limits still apply.
- **B2 — Corrosion API.**
  - It has no TLS and compares its token in non-constant time. It therefore listens only on loopback and the node's
    private network, and is never published.
  - The app reads the token from a file. The agent runs with a clean environment, because Corrosion takes
    configuration overrides from unprefixed environment variables.
  - The agent's Unix admin socket lives in a private directory accessible to the node user.
- **B3 — gossip** (ADR-0016).
  - **Protocol.** TLS 1.3 with X25519MLKEM768 key exchange and ML-DSA-65 certificates, over the patched Corrosion.
  - **Mutual authentication** is mandatory. There are no session tickets, so no resumption and no 0-RTT.
  - **Only authority nodes hold the CA private key.** Protect those volumes and keep a protected offline export.
  - **No plaintext gossip,** including standalone.
  - **An instance is activated only after `Gate::verify`** checks its configuration and probes its live endpoint.

## 2. Threat scenarios

| Threat | Outcome with current controls | Residual risk / later work |
|---|---|---|
| Unauthorized host reaches the gossip port | Without a CA-signed client certificate the TLS handshake fails, so it neither receives nor injects data. Tested with a peer that holds a mesh-CA *server* certificate but no client certificate, plus a negative control showing the same peer replicating into a mesh without `[gossip.tls.client]`: `mtls_requires_client_certificates` |
| Host on the private network reaches the Corrosion API | Needs the bearer token; even with it, it reaches only that node's local API | Token theft = full control-plane write access; keep the network private and rotate tokens |
| Stolen bootstrap admin token | Full API control on any node, until it is revoked | Console setup revokes it; after headless setup revoke it with `DELETE /api/v1/tokens/{id}`. Removing or replacing the file does not revoke its old credential. A generated token is logged once on the founder, so protect that log until setup is done |
| Stolen session cookie or API token | The holder acts as that user (a personal token only within its scopes ∩ the owner's role; a cluster token within its scopes, as `token:<id>`) until it expires or is revoked. The cookie is HttpOnly and `__Host-` (no script access, no subdomain overwrite). A session cannot be extended, and a token cannot mint further credentials | Revocation (logout, sign out everywhere, token deletion, disable) is immediate locally and replicates in about a second; a partitioned node honours the old state until it heals |
| CSRF, and login CSRF | State-changing requests need `X-CSRF-Token`, which a cross-site page cannot read. Sign-in and enrollment finish accept only JSON, and the ceremony is bound to its node and expires in 5 minutes | `SameSite=Lax` is defence in depth, not the control |
| Leaked enrollment link | Whoever uses it first registers a passkey for that user. Links expire (24 h by default), are single use per node, and a new link revokes the user's unused ones | Two nodes inside the replication window may both accept it; the audit log shows both registrations |
| A client spoofs `X-Forwarded-For` | Ignored unless the TCP peer is in `http.trusted_proxies`. Then every header line is read right to left, stopping at the first untrusted address, so nothing the client wrote further left counts, even behind a proxy that adds its own line. IPv4-mapped peers count as IPv4, and IPv6 clients are keyed by their /64. Sign-in ceremonies have capacity of their own, so a flood cannot starve enrollment | An empty trusted-proxy list behind a proxy puts all clients in one bucket (fails closed: stricter limits) |
| Replayed WebAuthn assertion or ceremony | The challenge lives in the starting node's memory, is single use and expires in 5 minutes; a replay elsewhere finds no ceremony | Behind a load balancer, sign-in needs affinity |
| A classical or downgraded gossip peer | Refused: no common key-exchange group or signature scheme, and a classical-first offer still ends on X25519MLKEM768 (tested against real nodes) | Cipher suites are not restricted; see `pq-transport.md` |
| **Compromised enrolled node** | It holds a valid client cert and can write **any** replicated row (Corrosion has no per-node authorization). It can forge revisions, including the `author_*` fields, and node rows, including other nodes' heartbeats. It can also forge users, role changes and credential hashes, minting itself an admin | Detection: invalid rows are quarantined and counted, actor-id/boot-id anomalies are flagged. Containment: rotate the CA and every node cert, then restart. Signed revisions **(later)** would make forgery detectable |
| Revoking a node during a partition | The isolated node can still write to its own data. Informed peers reject its identity on the peer protocol and its certificate after installing the signed revocation list | A peer that has not learned the revocation can still accept it. Protect the authority and rotate the CA if its key was compromised; see [deployment](deployment.md#certificates-revocation-and-rotation) |
| Replaying old API requests | Keyed requests replay idempotently. Un-keyed POST retries may duplicate | Clients should send `Idempotency-Key` |
| A monitor names an internal service | The [probe target policy](monitoring.md#which-addresses-a-probe-may-reach) checks the address actually dialed and every redirect. Non-global ranges are refused by default | An operator's `monitoring.allow_targets` widens the reachable network. Use only the exact ranges needed |

## 3. Secrets

- **Files only, never environment variables or command lines.** This covers the bootstrap token, the Corrosion token
  and the TLS keys. Mount them read-only and readable by the image's service user.
- **Trimmed on load.** Leading and trailing whitespace is trimmed, which matches common secret-file conventions.
- **Never logged or echoed.** Secret values are not logged (except the generated bootstrap token, below), and the Corrosion healthcheck reads its auth header from a
  file (`curl -H @file`).
- **Credentials are replicated only as SHA-256 hashes.** This covers sessions, API tokens and enrollment links;
  passkeys replicate as public keys. Their plaintexts appear only in the response that issues them
  (`Cache-Control: no-store`) and never in logs, problem bodies or audit details (tested).
  The one exception is the generated bootstrap token, which the founder also logs once (ADR-0024).
- **Notification credentials stay on the sending node.** Channel configuration replicates references; the secret
  files themselves do not replicate. See [notification delivery](incidents.md).

## 4. Container hardening (M5)

- The all-in-one node runs as the distroless non-root user (uid 65532).
- `read_only` root filesystem, `cap_drop: [ALL]`, `no-new-privileges`.
- The supervised agent loads cr-sqlite from its private `corrosion/tmp` on the data volume; the container's
  `/tmp` can be `noexec`. Use the same directory for the [backup CLI](backup-recovery.md).
- No published Corrosion API.
- Compose allows 40 s for the departure heartbeat and for the supervised agent to stop.
