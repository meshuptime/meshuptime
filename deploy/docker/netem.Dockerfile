# syntax=docker/dockerfile:1.10@sha256:865e5dd094beca432e8c0a1d5e1c465db5f998dca4e439981029b3b81fb39ed5
#
# Network faults for the distributed tests: run in a node's network namespace
# (`docker run --rm --network container:<node> --cap-add NET_ADMIN meshuptime/netem …`) to
# partition its database gossip (UDP 8787), its peer protocol (TCP 8790/8791), or both.
#
# Images are pinned to the multi-arch index digest their tag resolved to on 2026-12-06
# (`docker buildx imagetools inspect <image:tag>`); refresh a pin the same way.
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f
RUN apk add --no-cache iptables ip6tables iproute2
ENTRYPOINT ["/bin/sh", "-c"]
