"""Publish a version once. Identical job retries succeed without moving the tag."""

import base64
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

CHART_LAYER = "application/vnd.cncf.helm.chart.content.v1.tar+gzip"


def existing_manifest(fetch, request):
    try:
        with fetch(request, timeout=30) as response:
            return response.read()
    except urllib.error.HTTPError as e:
        if e.code != 404:
            raise
        errors = json.load(e).get("errors", [])
        if errors and all(
            err.get("code") in ("NAME_UNKNOWN", "MANIFEST_UNKNOWN") for err in errors
        ):
            return None
        raise


def existing_layer(fetch, request):
    raw = existing_manifest(fetch, request)
    return None if raw is None else chart_layer(json.loads(raw))


def chart_layer(manifest):
    pins = [
        layer["digest"]
        for layer in manifest["layers"]
        if layer["mediaType"] == CHART_LAYER
    ]
    if len(pins) != 1:
        raise RuntimeError(
            "the tag exists but does not contain exactly one Helm chart layer"
        )
    return pins[0]


def publish(archive, existing, target, helm):
    digest = "sha256:" + hashlib.sha256(archive.read_bytes()).hexdigest()
    if existing == digest:
        print(f"Already published: identical chart {digest}")
    elif existing is not None:
        raise ValueError(f"refusing to replace released chart {existing} with {digest}")
    else:
        subprocess.run([helm, "push", str(archive), "oci://" + target], check=True)


def manifest_request(repository, ref, media_type, *, anonymous=False):
    query = urllib.parse.urlencode(
        {"service": "ghcr.io", "scope": f"repository:{repository}:pull"}
    )
    auth = urllib.request.Request("https://ghcr.io/token?" + query)
    if not anonymous:
        credentials = os.environ["GITHUB_ACTOR"] + ":" + os.environ["GH_TOKEN"]
        auth.add_header("Authorization", "Basic " + base64.b64encode(credentials.encode()).decode())
    with urllib.request.urlopen(auth, timeout=30) as response:
        token = json.load(response)["token"]
    return urllib.request.Request(
        f"https://ghcr.io/v2/{repository}/manifests/{ref}",
        headers={
            "Authorization": "Bearer " + token,
            "Accept": media_type,
        },
    )


INDEX_TYPES = [
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
]


def check_platforms(raw, digest):
    if "sha256:" + hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError("the registry tag does not match the build's image digest")
    manifest = json.loads(raw)
    if manifest.get("mediaType") not in INDEX_TYPES:
        raise ValueError("expected a multi-platform image index")
    platforms = {}
    for entry in manifest["manifests"]:
        os_arch = entry.get("platform", {})
        if os_arch.get("os") == "linux":
            if not re.fullmatch(r"sha256:[0-9a-f]{64}", entry["digest"]):
                raise ValueError("image index has an invalid child digest")
            arch = os_arch["architecture"]
            if arch in platforms:
                raise ValueError(f"duplicate Linux release platforms: {arch}")
            platforms[arch] = entry["digest"]
    if sorted(platforms) != ["amd64", "arm64"]:
        raise ValueError(f"invalid Linux release platforms: {platforms}")
    return platforms


def verify_published_chart(fetch, request, archive, helm, ref, version):
    with fetch(request, timeout=30) as response:
        raw = response.read()
    manifest_digest = "sha256:" + hashlib.sha256(raw).hexdigest()
    layer = chart_layer(json.loads(raw))
    expected = archive.read_bytes()
    if layer != "sha256:" + hashlib.sha256(expected).hexdigest():
        raise ValueError("published chart layer does not match the local package")
    with tempfile.TemporaryDirectory() as dest:
        subprocess.run(
            [helm, "pull", "oci://" + ref, "--version", version, "--destination", dest],
            check=True,
        )
        if (Path(dest) / archive.name).read_bytes() != expected:
            raise ValueError("pulled chart bytes do not match the local package")
    return {
        "reference": f"{ref}:{version}",
        "manifest": manifest_digest,
        "layer": layer,
        "package": archive.name,
        "bytes": len(expected),
    }


def main(archive):
    project = os.environ["GITHUB_REPOSITORY_OWNER"].lower()
    prefix = "ghcr.io/" + project
    tag = os.environ["GITHUB_REF_NAME"]
    version = tag.removeprefix("v")
    if archive.name != f"meshuptime-{version}.tgz":
        raise ValueError("chart archive does not match the release tag")
    images = {}
    for image in ("node", "web", "app", "corrosion"):
        check = manifest_request(
            project + "/" + image, tag, ", ".join(INDEX_TYPES)
        )
        with urllib.request.urlopen(check, timeout=30) as response:
            digest = os.environ["IMAGE_DIGEST_" + image.upper()]
            platforms = check_platforms(response.read(), digest)
            images[image] = {
                "reference": f"{prefix}/{image}:{tag}",
                "index": digest,
                "linux": platforms,
            }
    request = manifest_request(
        project + "/charts/meshuptime",
        version,
        "application/vnd.oci.image.manifest.v1+json",
    )
    helm = os.environ["HELM"]
    publish(
        archive,
        existing_layer(urllib.request.urlopen, request),
        prefix + "/charts",
        helm,
    )
    chart = verify_published_chart(
        urllib.request.urlopen,
        request,
        archive,
        helm,
        prefix + "/charts/meshuptime",
        version,
    )
    proof = {
        "tag": tag,
        "commit": subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
        "workflow_run": f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}",
        "images": images,
        "chart": chart,
    }
    output = archive.parent / "release-proof.json"
    output.write_text(
        json.dumps(proof, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(
        f"Verified {chart['reference']} manifest {chart['manifest']}, package {chart['layer']}"
    )


if __name__ == "__main__":
    main(Path(sys.argv[1]))
