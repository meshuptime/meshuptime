#!/bin/sh
# Install a pinned CLI for the Terraform provider jobs on Linux.
set -eu

cli=${1:?pass terraform or tofu}
dest=${2:?pass an installation directory}
case "$(uname -m)" in
  x86_64) arch=amd64 ;;
  aarch64) arch=arm64 ;;
  *) echo "Unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac

# Digests from the corresponding upstream SHA256SUMS.
case "$cli" in
  terraform)
    version=1.15.3
    base="https://releases.hashicorp.com/terraform/$version"
    case "$arch" in
      amd64) sha=c3d4b579064745a5f7e918125db23b12ba52a8a7287adb9f32c49d637e02e3bf ;;
      arm64) sha=9824eb010b835b2c872440a337a69acfa1782d36c24d3c09fe5defe75defc511 ;;
    esac
    ;;
  tofu)
    version=1.13.1
    base="https://github.com/opentofu/opentofu/releases/download/v$version"
    case "$arch" in
      amd64) sha=8ccbc6f8ee21d2827715f3c6e08a9b3e0209b1e62057c05067ef117e047c1a80 ;;
      arm64) sha=b9614df40575cc3fc10a8a25025b7245d961da279f715ea3efff4ddae8e6938a ;;
    esac
    ;;
  *) echo "Unknown CLI: $cli" >&2; exit 1 ;;
esac

archive="${cli}_${version}_linux_${arch}.zip"
tmp=$(mktemp -d)
trap 'rm -f "$tmp/$archive"; rmdir "$tmp"' EXIT
curl -fsSL --retry 3 -o "$tmp/$archive" "$base/$archive"
(cd "$tmp" && printf '%s  %s\n' "$sha" "$archive" | sha256sum -c -)
mkdir -p "$dest"
unzip -p "$tmp/$archive" "$cli" > "$dest/$cli"
chmod +x "$dest/$cli"
"$dest/$cli" version
