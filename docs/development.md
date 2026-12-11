# Developer guide

## Prerequisites

- **Rust.** The toolchain is pinned by `rust-toolchain.toml` (1.98.1, installed automatically by rustup). On macOS with
  Homebrew's `rustup`, the cargo proxies are **not on PATH**:
  ```sh
  export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
  ```
- **curl and tar**, used to fetch the pinned Corrosion binary.
- **Docker Desktop**, running, with Compose v2+. Needed only for container builds, distributed tests and benchmarks.
- **cargo-deny:** `cargo install --locked cargo-deny`, used by `cargo xtask ci`.
- **git**, used to apply the Corrosion patch.

## The pinned Corrosion binaries

```sh
cargo xtask corrosion fetch          # downloads v1.0.0 for this host, verifies SHA-256, unpacks to target/corrosion/
cargo xtask corrosion build-patched  # v1.0.0 + patches/corrosion/v1.0.0 (post-quantum gossip TLS, ADR-0016)
cargo xtask corrosion smoke          # starts one native agent, writes and reads a row; prints `smoke OK (...)`
```

- Use `build-patched` for anything that peers over a network. It downloads the tagged source, verifies its SHA-256,
  applies the patches and checks that each one changed its files. It then builds with the toolchain Corrosion pins
  (installed with rustup) and installs `target/corrosion/v1.0.0-pq/<triple>/corrosion`. A fingerprint over the
  recipe, source and patches avoids needless rebuilds.
- The stock release is kept for comparison tests: it is what the Phase 0 tests prove insufficient.

- `cargo xtask corrosion smoke --no-admin-path` demonstrates that the agent refuses to start without a writable admin
  socket path.
- If the smoke test fails, check that `/tmp` is writable and allows exec. Corrosion extracts cr-sqlite there.

## Running the server locally

`meshuptime serve` needs a Corrosion agent (the API never talks to SQLite directly) and the agent's token in a file.
A bootstrap token file is optional (first setup; see below).

```sh
cargo xtask corrosion fetch
# A local agent: write a Corrosion config (see crates/testkit/src/node.rs for a minimal one) and run
#   target/corrosion/v1.0.0/<triple>/corrosion agent -c corrosion.toml
printf '%s' "$(openssl rand -hex 32)" > admin.token && chmod 0400 admin.token
cargo run -p meshuptime-server -- serve --config meshuptime.toml
```

A minimal `meshuptime.toml` (every key can also be set as `MESHUPTIME__SECTION__KEY`, e.g.
`MESHUPTIME__HTTP__LISTEN=127.0.0.1:8080`):

```toml
[node]
name = "dev-1"
data_dir = "./data"            # node.json (identity) lives here; never copy it between hosts

[corrosion]
api_url = "http://127.0.0.1:8081/"
bearer_token_file = "corrosion.token"   # the token in Corrosion's [api] authz.bearer-token

[auth]
bootstrap_token_file = "admin.token"    # optional, >= 32 bytes; clients send `Authorization: Bearer <token>`

[log]
format = "pretty"
```

- `GET /livez` and `GET /readyz` are public; `/readyz` turns 200 once local reads, a heartbeat write and the schema
  check succeed (and warm-up, in mesh mode).
- `GET /docs` serves the API reference; `GET /openapi.json` the document. Metrics are on the separate listener
  (`metrics.listen`, default `0.0.0.0:9464`), at `/metrics`.
- `SIGTERM`/`SIGINT` shut down gracefully: readiness goes false, a `stopping` heartbeat tells peers the node left on
  purpose, open event streams end with `event: end`, in-flight requests drain within `http.shutdown_grace_ms`, then
  the process exits 0.
- `cargo xtask openapi` regenerates the committed `openapi/openapi.json`; `cargo xtask openapi --check` fails when it is
  stale. Then regenerate the generated TypeScript types: `pnpm gen:api` in `apps/web` and `pnpm gen` in
  `sdk/typescript` (CI fails when either drifts).
- To check for breaking API changes against a base commit, run
  `sh deploy/ci/check-api.sh "$(git merge-base HEAD origin/main)"`. CI compares each changed MR contract with its
  diff base using oasdiff. A deleted endpoint or an incompatible request is a failing check.
- The Terraform provider (`sdk/terraform`) checks its client against the same document.
  Run `make -C sdk/terraform test` after changing the API; update the server and provider in the same MR if needed.
- CI scans each app, node, web and Corrosion image's final filesystem with Trivy before BuildKit can publish it.
  Fixable HIGH and CRITICAL vulnerabilities fail the build. The database cache is shared; a new pipeline runs the
  scan again even if the application layers are unchanged.
- In the app and node images, `meshuptime build-revision` reports the Git SHA baked into the executable. For local
  builds pass `--build-arg MESHUPTIME_GIT_SHA="$(git rev-parse HEAD)"`. CI runs the binary in the final base image
  and compares it to the requested revision before export.

## A local orchestrated mesh

