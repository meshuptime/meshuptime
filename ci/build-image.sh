#!/usr/bin/env bash
# Build and scan one native image. The default mode leaves the result in the builder's cache.
set -euo pipefail
image=${1:?image required}
arch=${2:?architecture required}
case "$image" in app|corrosion|node|web) ;; *) exit 2 ;; esac
case "$arch" in amd64|arm64) ;; *) exit 2 ;; esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
ref="ghcr.io/meshuptime/$image"
output=type=cacheonly
case "${3:-check}" in
    check) ;;
    publish)
        : "${RUNNER_TEMP:?}"
        output="type=image,name=$ref,push-by-digest=true,name-canonical=true,push=true"
        ;;
    *) exit 2 ;;
esac
cat "deploy/docker/$image.Dockerfile" deploy/ci/trivy-stage.Dockerfile > "$work/Dockerfile"
docker buildx build --file "$work/Dockerfile" --platform "linux/$arch" \
    --build-arg "MESHUPTIME_GIT_SHA=${MESHUPTIME_GIT_SHA:-$(git rev-parse HEAD)}" \
    --build-arg "SCAN_PIPELINE=${SCAN_PIPELINE:?scan run identifier required}" \
    --label 'org.opencontainers.image.source=https://github.com/meshuptime/meshuptime' \
    --provenance=false --metadata-file "$work/metadata.json" --output "$output" .
if [[ ${3:-check} == publish ]]; then
    jq -er '."containerimage.digest"|select(test("^sha256:[0-9a-f]{64}$"))' \
        "$work/metadata.json" > "$RUNNER_TEMP/$image-$arch"
fi
