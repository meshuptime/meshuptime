#!/bin/sh
# Build an overlay for the official distroless cc-debian13 rootfs. APT verifies
# the Debian archive on the build platform; no package manager enters the image.
set -eu

arch=$1
base_status=$2
output=$3
minimum='2.41-12+deb13u6' # CVE-2026-136270

case "$arch" in
    amd64) triplet=x86_64-linux-gnu ;;
    arm64) triplet=aarch64-linux-gnu ;;
    *) printf 'Unsupported glibc target: %s\n' "$arch" >&2; exit 1 ;;
esac

base_version=$(sed -n 's/^Version: //p' "$base_status")
test -n "$base_version"
test "$(sed -n 's/^Architecture: //p' "$base_status")" = "$arch"
mkdir -p "$output"
if dpkg --compare-versions "$base_version" ge "$minimum"; then
    printf 'Distroless already ships libc6 %s (%s).\n' "$base_version" "$arch"
    exit 0
fi

if [ "$(dpkg --print-architecture)" != "$arch" ]; then
    dpkg --add-architecture "$arch"
fi
apt-get update
download=$(mktemp -d)
trap 'rm -rf "$download"' EXIT
chown _apt "$download"
cd "$download"
apt-get download "libc6:$arch"
set -- ./libc6_*.deb
test "$#" -eq 1
test "$(dpkg-deb -f "$1" Package)" = libc6
test "$(dpkg-deb -f "$1" Architecture)" = "$arch"
version=$(dpkg-deb -f "$1" Version)
dpkg --compare-versions "$version" ge "$minimum"

# Replace the actual glibc files and the corresponding distroless package
# records together, using the same Debian archive for both.
dpkg-deb -x "$1" "$output"
dpkg-deb -e "$1" ./control
test -s "$output/usr/lib/$triplet/libc.so.6"
metadata="$output/var/lib/dpkg/status.d"
mkdir -p "$metadata"
cp ./control/control "$metadata/libc6"
cp ./control/md5sums "$metadata/libc6.md5sums"
printf 'Patched libc6 %s -> %s (%s).\n' "$base_version" "$version" "$arch"