Each node is a `meshuptime serve` with an `[orchestration]` section. The server runs that node's own post-quantum
Corrosion agent ([orchestration.md](architecture/orchestration.md)). Build the agent once with
`cargo xtask corrosion build-patched`. Then give each node its own data directory and ports, for example node A's:

```toml
[node]
name = "a"
data_dir = "/tmp/mesh/a"

[http]
listen = "127.0.0.1:8080"

[metrics]
listen = "127.0.0.1:9464"

[mesh]
mode = "mesh"

[orchestration]
corrosion_bin = "<repo>/target/corrosion/v1.0.0-pq/aarch64-apple-darwin/corrosion"
schema_dir = "<repo>/schemas/corrosion"
advertise_host = "127.0.0.1"
peer_listen = "127.0.0.1:8790"
enroll_listen = "127.0.0.1:8791"
gossip_listen = "127.0.0.1:8787"
corrosion_api = "127.0.0.1:8788"
```

```sh
meshuptime serve --init --config a.toml                                   # A creates the mesh
meshuptime node enroll --name b --out /tmp/b.package --config a.toml      # on A, while it runs
meshuptime serve --join /tmp/b.package --config b.toml                    # B (other ports, other data_dir)
```

On Docker: `cargo xtask image && cargo xtask cluster up` starts three nodes the same way (C enrolls through B). Then
`cargo xtask cluster partition c --db` or `--app` simulates a partition, and `heal c` undoes it.

To test wall-clock jumps on real processes, use the distribution's `libfaketimeMT.so.1` for the **Linux node
image's architecture** (the multithreaded library from Debian's `libfaketime` package). With a free `10.88.N.0/24`:

```sh
python3 tests/distributed/clock-skew.py --library /path/to/libfaketimeMT.so.1 --subnet-octet 189
```

The test creates its own two-node Compose project. It steps one node's real-time clock to +12 s then −12 s,
checks the timestamps of writes accepted on both nodes, restores normal time and waits for both replicas to
return all five revision ids. Monotonic timers and the host clock keep running normally. The named project
and its volumes are retained for inspection. Use `--image` to exercise a particular node build.

`python3 tests/distributed/disk-full.py --image <node-image>` exercises disk exhaustion. It fills
only a new 48 MiB tmpfs, checks for a retryable 503 while liveness stays up, frees the test file,
then verifies every acknowledged revision after the supervisor recovers. It stops its disposable node.

## Users and passkeys locally

Passkeys work on `localhost` without TLS:

```toml
[auth.session]
cookie_secure = false           # the cookie is then `meshuptime-session`, without `Secure` (Safari needs this on plain HTTP)

[auth.passkeys]
rp_id = "localhost"
origins = ["http://localhost:8080"]   # where the frontend is served; HTTP origins are accepted only for localhost
```

Create the first administrator either through `/setup` with a bootstrap token or from the node's shell.

**With a bootstrap token.** Put at least 32 random bytes in `auth.bootstrap_token_file` (`openssl rand -hex 32`), or leave
it unset on the node that founds the mesh (`serve --init`): that node generates a token and logs it once, in its
"bootstrap token generated" line (`grep -o '"bootstrap_token":"[^"]*"'` on the JSON log). Open the frontend's `/setup`,
enter the token and a username, and register a passkey; that revokes the token. Or use it as a bearer token against
`POST /api/v1/setup` and the rest of the API, then revoke it with `DELETE /api/v1/tokens/{id}`.

**From the node's shell.** No bootstrap token is needed; the command talks to the local Corrosion agent as principal
`cli`, and it is the recovery path for a lost administrator:

```sh
meshuptime users create-admin --username alice --config meshuptime.toml
# enrollment token: mue_…
# expires: 2026-12-07T10:00:00.000Z
meshuptime users enroll --username alice --config meshuptime.toml   # a new link (lost passkey, another device)
```

Open the frontend's enrollment page with the token (or `POST` it to `/api/v1/auth/enrollment/start`) to register a
passkey. `auth.bootstrap_token_file` is optional; while it is set the server logs a warning with the token's id. Revoke
the token once it has done its job (console setup does it for you); removing the file does not revoke it.

## Test tiers

| Tier | Command | Needs |
|---|---|---|
| Unit | `cargo test --workspace` | nothing |
| Integration (real Corrosion, native; includes the server over real Corrosion and the Phase 0 post-quantum transport suite) | `cargo xtask test integration` | fetches and builds both Corrosion binaries itself |
| Distributed (3-node compose) | `cargo xtask test distributed` | Docker Desktop running |
| Everything CI's check stage and unit tests run | `cargo xtask ci` | cargo-deny |

## Continuous integration

[CI](../.github/workflows/ci.yml) runs on pull requests and on `main`. The **Public CI** check covers:

