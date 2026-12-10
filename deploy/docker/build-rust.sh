#!/bin/sh
# Build on BUILDPLATFORM; use target binutils and C/C++ compilers for native dependencies.
# The runtime revision smoke and the per-platform vulnerability scan still run on the target.
set -eu
case "${TARGETARCH:?}" in
    amd64) gnu=x86_64-linux-gnu; triple=x86_64-unknown-linux-gnu ;;
    arm64) gnu=aarch64-linux-gnu; triple=aarch64-unknown-linux-gnu ;;
    *) echo "unsupported Linux architecture $TARGETARCH" >&2; exit 1 ;;
esac
native=$(dpkg --print-architecture)
action=$1 component=$2
if [ "$action" = prepare ]; then
    set --
    if [ "$component" = corrosion ]; then set -- clang mold; fi
    if [ "$native" != "$TARGETARCH" ]; then set -- "$@" "g++-$gnu"; fi
    if [ "$#" -gt 0 ]; then
        apt-get update
        apt-get install --yes --no-install-recommends "$@"
        rm -rf /var/lib/apt/lists/*
    fi
    if [ "$component" = corrosion ]; then
        rustup toolchain install "${CORROSION_TOOLCHAIN:?}" --profile minimal --no-self-update
    elif [ "$native" != "$TARGETARCH" ]; then
        rustup target add "$triple"
    fi
    exit 0
fi
test "$action" = build
# Cargo's shared cache must not prefer another checkout's newer modtimes over today's sources.
find . -path ./target -prune -o -type f -exec touch {} +
set --
strip='strip'
builddir=target/release
if [ "$native" != "$TARGETARCH" ]; then
    set -- --target "$triple"
    suffix=$(printf '%s' "$triple" | tr - _)
    upper=$(printf '%s' "$suffix" | tr '[:lower:]' '[:upper:]')
    export "CARGO_TARGET_${upper}_LINKER=$gnu-gcc" "CC_$suffix=$gnu-gcc" "CXX_$suffix=$gnu-g++" "AR_$suffix=$gnu-ar"
    strip="$gnu-strip"
    builddir="target/$triple/release"
fi
case "$component" in
    app)
        cargo build --release --locked -p meshuptime-server "$@"
        install -D -m 0755 "$builddir/meshuptime" /out/meshuptime
        "$strip" /out/meshuptime
        mkdir -p /out/data ;;
    corrosion)
        cargo xtask corrosion build-patched "$@"
        install -D -m 0755 "target/corrosion/v1.0.0-pq/$triple/corrosion" /out/corrosion
        "$strip" /out/corrosion
        install -D -m 0644 target/corrosion/src-v1.0.0-pq/corrosion-1.0.0/LICENSE /out/LICENSE.corrosion ;;
    *) exit 1 ;;
esac
