"""Verify the GHCR tags a user can read without logging in."""

import hashlib
import json
import os
import sys
import urllib.error
import urllib.request
from pathlib import Path

from publish_chart import INDEX_TYPES, manifest_request


def verify(proof, owner, tag, commit):
    if (proof["tag"], proof["commit"]) != (tag, commit):
        raise ValueError("release proof does not match the requested tag and commit")
    tags = [
        (name, tag, proof["images"][name]["index"], ", ".join(INDEX_TYPES))
        for name in ("node", "web", "app", "corrosion")
    ]
    tags.append((
        "charts/meshuptime", tag.removeprefix("v"), proof["chart"]["manifest"],
        "application/vnd.oci.image.manifest.v1+json",
    ))
    errors = []
    denied = False
    for name, version, expected, media_type in tags:
        package = f"{owner}/{name}"
        ref = f"ghcr.io/{package}:{version}"
        try:
            request = manifest_request(package, version, media_type, anonymous=True)
            with urllib.request.urlopen(request, timeout=30) as response:
                digest = "sha256:" + hashlib.sha256(response.read()).hexdigest()
        except urllib.error.HTTPError as exc:
            errors.append(f"{ref}: HTTP {exc.code}")
            denied = denied or exc.code in (401, 403)
            exc.close()
        except OSError as exc:
            errors.append(f"{ref}: {exc}")
        else:
            if digest != expected:
                errors.append(f"{ref}: expected digest {expected}, got {digest}")
            else:
                print(f"{ref}: {digest}")
    if denied:
        errors.append(
            "Check Package settings → Change visibility → Public at "
            f"https://github.com/orgs/{owner}/packages, then re-run failed jobs."
        )
    if errors:
        raise ValueError("\n".join(errors))


if __name__ == "__main__":
    try:
        verify(
            json.loads(Path(sys.argv[1]).read_bytes()), os.environ["GITHUB_REPOSITORY_OWNER"].lower(),
            os.environ["GITHUB_REF_NAME"], os.environ["GITHUB_SHA"],
        )
    except ValueError as error:
        sys.exit(str(error))
