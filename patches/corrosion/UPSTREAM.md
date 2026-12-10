# Proposing the gossip TLS patch upstream

**Status: draft, not submitted.** Opening the issue or PR publishes it under the user's GitHub account, so it waits
for the user's go-ahead.

## Where upstream stands (checked 2026-12-06)

- `main` at `fd595023` (2026-12-04) has the same gossip TLS code as v1.0.0:
  - rustls is built with ring only;
  - the config builders are `builder()`;
  - `TlsConfig` has no algorithm settings.
- `main` has moved to rustls 0.23.46 and quinn-proto 0.11.18.
- There is no issue or PR about post-quantum algorithms, ML-KEM or aws-lc-rs.
- There is no CONTRIBUTING.md and no PR template. CI (`.github/workflows/ci.yml`) runs:
  - `cargo nextest run --profile ci --workspace`;
  - `cargo clippy --all-targets -- -D warnings`;
  - `cargo fmt -- --check`;
  - `mdbook build`.
- `CHANGELOG.md` lists changes per release. Gossip TLS is documented in `doc/config/gossip.md` and
  `doc/cli/tls.md`.
- License: Apache-2.0.

## Plan

1. **Open the issue below.** Adding aws-lc-rs means a C build dependency and a larger binary, so the shape is the
   maintainers' call: alongside ring, instead of ring, or behind a cargo feature.
2. **Rebase the patch onto `main`** and keep `Cargo.lock` churn to the rustls family.
3. **PR 1: explicit providers, aws-lc-rs, `kx_groups` and `signature_schemes`.** Include:
   - the tests in `crates/corro-agent/src/api/peer/mod.rs`;
   - a `doc/config/gossip.md` section;
   - a CHANGELOG entry.
4. **PR 2: `session_resumption`.** Upstream already refuses 0-RTT, because quinn keeps rustls's
   `max_early_data_size = 0`; this setting removes tickets entirely.
5. **Later: ML-DSA certificates from `corrosion tls`** (rcgen 0.14 with `aws_lc_rs`).
6. **Before each PR,** run the four CI commands above.

## Draft issue

> **Gossip TLS: post-quantum key exchange and ML-DSA certificates, and a way to restrict algorithms**
>
> Corrosion builds rustls with only the `ring` provider (`Cargo.toml`: `features = ["ring"]`). ring implements
> neither ML-KEM nor ML-DSA, so gossip cannot use the hybrid key exchange X25519MLKEM768 that rustls and most TLS
> stacks now prefer, and cannot load or verify ML-DSA certificates. Since rustls 0.23.48,
> `rustls::crypto::ring::default_provider()` is deprecated with "no support for post-quantum algorithms".
>
> There is also no way to restrict what gossip negotiates. The builders in `crates/corro-agent/src/api/peer/mod.rs`
> take the provider's defaults, and `TlsConfig` has no algorithm settings, so a deployment cannot require
> post-quantum key exchange or refuse classical certificates.
>
> We have a small patch, running in production-like tests against v1.0.0, that:
> - adds rustls's `aws_lc_rs` provider (ring stays for reqwest) and names a provider at every TLS configuration
>   Corrosion builds;
> - adds optional `[gossip.tls]` settings, with unchanged behaviour when they are absent:
>   - `kx_groups = ["X25519MLKEM768"]`;
>   - `signature_schemes = ["ML-DSA-65"]`;
>   - `session_resumption = false`;
> - adds tests: a post-quantum-only server refuses a classical-only client; signature-scheme restrictions apply to
>   both peers.
>
> Questions before we open a PR:
> 1. Is a second crypto provider acceptable, or would you rather move everything to aws-lc-rs, or keep it behind a
>    cargo feature?
> 2. Are the setting names and the name matching (IANA names, case and `-`/`_` insensitive) what you would want?
> 3. Should `session_resumption` be part of the same change or separate?

## Draft PR description (PR 1)

> **gossip: aws-lc-rs provider and configurable key exchange groups and signature schemes**
>
> - rustls 0.23.48 with the `aws_lc_rs` provider alongside `ring`. Every Corrosion-owned TLS configuration (gossip,
>   PostgreSQL, Consul) names its provider, because rustls cannot pick a process default with two providers. The
>   `corrosion` binary installs aws-lc-rs as the default for dependencies.
> - New optional `[gossip.tls]` settings, `kx_groups` and `signature_schemes`. When they are absent, the provider's
>   defaults apply as before. aws-lc-rs's defaults put X25519MLKEM768 first, so two upgraded peers get hybrid
>   post-quantum key exchange without configuration. Unknown names, duplicates or empty lists fail at startup.
> - Tests: name parsing, provider restriction, and handshakes between restricted and unrestricted endpoints with
>   `corrosion tls` certificates.
> - Docs: `doc/config/gossip.md`. CHANGELOG entry.

## Patch 0002: revocation lists for gossip TLS (added 2026-12-06)

`0002-gossip-tls-crl.patch` adds an optional `[gossip.tls] crl_file`: PEM revocation lists, or DER with a `.der`
extension. When it is set:
- the server's client-certificate verifier refuses revoked client certificates (`WebPkiClientVerifier::with_crls`);
- the client's server verifier refuses revoked server certificates (`WebPkiServerVerifier::with_crls`, through
  `with_webpki_verifier`);
- a status the lists cannot establish (a list from another CA) is refused (the rustls default);
- `crl_file` without `ca_file` is an error, and a file holding no list fails the endpoint instead of turning
  checking off.

The Corrosion test `test_gossip_tls_crl` covers both directions and the unknown-status case, and fails when the
server-side `with_crls` is removed.

It stands on its own, independent of the post-quantum settings, and would be the second upstream PR:
**"gossip: optional revocation lists (crl_file)"**. The issue text should explain that Corrosion has no way to
exclude a peer whose certificate is still valid; CA rotation is the only alternative.

