"""Step a real replica's wall clock forward and backward, then verify convergence.

Supply libfaketimeMT for the Linux node image's architecture. Only the new
Compose project's second node uses the library; the host clock never changes.
The project and its volumes are retained, with the wall clock restored.
"""

import argparse
import datetime
import json
import secrets
import subprocess
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def run(*args):
    return subprocess.check_output([str(x) for x in args], cwd=ROOT, text=True).strip()


def eventually(description, fn, timeout=180):
    end = time.monotonic() + timeout
    last = None
    while time.monotonic() < end:
        try:
            if result := fn():
                return result
        except (OSError, ValueError) as error:
            last = error
        time.sleep(0.5)
    raise RuntimeError(f"{description} timed out: {last}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--library", type=Path, required=True)
    parser.add_argument("--image", default="meshuptime/node:dev")
    parser.add_argument("--subnet-octet", type=int, required=True)
    args = parser.parse_args()
    lib = args.library.resolve(strict=True)
    project = "mu-clock-" + secrets.token_hex(4)
    state = ROOT / "target/mesh" / project
    run(
        "cargo",
        "xtask",
        "cluster",
        "up",
        "--nodes",
        "2",
        "--project",
        project,
        "--image",
        args.image,
        "--subnet-octet",
        args.subnet_octet,
    )
    print(f"Using isolated Compose project {project}", flush=True)
    clock = state / "clock"
    clock.mkdir()

    def offset(seconds):
        tmp = clock / "next"
        tmp.write_text(f"{seconds:+d}s\n")
        tmp.replace(clock / "offset")

    offset(0)
    override = state / "clock.compose.json"
    override.write_text(
        json.dumps(
            {
                "services": {
                    "node-b": {
                        "environment": {
                            "LD_PRELOAD": "/mu-clock.so",
                            "FAKETIME_TIMESTAMP_FILE": "/mu-clock/offset",
                            "FAKETIME_DONT_FAKE_MONOTONIC": "1",
                            "FAKETIME_NO_CACHE": "1",
                        },
                        "volumes": [f"{clock}:/mu-clock:ro", f"{lib}:/mu-clock.so:ro"],
                    }
                }
            }
        )
    )
    compose = [
        "docker",
        "compose",
        "-p",
        project,
        "--env-file",
        state / ".env",
        "-f",
        ROOT / "deploy/compose/mesh.yml",
        "-f",
        override,
        "--profile",
        "b",
    ]
    run(*compose, "up", "-d", "--no-build", "--no-deps", "node-b")
    bases = {s: "http://" + run(*compose, "port", "node-" + s, "8080") for s in "ab"}
    token = (state / "bootstrap.token").read_text().strip()

    def api(node, path, body=None):
        req = urllib.request.Request(
            bases[node] + "/api/v1/" + path,
            headers={
                "Authorization": "Bearer " + token,
                "Content-Type": "application/json",
            },
            data=json.dumps(body).encode() if body is not None else None,
        )
        with OPENER.open(req, timeout=4) as resp:
            return json.load(resp)

    def write(node, seconds):
        before = time.time()
        monitor = api(
            node,
            "monitors",
            {
                "name": f"clock-{node}-{seconds}",
                "enabled": False,
                "interval_seconds": 60,
                "timeout_ms": 5000,
                "check": {"type": "http", "url": "https://example.com/health"},
            },
        )
        stamp = datetime.datetime.fromisoformat(monitor["created_at"]).timestamp()
        after = time.time()
        if not before + seconds - 1 <= stamp <= after + seconds + 1:
            raise RuntimeError(
                f"{node}: wanted {seconds}s offset, observed {stamp - before:.3f}s"
            )
        print(
            f"{node} committed {monitor['id']} at measured offset {stamp - before:+.2f}s",
            flush=True,
        )
        return monitor

    def clock_visible(seconds):
        system = api("b", "system")
        started = datetime.datetime.fromisoformat(system["started_at"]).timestamp()
        return abs(started + system["uptime_seconds"] - time.time() - seconds) < 1.2

    committed = []
    try:
        for node in bases:
            eventually(
                "bootstrap authentication on " + node,
                lambda n=node: api(n, "auth/session"),
            )
        for seconds in (12, -12):
            offset(seconds)
            eventually(
                f"server wall clock at {seconds:+d}s",
                lambda s=seconds: clock_visible(s),
            )
            committed.extend((write("a", 0), write("b", seconds)))
    finally:
        offset(0)
    eventually("server wall clock restored", lambda: clock_visible(0))
    committed.append(write("b", 0))
    for node in bases:
        for record in committed:
            eventually(
                "replication of " + record["id"] + " on " + node,
                lambda n=node, r=record: (
                    api(n, "monitors/" + r["id"])["revision"]["id"]
                    == r["revision"]["id"]
                ),
            )
    print(f"Both nodes agree on all {len(committed)} revisions after healing.")


if __name__ == "__main__":
    main()
