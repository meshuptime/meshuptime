# ADR-0013: Mesh security and trust model

- Status: Accepted (2026-12-05); the plaintext-gossip allowance is superseded by ADR-0016, and revocation and
  certificate lifetimes by ADR-0017

## Context

- **Spec §22** requires:
  - authenticated, encrypted peer transport;
  - peer identity validation;
  - malicious peers treated as an explicit threat;
  - documentation of what a compromised enrolled node can do.
- **Corrosion v1.0.0 provides:**
  - QUIC with TLS;
  - an mTLS option that makes client certificates mandatory;
  - IP-SAN server certificates;
  - no CRL;
  - a bearer-token HTTP API without TLS;
  - no per-node authorization over writes.

## Decision

- **Gossip.** Gossip uses mTLS whenever peers are reachable over a network: `[gossip.tls]` with `ca_file`, plus
  `[gossip.tls.client]`.
  - One cluster CA signs per-node server certificates (IP SAN = the node's stable gossip IP, advertised through
    `external_addr`) and per-node client certificates.
  - The CA private key is kept off nodes.
  - Plaintext gossip is allowed only on loopback (standalone) or inside an authenticated overlay.
- **Corrosion HTTP API.** It is reachable only on loopback and a per-node private network. Its token lives in a file,
  and the agent runs with a clean environment.
- **Trust model.** An enrolled node (one holding a CA-signed client certificate) is **fully trusted for control-plane
  writes**, and can forge any replicated row. Detection is best-effort:
  - invalid rows are quarantined and counted;
  - actor-id and boot-id anomalies are flagged.
- **Revocation** (superseded by ADR-0017). A revocation row in the replicated registry is enforced at once by the
  peer protocol. Authorities then issue a CRL, and every member installs it and restarts its agent, so Corrosion
  (patch 0002) refuses the node in both directions. A partitioned member that has not yet installed the CRL still
  accepts the revoked node until it heals. Rotating the CA remains the answer to a compromised CA key.
- **Certificate lifetime** (superseded by ADR-0017). Node certificates last 30 days by default and are renewed
  automatically at two thirds of their life.

## Consequences

- Phase 4 secure enrollment must issue certificates without putting the CA key on nodes, for example through an
  offline signing step or a dedicated enrollment service.
- Phase 5+ may add signed revisions to make forgery detectable.
- A compromised node can also forge users and credentials (ADR-0015): authentication is enforced by honest nodes,
  and audit events record which node performed each action.
- Gossip now requires the post-quantum transport (ADR-0016); the plaintext allowance above is superseded.
