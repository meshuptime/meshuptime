# Post-quantum gossip transport (Phase 0)

- **Status:** validated on 2026-12-06 by the tests listed under [Evidence](#evidence).
- **Decision record:** [ADR-0016](../adr/0016-post-quantum-gossip-transport.md).

Two Corrosion peers replicate data while talking only over:
- TLS 1.3;
- X25519MLKEM768 for hybrid post-quantum key establishment;
- post-quantum mutual authentication, ML-DSA-65.

Everything weaker is refused, and the negotiated properties are read from live handshakes, not from configuration.

## The policy

| Property | Requirement | How it is enforced |
|---|---|---|
| Protocol | TLS 1.3 only | QUIC carries only TLS 1.3; the patched builders also pin `TLS13` |
| Key establishment | X25519MLKEM768 only | `gossip.tls.kx_groups = ["X25519MLKEM768"]`: the only group offered or accepted |
| Authentication | ML-DSA-65 only, for CA, server and client certificates | `gossip.tls.signature_schemes = ["ML-DSA-65"]`: the only scheme for certificate chains and CertificateVerify; certificates from the mesh's ML-DSA-65 CA |
| Mutual authentication | mandatory | `[gossip.tls.client]` |
| Certificate verification | never disabled | the gate refuses `insecure = true` and a missing `ca_file` |
| Plaintext | never | the gate refuses `gossip.plaintext = true` |
| 0-RTT and resumption | never | `gossip.tls.session_resumption = false`: no tickets, no session cache, a full certificate handshake on every connection |

The policy is versioned (`TransportPolicy::version`, currently 1); the orchestration phase will exchange it between
peers.

## Why upstream Corrosion cannot enforce it

All references are to tag v1.0.0 (commit `11edb1e2ff7d9a947fdf50671ef28854b7305ee0`). Upstream `main` at
`fd595023` (2026-12-04) has the same code.

1. **Only ring is compiled in.**
   - `Cargo.toml:71` reads `rustls = { version = "0.23.0", default-features = false, features = ["ring"] }`.
   - ring implements neither ML-KEM nor ML-DSA, so:
     - X25519MLKEM768 cannot be negotiated;
     - ML-DSA certificates cannot be verified;
     - ML-DSA keys cannot be loaded.

     Tested: stock v1.0.0 refuses to start with ML-DSA-65 certificates ("failed to parse private key as RSA,
     ECDSA, or EdDSA").
   - rustls 0.23.48 itself deprecates `rustls::crypto::ring::default_provider()`: "no support for post-quantum
     algorithms".
2. **Nothing restricts the algorithms.** `crates/corro-agent/src/api/peer/mod.rs` builds its gossip configs with
   `rustls::ServerConfig::builder()` / `ClientConfig::builder()`, so they take the provider's defaults.
   `corro_types::config::TlsConfig` has only `cert_file`, `key_file`, `ca_file`, `insecure` and `client`.
3. **Weakening options exist.**
   - `gossip.plaintext` turns TLS off.
   - `gossip.tls.insecure` turns server verification off.
   - Client authentication is optional.
4. **Unknown configuration keys are silently ignored.** Stock v1.0.0 runs with `kx_groups = ["X25519MLKEM768"]`
   in its configuration and still negotiates X25519 with a classical client. Tested; this is why the gate verifies
   the live endpoint.
5. **`corrosion tls` issues ECDSA P-384 certificates** (rcgen 0.11). ML-DSA certificates come from MeshUptime's
   issuer.

## The patch

`patches/corrosion/v1.0.0/0001-gossip-tls-post-quantum-policy.patch`: 453 lines added and 32 removed across 9
files, including a mechanical `Cargo.lock` bump.

- **rustls 0.23.48 with aws-lc-rs.** Features become `["ring", "aws_lc_rs"]`; ring stays because reqwest 0.12
  selects it. The lockfile adds aws-lc-rs 1.19 and rustls-webpki 0.103.17, whose stable APIs provide ML-KEM and
  ML-DSA.
- **Explicit providers.** Every Corrosion-owned TLS configuration names aws-lc-rs:
  - gossip;
  - the PostgreSQL listener;
  - the Consul client;
  - the PostgreSQL tests.

  With two providers compiled in, rustls cannot choose a default, so a bare `Config::builder()` would panic. The
  `corrosion` binary also installs aws-lc-rs as the process default for dependencies.
- **Three new `gossip.tls` settings.** All are optional, and without them behaviour is unchanged:
  - `kx_groups`: IANA names, matched without regard to case, `-` or `_`.
  - `signature_schemes`: IANA names, or FIPS 204 names such as `ML-DSA-65`.
  - `session_resumption`: default `true`.

  Unknown names, duplicates and empty lists stop the agent at startup (tested: a typo such as
  `X25519Kyber768Draft00` fails closed).
- **Gossip builders.**
  - Both builders use the restricted provider and TLS 1.3.
  - The client-certificate verifier uses the same provider, so certificate chains and CertificateVerify accept only
    the configured schemes.
  - With `session_resumption = false`, the server keeps no session cache and sends no tickets, and the client
    resumes nothing.
- **Tests in Corrosion's own suite:**
  - `test_gossip_tls_algorithm_names`;
  - `test_gossip_crypto_provider_restrictions`;
  - `test_gossip_tls_kx_groups`: a post-quantum-only server refuses a classical-only client, and the reverse;
  - `test_gossip_tls_signature_schemes`;
  - the existing `test_mutual_tls`.

  All pass. `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` are clean on the touched crates.

## Building it

Patch `0003-rotate-stale-peer-flow.patch` reuses the existing pool of outgoing QUIC sockets. When a peer actor
changes at the same address, its connection is discarded; reconnects after a failed handshake or a dead connection
try another socket. This makes a new UDP flow on kube-proxy without restarting healthy peers or changing which
certificates are accepted. A configured fixed client port still limits the pool to one socket.

```sh
cargo xtask corrosion build-patched
```

1. Downloads GitHub's archive of tag v1.0.0 and checks its SHA-256 (`16a9acb1…7960`).
2. Makes the unpacked tree its own git repository.
3. Applies `patches/corrosion/v1.0.0/*.patch` in order, and checks that every file each patch names actually changed.
4. Builds with the toolchain Corrosion pins (Rust 1.89) in a clean environment.
5. Installs the binary to `target/corrosion/v1.0.0-pq/<triple>/corrosion`.

A fingerprint covers the build recipe, the source checksum and the patches, and a rebuild happens only when it
changes.

The file check exists because of a real failure. Inside this repository's work tree, `git apply` resolved the
patch's paths against the repository root. It printed "Skipped patch" for every file and exited 0, and that build
was silently stock. The integration tests caught it.

## The MeshUptime side: `crates/pqtls`

- **`policy`.**
  - `TransportPolicy::approved()`.
  - The restricted aws-lc-rs provider, plus server and client QUIC configurations: mutual authentication, no
    tickets, no early data.
  - The names the patched Corrosion reads.
  - `check(&Negotiated)`, which lists every way a live handshake falls short.
- **`pki`.**
  - An ML-DSA-65 certificate authority (path length 0).
  - Server certificates with IP SANs (Corrosion dials peers by IP) and the serverAuth usage.
  - Client certificates with the clientAuth usage.
  - Keys written as PKCS#8 with mode 0600.
  - ECDSA P-256 material, for negative tests only.
- **`certinfo`.** A certificate's actual key and signature algorithms, SANs, validity and usages, read from DER.
- **`probe`.** A QUIC client that connects with a chosen offer: groups, signature schemes, client identity, trust
  roots, and optionally a hostile "insisting" certificate. It reports:
  - the negotiated group (as rustls hands it to the session store);
  - the server's CertificateVerify scheme;
  - the server certificate;
  - any tickets issued;
  - whether the server confirmed the handshake.

  "Accepted" means the server sent HANDSHAKE_DONE, which a QUIC server sends only after verifying the client.
  "Refused" means the handshake failed or the server closed the connection. Anything else is inconclusive and
  counts as a failure.
- **`gate`.** `Gate::verify(config_path)` has two layers, and both must pass:
  1. **Configuration and files.** No plaintext, verification on, mutual authentication, the policy's groups and
     schemes, resumption off. The CA, server and client certificates are ML-DSA-65 and chain to the CA with the
     policy's algorithms. The server certificate is valid for the advertised address, and each key loads and
     matches its certificate.
  2. **The live endpoint.**
     - An authorized peer negotiates exactly the policy, with no tickets.
     - These are refused: a classical key exchange, classical authentication, a peer without a certificate, a peer
       from an untrusted CA, and a peer presenting a classical certificate.
     - A classical-first offer still ends on X25519MLKEM768.
- **`wire`.** `WireTap`, a UDP relay that sits between peers (a node advertises it as its `external_addr`). It
  decrypts QUIC Initial packets, whose keys derive from a connection ID sent in the clear (RFC 9001 §5.2), and
  reads each ClientHello and ServerHello:
  - offered and selected groups;
  - signature schemes;
  - cipher suite and version;
  - PSK and early-data attempts.

  It also counts 0-RTT packets. Everything after ServerHello stays encrypted.

## Evidence

Each test runs on real Corrosion processes over loopback UDP:

```sh
cargo xtask corrosion fetch
cargo xtask corrosion build-patched
cargo test -p meshuptime-pqtls --features integration --test corrosion_pq -- --nocapture
```

| Test (`crates/pqtls/tests/corrosion_pq.rs`) | Observed on 2026-12-06 |
|---|---|
| `post_quantum_mesh_replicates_and_both_nodes_pass_the_gate` | Replication took about 205 ms from A to B and about 410 ms from B to A. Every gate check passed on both nodes: group X25519MLKEM768, server signature ML-DSA-65, server certificate ML-DSA-65 (key and signature), no tickets. A hostile peer presenting an ECDSA certificate signed by the mesh CA was refused (alert 47, `SignedHandshakeWithUnadvertisedSigScheme`) |
| `node_to_node_handshakes_on_the_wire_are_post_quantum_and_never_resume` | Every ClientHello between the two nodes offered only X25519MLKEM768 (supported groups and key share), only ML-DSA-65, only TLS 1.3, no PSK and no early data. Every ServerHello selected X25519MLKEM768 and TLS 1.3, with cipher suite TLS13_AES_256_GCM_SHA384, no HelloRetryRequest and no PSK. No 0-RTT packets. The same held for the full handshake after a node restart |
| `classical_and_untrusted_nodes_cannot_join` | A stock node with classical certificates and a patched node with an untrusted ML-DSA CA bootstrapped to A. Neither received A's row, and neither of their rows reached A or B, after 15 s; B replicated in about 205 ms |
| `stock_corrosion_negotiates_classical_and_ignores_the_policy_settings` | Stock v1.0.0, with the policy keys in its configuration, accepted a classical client: group X25519, signature ECDSA P-256. It refused an X25519MLKEM768-only client (alert 40, `NoKxGroupsInCommon`), and the gate refused it |
| `stock_corrosion_cannot_load_ml_dsa_certificates` | Stock v1.0.0 exits at startup: "failed to parse private key as RSA, ECDSA, or EdDSA" |
| `post_quantum_build_refuses_unknown_algorithm_names` | The patched build exits at startup on an unknown group name |

The live gate's refusal reasons against a patched node:

| Peer | Alert |
|---|---|
| Classical groups | 40, `NoKxGroupsInCommon` |
| Classical schemes | 40, `NoSignatureSchemesInCommon` |
| No client certificate | 116, `peer sent no certificates` |
| Untrusted CA | 48, `UnknownIssuer` |
| Classical certificate presented anyway | 48, `UnknownIssuer` for a classical chain; 47 for a mesh-signed ECDSA leaf |

The unit tier (`cargo test -p meshuptime-pqtls`) adds in-process checks against a policy server, with an
unrestricted rustls server as a control:
- the probe and the gate detect classical acceptance, tickets and downgrades on the control;
- the tap decodes real quinn handshakes, including the HelloRetryRequest that answers a classical-first offer;
- a mutation check confirmed that weakening the policy server fails four tests.

## What the orchestration phase must do

- Generate Corrosion configurations with the policy settings and mesh-issued ML-DSA-65 certificates.
- Run `Gate::verify` before activating an instance, and refuse to activate one that fails any check.
- Re-verify after every configuration or certificate change.
- Standalone nodes use the same TLS configuration, so no gossip runs in plaintext. The development runtime
  (`.dev/run.sh`) still uses plaintext loopback gossip and is to be replaced by the controller.

## Limitations

- **The patch is ours until upstream accepts it.** Every Corrosion upgrade re-applies and re-validates it (the
  fingerprint forces a rebuild; the integration suite is the check). The upstream proposal is drafted in
  `patches/corrosion/UPSTREAM.md` and has not been submitted.
- **Cipher suites are not restricted.** Nodes negotiate TLS13_AES_256_GCM_SHA384, but AES-128-GCM remains
  acceptable. QUIC requires AES-128-GCM for Initial packets in any case, and their keys are public by design. A
  rule requiring AES-256 only, as in CNSA 2.0, would need another setting and quinn's `with_initial`.
- **The wire tap reads only ClientHello and ServerHello.** Certificates and CertificateVerify travel under
  handshake keys. The probe observes the server's side; refusal tests cover the client's side.
- **The gate's classical-certificate check uses an ephemeral classical CA.** The gate does not hold the mesh CA
  key. Tests cover the mesh-signed ECDSA case.
- **Corrosion's HTTP API and admin socket remain local plaintext interfaces** (loopback or a per-node private
  network). They are local IPC, not peer transport (ADR-0013).
- **Revocation is CA rotation plus restart.** Certificates are read at startup and there is no CRL.
- **quinn's stateless-reset and retry-token HMACs still use ring.** They protect connection management, not TLS.

## Revocation (patch 0002, 2026-12-06)

Upstream Corrosion has no certificate revocation: a node whose certificate is still valid can always rejoin.
`patches/corrosion/v1.0.0/0002-gossip-tls-crl.patch` adds `[gossip.tls] crl_file`, enforced by both verifiers, with
unknown status refused.

Verified on real processes by `revoked_peer_cannot_replicate_or_handshake`:
- A and C hold a list revoking B's certificates;
- C replicates with A in about 0.2 s;
- B stays isolated, and a handshake offering B's certificate is refused.

The gate checks a configured list too. It must parse and be current, and this node's own certificates must verify
against it, which also proves it is the CA's list. Orchestration (ADR-0017) issues and distributes the lists.
