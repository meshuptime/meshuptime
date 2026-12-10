# meshuptime

An open-source, mesh-native uptime monitoring and status page backend. You run identical
application nodes on different hosts or providers and join them into a mesh. The nodes
replicate their control-plane state through [Corrosion](https://github.com/superfly/corrosion),
and monitoring keeps working through individual node failures and network partitions.

> **What runs today:**
>
> - **Replicated persistence:**
>   - a typed Corrosion client;
>   - the replicated schema;
>   - monitor and node repositories;
>   - mesh membership and readiness.
> - **The API:** OpenAPI, with users, passkey sign-in, sessions and scoped API tokens.
> - **A post-quantum gossip transport:** X25519MLKEM768 key exchange and ML-DSA-65 mutual authentication, over a
>   patched Corrosion, proven against real processes.
> - **Mesh orchestration:** `meshuptime serve --init` on the first node, `meshuptime serve --join <package>` on the others. Each full member
>   supervises its own Corrosion agent, rotates its certificates and follows revocations
>   (`docs/architecture/orchestration.md`).
> - **Monitoring, incidents and notifications:** checks run across the mesh, one incident per outage, and
>   notifications delivered at least once (`docs/architecture/monitoring.md`, `docs/architecture/incidents.md`).
> - **Public status pages:** HTML, JSON, RSS/Atom feeds, incident details and live updates on a separate
>   listener. Preview a page before publishing it and schedule announcements from the [admin console](docs/admin-console.md).
>   See [operating public status pages](docs/architecture/status-pages.md).
> - **Live events and a TypeScript SDK:** Scoped server-sent events for health, incidents, mesh, pages and announcements
>   (`docs/architecture/events.md`) and a typed client generated from the OpenAPI document (`sdk/typescript`).
>
> See [project status](docs/project-status.md) for supported features and
> [GitHub Releases](https://github.com/meshuptime/meshuptime/releases) for published artifacts.

## Documents

- Guides: [`docs/guide/`](docs/guide/)
- Architecture: `docs/architecture/` (start with `overview.md`; the transport is in `pq-transport.md`, orchestration
  in `orchestration.md`, operations in `deployment.md`, `backup-recovery.md` and `schema-rollout.md`)
- Decisions (ADRs): `docs/adr/`
- API: `openapi/openapi.json` (every node serves it at `/openapi.json`, with a reference at `/docs`); live events in
  `docs/architecture/events.md`; the TypeScript SDK in `sdk/typescript`, documented in [`docs/guide/typescript-sdk.md`](docs/guide/typescript-sdk.md)
- Infrastructure as code: [Terraform and OpenTofu provider](sdk/terraform/README.md) (`meshuptime/meshuptime`).
- Developer setup: `docs/development.md`; contributing: `CONTRIBUTING.md`; security: `SECURITY.md`
- Website and published docs: [www.meshuptime.dev](https://www.meshuptime.dev/). The Astro site in
  `site/` renders the public Markdown directly; see [site/README.md](site/README.md).

## Quick start (development)

```sh
# Homebrew's rustup does not put cargo on PATH:
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

cargo xtask ci                  # format, clippy, OpenAPI contract, cargo-deny, unit tests
cargo xtask test integration    # live tests on real Corrosion (fetches/builds the binaries it needs)
```

The admin console and a one-node stack: `docker compose up --build`, see [docs/admin-console.md](docs/admin-console.md).

Container images (`deploy/docker/`):
- `node`: a full mesh node, the server plus the post-quantum Corrosion it supervises;
- `app`: the server alone, for an external Corrosion;
- `corrosion`: Corrosion v1.0.0 with the post-quantum patches, built from pinned source;
- `web`: the admin console and its Caddy reverse proxy;
- `netem`: network faults for the distributed tests.

`cargo xtask image` builds `node` and `netem`, and `cargo xtask cluster up` starts an orchestrated three-node mesh
(`deploy/compose/mesh.yml`). The [release workflow](.github/workflows/release.yml) publishes tagged images to GHCR.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

The [site icon credits](site/public/assets/icons/icons-credits.json) and
[UI asset credits](site/public/assets/ui/icons/icons-credits.json) list their respective authors and licenses.
