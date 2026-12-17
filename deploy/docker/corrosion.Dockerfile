# syntax=docker/dockerfile:1.10@sha256:865e5dd094beca432e8c0a1d5e1c465db5f998dca4e439981029b3b81fb39ed5
#
# Corrosion v1.0.0 with the post-quantum gossip patch (ADR-0016, docs/architecture/pq-transport.md),
# built from checksum-pinned source by `cargo xtask corrosion build-patched`.
#
#   docker buildx build -f deploy/docker/corrosion.Dockerfile -t meshuptime/corrosion .
#
# Runtime needs (see deploy/compose): a writable, executable /tmp (Corrosion extracts cr-sqlite
# there), a writable data directory, a config at /etc/corrosion/config.toml, and a clean
# environment (Corrosion reads unprefixed variables as configuration overrides).
#
# Images are pinned to the multi-arch index digest their tag resolved to on 2026-12-06
# (`docker buildx imagetools inspect <image:tag>`); refresh a pin the same way.

ARG RUST_IMAGE=rust:1.98.1-trixie@sha256:a8a5f0a1e5fe7dfe1d352591e4a1c7dd2c08fd70475cae872cf3458ba0df0546
ARG RUNTIME_IMAGE=debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS build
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

FROM ${RUNTIME_IMAGE} AS runtime
# Upgrade the copies already present in the pinned base from trixie-security.
RUN apt-get update \
 && apt-get install --yes --no-install-recommends ca-certificates curl libzstd1 \
 && apt-get install --yes --no-install-recommends --only-upgrade libc6 libc-bin login.defs passwd \
 && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libzstd1)" ge '1.5.7+dfsg-1+deb13u1' \
 && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libc6)" ge '2.41-12+deb13u6' \
 && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' libc-bin)" ge '2.41-12+deb13u6' \
 && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' login.defs)" ge '1:4.17.5-0+deb13u1' \
 && dpkg --compare-versions "$(dpkg-query -W -f='${Version}' passwd)" ge '1:4.17.5-0+deb13u1' \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --user-group --no-create-home --shell /usr/sbin/nologin corrosion
COPY --from=build /out/corrosion /usr/local/bin/corrosion
RUN ["/usr/local/bin/corrosion", "--version"]
COPY --from=build /out/LICENSE.corrosion /usr/share/doc/corrosion/LICENSE
COPY patches/corrosion/v1.0.0/ /usr/share/doc/corrosion/patches/
COPY schemas/corrosion/ /etc/corrosion/schemas/
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/corrosion"]
CMD ["agent", "-c", "/etc/corrosion/config.toml"]
