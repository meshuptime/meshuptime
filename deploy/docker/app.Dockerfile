# syntax=docker/dockerfile:1.10@sha256:865e5dd094beca432e8c0a1d5e1c465db5f998dca4e439981029b3b81fb39ed5
#
# The meshuptime server.
#
#   docker buildx build -f deploy/docker/app.Dockerfile -t meshuptime/app .
#
# Configuration: /etc/meshuptime/config.toml (or MESHUPTIME__* variables); secrets come from
# files (`*_file` settings), never from the environment.
#
# Images are pinned to the multi-arch index digest their tag resolved to on 2026-12-06
# (`docker buildx imagetools inspect <image:tag>`); refresh a pin the same way.

ARG RUST_IMAGE=rust:1.98.1-trixie@sha256:a8a5f0a1e5fe7dfe1d352591e4a1c7dd2c08fd70475cae872cf3458ba0df0546
ARG RUNTIME_IMAGE=gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea
ARG GLIBC_PACKAGE_IMAGE=debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS build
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
COPY --from=build /out/meshuptime /usr/local/bin/meshuptime
RUN ["/usr/local/bin/meshuptime", "build-revision"]
COPY LICENSE-MIT LICENSE-APACHE /usr/share/doc/meshuptime/
EXPOSE 8080 9464
HEALTHCHECK --interval=10s --timeout=3s --start-period=30s --retries=3 \
    CMD ["/usr/local/bin/meshuptime", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/meshuptime"]
CMD ["serve", "--config", "/etc/meshuptime/config.toml"]
