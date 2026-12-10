"""Assemble a release tag from two scanned native builds, without moving an existing tag."""

import hashlib
import os
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

from publish_chart import INDEX_TYPES, check_platforms, existing_manifest, manifest_request


def promote(ref, tag, children, read, create):
    if set(children) != {"amd64", "arm64"} or not all(
        re.fullmatch(r"sha256:[0-9a-f]{64}", value) for value in children.values()
    ):
        raise ValueError("expected the two native build digests")
    raw = read()
    if raw is None:
        create([f"{ref}@{children[arch]}" for arch in ("amd64", "arm64")])
        raw = read()
        if raw is None:
            raise ValueError(f"registry did not serve {ref}:{tag} after publication")
    digest = "sha256:" + hashlib.sha256(raw).hexdigest()
    if check_platforms(raw, digest) != children:
        raise ValueError(f"refusing to replace {ref}:{tag}: platform digests differ")
    return digest


def main(directory):
    owner = os.environ["GITHUB_REPOSITORY_OWNER"].lower()
    tag = os.environ["GITHUB_REF_NAME"]
    for image in ("app", "corrosion", "node", "web"):
        repository = f"{owner}/{image}"
        ref = f"ghcr.io/{repository}"
        children = {
            arch: (directory / f"{image}-{arch}").read_text().strip()
            for arch in ("amd64", "arm64")
        }
        digest = promote(
            ref, tag, children,
            lambda: existing_manifest(
                urllib.request.urlopen, manifest_request(repository, tag, ", ".join(INDEX_TYPES))
            ),
            lambda sources: subprocess.run(
                ["docker", "buildx", "imagetools", "create", "--tag", f"{ref}:{tag}", *sources],
                check=True,
            ),
        )
        with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
            env.write(f"IMAGE_DIGEST_{image.upper()}={digest}\n")
        print(f"{ref}:{tag} {digest}")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
