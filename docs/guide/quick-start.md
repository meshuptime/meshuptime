---
sidebar:
  order: 2
---

# Quick start

Start with one node and the admin console on Docker. This guide builds from source; see
[GitHub Releases](https://github.com/meshuptime/meshuptime/releases) for tagged builds. The later examples use Rust
(pinned by `rust-toolchain.toml`, installed by rustup).

## One node and the admin console

```sh
git clone https://github.com/meshuptime/meshuptime.git
cd meshuptime
docker compose up --build -d     # the first build compiles meshuptime and Corrosion: slow
docker compose logs --no-color node | grep -o '"bootstrap_token":"[^"]*"' | cut -d'"' -f4   # the bootstrap token the node logged once
```

Open <http://localhost:8080/setup>, enter the token and a username, and register a passkey (that revokes the token),
then add monitors in the console. The [admin console](../admin-console.md) page has the settings, the headless route and
the CLI fallback (`meshuptime users create-admin`), and how to serve it over HTTPS.

## Build and test

```sh
# On macOS, Homebrew's rustup does not put cargo on PATH:
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"

cargo xtask ci                  # format, clippy, OpenAPI contract, cargo-deny, unit tests
cargo xtask test integration    # live tests on real Corrosion (fetches and builds the binaries it needs)
```

`cargo xtask ci` needs `cargo-deny` (`cargo install --locked cargo-deny`). The integration tier starts real
Corrosion agents and real meshuptime servers, including the post-quantum transport suite.

## A three-node mesh on Docker

> **Development preview.** The orchestrated mesh ([ADR-0017](../adr/0017-unified-mesh-orchestration.md)) is new; its
> partition scenarios are still being completed.

```sh
cargo xtask image                       # build the node image for this machine
cargo xtask cluster up --nodes 3        # init node A, then enroll and join B and C
cargo xtask cluster partition b         # cut node B off from the others
cargo xtask cluster heal b              # reconnect it; the replicas converge
cargo xtask cluster down --volumes      # stop the mesh and delete its data
```

Node A starts the mesh with `serve --init`; the other nodes join with an enrollment package created on a running
member (`meshuptime node enroll`). No node is special once the mesh is running.

## On Kubernetes

The Helm chart runs a mesh of full members as a StatefulSet. See the [Kubernetes guide](kubernetes.md).

## Run one node by hand

A single node is the same code path as a mesh: one meshuptime process and one Corrosion agent with no peers. The
[developer guide](../development.md#running-the-server-locally) has the minimal configuration. With an external
Corrosion agent, `serve` alone does not found a mesh or log a token. Use `meshuptime users create-admin`, or
configure `auth.bootstrap_token_file` in standalone mode and use that token at `/setup`.

## Next

- [Concepts](concepts.md) explains what the mesh replicates and what it guarantees.
- The [API reference](../../openapi/openapi.json) lists every endpoint.
