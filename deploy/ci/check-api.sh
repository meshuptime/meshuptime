#!/bin/sh
# Compare the checked-out contract with the pull request's base commit.
set -eu
base=${1:?usage: check-api.sh BASE_COMMIT}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git show "$base:openapi/openapi.json" > "$work/base.json"
if ! command -v oasdiff >/dev/null 2>&1; then
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) platform=linux_amd64; sha=38e86350eac8a1cb6e0dfe2e87b0fee04ebb44f552e2db693ce7284cbaed9462 ;;
    Linux/aarch64) platform=linux_arm64; sha=6a61b7ae41de86fd9b2dcf3ef082ac8394fc1a34e26e6ad9f047578f944d0987 ;;
    Darwin/*) platform=darwin_all; sha=3c07a587a766a391bbf13cae77458ae41d139280f226ea9df02ec49138e644f8 ;;
    *) echo 'Install oasdiff 1.42.0 to run the compatibility check on this platform.' >&2; exit 1 ;;
  esac
  curl --fail --silent --show-error --location --retry 3 \
    "https://github.com/oasdiff/oasdiff/releases/download/v1.42.0/oasdiff_1.42.0_${platform}.tar.gz" \
    -o "$work/release.tgz"
  (cd "$work" && {
    if command -v sha256sum >/dev/null 2>&1; then printf '%s  release.tgz\n' "$sha" | sha256sum -c -;
    else printf '%s  release.tgz\n' "$sha" | shasum -a 256 -c -; fi
  } && tar -xzf release.tgz oasdiff)
  PATH="$work:$PATH"
fi
oasdiff breaking "$work/base.json" openapi/openapi.json --fail-on ERR
