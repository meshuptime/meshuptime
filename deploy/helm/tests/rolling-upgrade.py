"""Verify a real schema 6 -> 7 Helm rollout on a disposable k3d cluster.

Build the two node images from v0.1.0-rc.1 and 876ffc4, respectively. This
test creates a new namespace, keeps its PVCs, and only addresses the named
k3d context. Requires helm, kubectl, k3d, Docker and Python 3.
"""

import argparse
import contextlib
import json
import os
import re
import secrets
import select
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

CHART = Path(__file__).resolve().parents[1] / "meshuptime"


def run(*args, **kwargs):
    return subprocess.run(list(map(str, args)), check=True, **kwargs)


@contextlib.contextmanager
def forward(kubectl, pod):
    proc = subprocess.Popen(
        [*kubectl, "port-forward", "--address", "127.0.0.1", f"pod/{pod}", ":8080"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        if not select.select([proc.stdout], [], [], 10)[0]:
            raise RuntimeError(f"timeout opening a port to {pod}")
        line = proc.stdout.readline()
        match = re.search(r"Forwarding from 127\.0\.0\.1:(\d+)", line)
        if not match:
            raise RuntimeError(f"cannot reach {pod}: {line.strip()}")
        yield f"http://127.0.0.1:{match[1]}"
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def eventually(label, fn, timeout=240):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            result = fn()
            if result:
                return result
        except (OSError, RuntimeError) as exc:
            last = exc
        time.sleep(1)
    raise RuntimeError(f"{label} did not converge within {timeout}s; last: {last}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cluster", default="mu-schema-roll")
    parser.add_argument("--old", default="mu-rollout/node:schema6")
    parser.add_argument("--new", default="mu-rollout/node:schema7")
    args = parser.parse_args()
    ctx = "k3d-" + args.cluster
    ns = "mu-roll-" + secrets.token_hex(4)
    kubectl = ["kubectl", "--context", ctx, "-n", ns]
    helm = ["helm", "--kube-context", ctx, "-n", ns]
    name = "meshuptime"
    token = secrets.token_hex(32)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def api(pod, route, body=None):
        with forward(kubectl, f"{name}-{pod}") as base:
            headers = {
                "Authorization": "Bearer " + token,
                "Content-Type": "application/json",
            }
            req = urllib.request.Request(
                base + "/api/v1/" + route,
                headers=headers,
                data=json.dumps(body).encode() if body is not None else None,
            )
            with opener.open(req, timeout=5) as reply:
                return json.load(reply)

    def version(pod, want):
        def check():
            info = api(pod, "system")
            return info["node_id"] if info["schema_version"] == want else None

        return eventually(f"pod {pod} serving schema {want}", check)

    def install(image, partition=None):
        repo, tag = image.rsplit(":", 1)
        operation = "install" if partition is None else "upgrade"
        run(
            *helm,
            operation,
            name,
            CHART,
            "-f",
            CHART / "tests/e2e/values.yaml",
            "--set",
            "mesh.replicas=2",
            "--set-string",
            "image.repository=" + repo,
            "--set-string",
            "image.tag=" + tag,
            "--set",
            f"mesh.rolloutPartition={partition or 0}",
            "--timeout",
            "10m",
            *(["--wait"] if partition is None else []),
        )

    def write(pod, title):
        return api(
            pod,
            "monitors",
            {
                "name": title,
                "enabled": False,
                "interval_seconds": 60,
                "timeout_ms": 3000,
                "check": {"type": "tcp", "host": "example.org", "port": 443},
            },
        )["id"]

    def read(pod, mid, title):
        eventually(
            f"pod {pod} reading {title}",
            lambda: api(pod, "monitors/" + mid).get("name") == title,
        )

    run("k3d", "image", "import", args.old, args.new, "--cluster", args.cluster)
    run(*kubectl, "create", "namespace", ns)
    print(f"Using {ctx}/{ns}", flush=True)
    with tempfile.TemporaryDirectory() as d:
        run(
            "docker",
            "run",
            "--rm",
            "--network",
            "none",
            "--user",
            f"{os.getuid()}:{os.getgid()}",
            "-v",
            f"{d}:/out",
            args.old,
            "authority",
            "create",
            "--out",
            "/out/bundle.json",
        )
        run(
            *kubectl,
            "create",
            "secret",
            "generic",
            "mu-e2e-authority",
            "--from-file=" + d + "/bundle.json",
        )
    for key, value in [
        ("mu-e2e-bootstrap-token", token),
        ("mu-e2e-join-token", secrets.token_hex(32)),
    ]:
        run(
            *kubectl,
            "create",
            "secret",
            "generic",
            key,
            "--from-file=token=/dev/stdin",
            input=value.encode(),
        )
    install(args.old)
    original = [version(i, 6) for i in range(2)]
    assert original[0] != original[1], "two different member identities are required"
    initial = write(0, "before-roll")
    read(1, initial, "before-roll")
    install(args.new, 1)
    assert [version(0, 6), version(1, 7)] == original, (
        "partition or persistent identity changed"
    )
    left, right = write(0, "from-schema-6"), write(1, "from-schema-7")
    read(1, left, "from-schema-6")
    read(0, right, "from-schema-7")
    print(
        "PASS mixed 6/7: original node identities and cross-version writes", flush=True
    )
    install(args.new, 0)
    assert [version(i, 7) for i in range(2)] == original, (
        "roll changed the node identity"
    )
    for pod in range(2):
        for mid, title in [
            (initial, "before-roll"),
            (left, "from-schema-6"),
            (right, "from-schema-7"),
        ]:
            read(pod, mid, title)
    print("PASS 7/7: both members retained all writes")


if __name__ == "__main__":
    main()
