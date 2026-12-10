# ADR-0016: Post-quantum gossip transport, patched Corrosion, live verification

- Status: Accepted (2026-12-06)
- Supersedes: ADR-0013's allowance for plaintext gossip on loopback or inside an overlay.

## Context

Mesh members require the following properties for Corrosion database transport:
- TLS 1.3;
- mutual authentication;
- post-quantum key establishment and peer authentication;
- no classical fallback, no plaintext, no disabled verification and no 0-RTT.

It also requires that negotiated algorithms be verified, not configuration declarations. The user chose
X25519MLKEM768 and ML-DSA-65 on 2026-12-05.

Upstream Corrosion v1.0.0 cannot enforce this. It compiles rustls with only ring (no ML-KEM, no ML-DSA), exposes
no algorithm settings, and silently ignores configuration keys it does not know. See
`docs/architecture/pq-transport.md`.

## Decision

- **Patched Corrosion.** Run Corrosion v1.0.0 with `patches/corrosion/v1.0.0/0001-gossip-tls-post-quantum-policy.patch`
  and `0002-gossip-tls-crl.patch` (2026-12-06; an optional `[gossip.tls] crl_file` that both verifiers enforce, so
  revoked peers are refused; see ADR-0017). Patch 0001 provides:
  - the aws-lc-rs provider;
  - optional `gossip.tls` settings `kx_groups`, `signature_schemes` and `session_resumption`;
  - every Corrosion-owned TLS configuration names its provider.

  It is built reproducibly by `cargo xtask corrosion build-patched`: source pinned by SHA-256, patch verified,
  Corrosion's own toolchain. Its tests run in Corrosion's own suite.
- **Policy.**
  - `kx_groups = ["X25519MLKEM768"]`;
  - `signature_schemes = ["ML-DSA-65"]`;
  - `session_resumption = false`;
  - mandatory `[gossip.tls.client]`;
  - one ML-DSA-65 mesh CA (path length 0) issuing IP-SAN server certificates and client certificates.
- **No plaintext gossip anywhere, including standalone.** A single node uses the same TLS configuration, so the
  gate applies uniformly.
- **Refuse to activate an instance that fails `meshuptime_pqtls::gate::Gate::verify`.** It checks the
  configuration and certificate files, then probes the running endpoint. Configuration alone is not evidence,
  because stock Corrosion ignores the policy keys.
- **Propose the patch upstream** as an issue first, then small PRs. Submission is the user's decision; the draft is
  `patches/corrosion/UPSTREAM.md`.

## Alternatives considered

- **Tunnel gossip through a post-quantum proxy or VPN** (WireGuard with a PQ pre-shared key, or a TLS terminator).
  - It adds a moving part on every node and port-mapping complexity for QUIC.
  - Corrosion's own TLS would still be classical or plaintext underneath.
  - Rejected: it hides the problem instead of fixing the transport.
- **Fork Corrosion.** A fork costs more to maintain than one focused patch with tests; it remains the fallback if
  upstream declines.
- **Wait for upstream.** No issue or PR about post-quantum algorithms or aws-lc-rs existed (searched 2026-12-06),
  and the requirement gates all orchestration work.
- **Trust the configuration without live probes.** Disproved by test: stock v1.0.0 accepts the policy keys and
  still negotiates X25519.

## Consequences

- MeshUptime ships and maintains the patched binary. Each Corrosion upgrade means a re-apply, a rebuild and the
  Phase 0 integration suite.
- **Handshake cost.** ML-DSA-65 signatures (3,309 bytes) and public keys (1,952 bytes) enlarge every handshake, and
  without resumption every connection pays the full cost. Gossip connections are long-lived, and measured
  replication on loopback took about 200–400 ms end to end.
- Certificates come from MeshUptime's issuer (`crates/pqtls::pki`), not `corrosion tls`.
- Cipher suites are not restricted. See the limitations in `docs/architecture/pq-transport.md`.
