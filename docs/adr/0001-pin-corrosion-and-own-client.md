# ADR-0001: Pin Corrosion v1.0.0 release binaries by checksum; write our own HTTP client

- Status: Accepted (2026-12-05)

## Context

Spec §3 requires a pinned, supported Corrosion version and forbids invented capabilities. Spec §6 requires a dedicated,
reusable Rust client with these features:

- timeouts, bounded backoff with jitter, and cancellation;
- authentication;
- subscription resync;
- structured errors that tell an ambiguous write apart from other failures.

Upstream state on 2026-12-05:

- **Releases.** v1.0.0 (2026-05-14) is the only stable release, published as three prebuilt tarballs. main is 72+
  commits ahead and unreleased. The binary reports `0.2.0-beta.0`.
- **Client crates.** `corro-client` and `corro-api-types` exist on crates.io only as `0.x-alpha`. `corro-client`:
  - sends no `Authorization` header;
  - has no request timeouts or retries;
  - stops on a clean end of stream;
  - drops the last byte of an NDJSON line that has no trailing newline (#591).

## Decision

1. **The pin.**
   - Pin Corrosion **v1.0.0** and verify each asset by its **SHA-256**, recorded in `xtask/src/corrosion.rs`.
   - Never trust the version string.
   - Fetch the binaries with `cargo xtask corrosion fetch`, and bake them into our Corrosion image after stripping
     debug info.
2. **The client.** Write `crates/corrosion-client` ourselves, against the wire formats verified in the v1.0.0 source
   (`docs/architecture/corrosion-assessment.md` §3). Characterization tests against the real binary pin those formats.

## Alternatives considered

- **Use `corro-client` / `corro-api-types`.** Rejected:
  - they are alpha;
  - they lack auth, timeouts and correct resume semantics;
  - `corro-api-types` pulls rusqlite types, risking `libsqlite3-sys` link conflicts with our own test dependencies.
- **Build Corrosion from a newer main commit.** Rejected: it is unreleased, which conflicts with "pin a supported
  version". Re-evaluate when a release fixes #596, #620 and #628.
- **Embed corro-agent in-process.** Rejected: it is not a supported library API, and spec §6 mandates the HTTP API.

## Consequences

- We own the wire-format maintenance. Every pin bump re-runs the characterization tests and repeats the review of
  `corrosion-assessment.md`.
- Linux images need glibc ≥ 2.39 (Debian trixie).
