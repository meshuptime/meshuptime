# The admin console: a static SPA build served by Caddy, which also reverse-proxies the API.
# Build context: the repository root.
#
# Images are pinned to the multi-arch index digest their tag resolved to on 2026-12-06
# (`docker buildx imagetools inspect <image:tag>`); refresh a pin the same way.
FROM --platform=$BUILDPLATFORM node:24-slim@sha256:f3690d9da7fcdea20facb2f14f08cbd0f6e442164d8b4bae44f11e850597b48f AS build
WORKDIR /app
COPY apps/web/package.json apps/web/pnpm-lock.yaml ./
# corepack reads the pnpm version from package.json's packageManager field.
RUN corepack enable
RUN pnpm install --frozen-lockfile
COPY apps/web/ ./
RUN pnpm build

# The official 2.11.9 image still ships x/net v0.60.0. Build the same stock
# command and modules against the corrected dependency until the next upstream release.
FROM --platform=$BUILDPLATFORM golang:1.27.5-alpine@sha256:373193bcdbf03ded14f4fce730caddd5fd877bebf719d7829c50a75589e45c8d AS proxy
ARG TARGETARCH
WORKDIR /src
RUN go mod init meshuptime.local/web-proxy && \
    go get github.com/caddyserver/caddy/v2/cmd/caddy@v2.11.9 golang.org/x/net@v0.63.0 && \
    CGO_ENABLED=0 GOOS=linux GOARCH=$TARGETARCH go build -trimpath -ldflags="-s -w" -o /out/caddy github.com/caddyserver/caddy/v2/cmd/caddy

FROM caddy:2.11@sha256:4851e54a46b206517c574821bb5cc67f170d2156041e9fbc4c9193b45e84a75b AS runtime
RUN apk add --no-cache --upgrade 'busybox>=1.37.0-r32' 'ssl_client>=1.37.0-r32' 'libcrypto3>=3.5.10-r0' 'libssl3>=3.5.10-r0'
COPY --from=proxy /out/caddy /usr/bin/caddy
RUN ["/usr/bin/caddy", "version"]
COPY --from=build /app/dist /srv
COPY deploy/web/Caddyfile /etc/caddy/Caddyfile
COPY deploy/web/upstreams/ /etc/caddy/upstreams/
COPY --chmod=755 deploy/web/entrypoint.sh /usr/local/bin/mu-web-entrypoint
ENTRYPOINT ["/usr/local/bin/mu-web-entrypoint"]
CMD ["caddy", "run", "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"]
USER 65532:65532
EXPOSE 8080 8081