- formatting, Clippy, the OpenAPI contract, dependency advisories and licenses, and Rust unit tests;
- API compatibility against the pull request base and integration tests against real Corrosion;
- the TypeScript SDK, web console and documentation site;
- Helm lint, renders and reproducibility, plus Terraform and OpenTofu provider acceptance tests;
- native Linux amd64 and arm64 image builds and scans when their inputs change.

Pull requests have read-only repository access. [Release](../.github/workflows/release.yml)
publishes versioned images and the chart from a tag on `main`. [Pages](../.github/workflows/pages.yml)
builds the static site for [www.meshuptime.dev](https://www.meshuptime.dev/).

## Helm chart

The chart is in `deploy/helm/meshuptime` (see the [Kubernetes guide](guide/kubernetes.md) and
[ADR-0021](adr/0021-kubernetes-deployment.md)). `cargo xtask helm` runs its tooling; it downloads and
checksum-verifies the pinned `helm`, `kubeconform` and `k3d` into `target/tools` itself.

| Command | What it does |
|---|---|
| `cargo xtask helm tools` | Fetches the pinned tools. |
| `cargo xtask helm lint` | `helm lint --strict` with every values set in `tests/values`. |
| `cargo xtask helm test [--update]` | Golden renders, invalid values, determinism, byte-identical packaging, what routes and the web pods may reach, kubeconform, the server's config loader over every rendered node config, and that the README's values table matches `values.schema.json`. `--update` rewrites the goldens; review the diff. |
| `cargo xtask helm package --version X.Y.Z --app-version vX.Y.Z --digest node=sha256:… --digest web=sha256:… --out <dir>` | A byte-reproducible chart archive with the image digests stamped into its `values.yaml`. |
| `cargo xtask helm e2e [--keep]` | The chart on a throwaway k3d cluster: install, restart, scale, wipe, upgrade, network policy, LoadBalancer exposure (with source ranges), a second release joining, the web console, scaling down and back up (the member keeps its Service address). |
| `cargo xtask helm recovery --cluster NAME --image LOCAL_REF` | Runs the install, scale and lost-volume scenarios (1, 4, 5, 7) on an existing disposable k3d cluster. Needs its `k3d-NAME` context and an unused `mu-e2e` namespace name. The test wipes two of its own claims and leaves the release for inspection. |

`helm e2e` needs Docker, about 15 GiB of free disk, network access to GitHub and quay.io (the pinned MetalLB), and
downloads the pinned k3s image. It is not part of CI.

For a cross-version rollout, provide a baseline node image (schema 6) and an upgrade image (schema 7),
then run `python3 deploy/helm/tests/rolling-upgrade.py --cluster <disposable-k3d-name> --old <image:tag> --new <image:tag>`.
It holds ordinal 0 on schema 6, checks replicated API writes in each direction, finishes the roll, and verifies
both member IDs and all three monitors. It retains the test namespace and PVCs.

Releasing: push a tag `vX.Y.Z` (or `vX.Y.Z-<pre-release>`). CI builds and pushes the images, then packages the
chart at version `X.Y.Z` with the image digests stamped in and pushes it to
`oci://ghcr.io/meshuptime/charts/meshuptime`. The runtime revision check executes on each target. Trivy scans both Linux filesystems
for each image; before publishing the chart the job reads all four release indexes from the registry and verifies
their bytes against the build digests and their `linux/amd64` and `linux/arm64` descriptors.
Tag jobs serialize chart publication by version. A retry with identical chart bytes
does nothing; different bytes require a new version. Registry or authentication failures stop the job.
Use release SemVer without `+build` metadata: the same tag must also be a valid image tag.
Consumers pin the version and the digest.

The release workflow checks that all five version tags resolve anonymously to the manifests in
`release-proof.json` before it starts the native pull tests. GHCR gives a new container package
private visibility even when the source repository is public. For a denied pull, open the affected
package in [MeshUptime Packages](https://github.com/orgs/meshuptime/packages) and choose
**Package settings → Change visibility → Public**. Then choose **Re-run failed jobs** on the original
Release run (`gh run rerun <run-id> --repo meshuptime/meshuptime --failed`). This reuses the tag,
digests and chart archive; both native smoke jobs must succeed before the GitHub Release is created.

Where tests live:
- `tests/integration` and `tests/security`: each crate's own `tests/` directory (e.g. `crates/corrosion-client/tests/`,
  `crates/api/tests/security.rs`).
- `tests/distributed`: a workspace crate.
- `tests/distributed/tests/mesh.rs`: Phase 6 latency and packet loss; the liveness clock-step case uses independent
  wall and monotonic clocks in `crates/domain/src/liveness.rs`.

## Conventions

- No `unwrap`/`expect` outside tests; `unsafe` is forbidden.
- SQL lives only in `crates/storage-corrosion/src/sql.rs`, as static constants.
- Schema changes are additive only. See `docs/architecture/data-model.md` and ADR-0008.
- Every PR-sized change updates `docs/project-status.md` when it changes a status.
- Builds use line-table debug info (`[profile.dev]`): with full debug info the test binaries take ~18 GiB.
