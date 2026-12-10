# Contributing

Thank you for helping. This project favours small, tested changes that say what they do.

## Before you start

- Read `docs/development.md` (toolchain, Corrosion binaries, test tiers) and the area's decision record in
  `docs/adr/`.
- For a change in behaviour, open an issue first so the approach can be agreed.
- Security problems: see `SECURITY.md`. Do not open a public issue.

## Making a change

1. Write the failing test first, then the code. Unit tests live next to the code; live tests against real Corrosion
   live in each crate's `tests/` behind the `integration` feature.
2. Keep the rules the decision records set. In particular:
   - every replicated row has one writer, and primary keys are never reused (ADR-0004);
   - SQL is static, with no interpolated values (ADR-0004);
   - secrets come from files and never appear in logs or responses;
   - gossip runs only over the post-quantum transport (ADR-0016).
3. Run `cargo xtask ci` (format, clippy, OpenAPI contract, cargo-deny, unit tests). Run
   `cargo xtask test integration` when you touch storage, the Corrosion client, the mesh or the transport.
4. If you change the API, regenerate `openapi/openapi.json` with `cargo xtask openapi` and commit it.
5. Update `CHANGELOG.md` (Unreleased) and any documentation your change makes wrong.

## Pull requests

- One topic per pull request; describe what changed, why, and how it was tested.
- CI must be green. Reviews look for tests that would fail without the change.

## Licensing

Contributions are dual-licensed under MIT OR Apache-2.0, like the project, unless you say otherwise.
