#!/bin/sh
set -eu

tag=${1:?pass a provider tag, such as v0.1.0}
destination=${2:?pass a new output directory}
if ! printf '%s\n' "$tag" | grep -Eq '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'; then
  printf 'Invalid provider tag: %s (expected vMAJOR.MINOR.PATCH)\n' "$tag" >&2
  exit 1
fi

provider_dir=$(CDPATH='' cd "$(dirname "$0")" && pwd)
version=${tag#v}
name=terraform-provider-meshuptime
mkdir -- "$destination"
destination=$(CDPATH='' cd "$destination" && pwd)
staging=$(mktemp -d)
trap 'rm -f "$staging"/terraform-provider-meshuptime_v* "$staging/LICENSE-MIT" "$staging/LICENSE-APACHE"; rmdir "$staging"' EXIT

cd "$provider_dir"
cp ../../LICENSE-MIT ../../LICENSE-APACHE "$staging/"
chmod 0644 "$staging/LICENSE-MIT" "$staging/LICENSE-APACHE"
export CGO_ENABLED=0 TZ=UTC0
for platform in linux_amd64 linux_arm64 darwin_amd64 darwin_arm64 windows_amd64; do
  binary="${name}_${tag}"
  if [ "${platform%_*}" = windows ]; then
    binary="$binary.exe"
  fi
  GOOS=${platform%_*} GOARCH=${platform#*_} go build -mod=readonly -trimpath -buildvcs=false \
    -ldflags "-s -w -X main.version=$tag" -o "$staging/$binary" .
  chmod 0755 "$staging/$binary"
  touch -t 198001010000 "$staging/$binary" "$staging/LICENSE-MIT" "$staging/LICENSE-APACHE"
  (
    cd "$staging"
    zip -q -X "$destination/${name}_${version}_${platform}.zip" "$binary" LICENSE-MIT LICENSE-APACHE
  )
  rm "$staging/$binary"
done

cp terraform-registry-manifest.json "$destination/${name}_${version}_manifest.json"
cd "$destination"
LC_ALL=C shasum -a 256 "${name}_${version}"_*.zip "${name}_${version}_manifest.json" \
  > "${name}_${version}_SHA256SUMS"
