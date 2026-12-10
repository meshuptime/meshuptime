# syntax=docker/dockerfile:1.10@sha256:865e5dd094beca432e8c0a1d5e1c465db5f998dca4e439981029b3b81fb39ed5
#
# A full mesh node (ADR-0017): meshuptime and the post-quantum Corrosion agent it supervises.
#
#   docker buildx build -f deploy/docker/node.Dockerfile -t meshuptime/node .
#
# First node:   meshuptime serve --init --config /etc/meshuptime/config.toml
# Other nodes:  meshuptime serve --join /run/secrets/enrollment --config /etc/meshuptime/config.toml
#               (the package comes from `meshuptime node enroll` on any member)
#
# The data directory (/var/lib/meshuptime) must be a writable volume: it holds the node's
# identity, its credentials and Corrosion's database. Corrosion extracts its SQLite extension
# under it, so the volume must allow execution (Docker volumes do).
#
# Images are pinned to the multi-arch index digest their tag resolved to on 2026-12-06
# (`docker buildx imagetools inspect <image:tag>`); refresh a pin the same way.

ARG RUST_IMAGE=rust:1.98.1-trixie@sha256:a8a5f0a1e5fe7dfe1d352591e4a1c7dd2c08fd70475cae872cf3458ba0df0546
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea
ARG GLIBC_PACKAGE_IMAGE=debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS corrosion
ARG BUILDARCH
ARG TARGETARCH
# The toolchain Corrosion pins (its rust-toolchain.toml); a layer of its own so it is cached.
ARG CORROSION_TOOLCHAIN=1.89
# Corrosion's .cargo/config.toml links with clang on Linux (and mold on x86_64).
COPY deploy/docker/build-rust.sh /usr/local/bin/mu-build
RUN sh /usr/local/bin/mu-build prepare corrosion
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=mu-corro-${BUILDARCH}-${TARGETARCH},target=/src/target,sharing=locked \
    sh /usr/local/bin/mu-build build corrosion

FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS app
ARG BUILDARCH
ARG TARGETARCH
COPY deploy/docker/build-rust.sh /usr/local/bin/mu-build
RUN sh /usr/local/bin/mu-build prepare app
ARG MESHUPTIME_GIT_SHA=unknown
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=mu-app-${BUILDARCH}-${TARGETARCH},target=/src/target,sharing=locked \
    sh /usr/local/bin/mu-build build app

FROM ${RUNTIME_IMAGE} AS distroless

FROM --platform=$BUILDPLATFORM ${GLIBC_PACKAGE_IMAGE} AS glibc
ARG TARGETARCH
COPY --from=distroless /var/lib/dpkg/status.d/libc6 /tmp/base-libc6
COPY deploy/docker/distroless-glibc.sh /tmp/distroless-glibc.sh
RUN sh /tmp/distroless-glibc.sh "$TARGETARCH" /tmp/base-libc6 /out/glibc

FROM distroless AS runtime
ARG MESHUPTIME_GIT_SHA=unknown
LABEL org.opencontainers.image.revision=$MESHUPTIME_GIT_SHA
COPY --from=glibc /out/glibc/ /
COPY --from=app /out/meshuptime /usr/local/bin/meshuptime
RUN ["/usr/local/bin/meshuptime", "build-revision"]
COPY --from=corrosion /out/corrosion /usr/local/bin/corrosion
COPY --from=corrosion /out/LICENSE.corrosion /usr/share/doc/corrosion/LICENSE
COPY patches/corrosion/v1.0.0/ /usr/share/doc/corrosion/patches/
COPY schemas/corrosion/ /usr/share/meshuptime/schema/
COPY LICENSE-MIT LICENSE-APACHE /usr/share/doc/meshuptime/
# Owned by `nonroot` (65532), so a fresh named volume starts writable.
COPY --from=app --chown=65532:65532 /out/data /var/lib/meshuptime
VOLUME ["/var/lib/meshuptime"]
# API, metrics, Corrosion gossip (UDP), peer protocol, enrollment.
EXPOSE 8080 9464 8787/udp 8790 8791
HEALTHCHECK --interval=10s --timeout=3s --start-period=60s --retries=3 \
    CMD ["/usr/local/bin/meshuptime", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/meshuptime"]
CMD ["serve", "--config", "/etc/meshuptime/config.toml"]
