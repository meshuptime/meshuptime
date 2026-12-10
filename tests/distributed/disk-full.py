"""Exhaust a disposable node's bounded tmpfs, then verify its acknowledged writes."""

import argparse
import json
import secrets
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HELPER = "alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc"
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def docker(*args):
    return subprocess.check_output(["docker", *map(str, args)], text=True).strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="meshuptime/node:dev")
    args = parser.parse_args()
    name = "mu-disk-" + secrets.token_hex(6)
    volume = name + "-data"
    token = secrets.token_hex(32)
    docker(
        "volume",
        "create",
        "--driver",
        "local",
        "--opt",
        "type=tmpfs",
        "--opt",
        "device=tmpfs",
        "--opt",
        "o=size=48m,uid=65532,gid=65532,mode=0700",
        volume,
    )

    def pressure(script):
        # Only this run's volume, never a path on the workstation or another container.
        return docker(
            "run",
            "--rm",
            "--network",
            "none",
            "--read-only",
            "--cap-drop=ALL",
            "--user",
            "65532:65532",
            "-v",
            volume + ":/pressure",
            HELPER,
            "sh",
            "-ec",
            """awk '$2=="/pressure" && $3=="tmpfs" {ok=1} END{exit !ok}' /proc/mounts
test "$(df -kP /pressure | awk 'END {print $2}')" = 49152
"""
            + script,
        )

    with tempfile.TemporaryDirectory() as tmp:
        key = Path(tmp, "bootstrap.token")
        key.write_text(token)
        key.chmod(
            0o444
        )  # the nonroot node reads the bind, its parent is private on the host
        config = ROOT / "deploy/compose/single-node/config.toml"
        docker(
            "run",
            "-d",
            "--name",
            name,
            "--init",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt",
            "no-new-privileges",
            "--tmpfs",
            "/tmp",
            "-p",
            "127.0.0.1::8080",
            "-v",
            volume + ":/var/lib/meshuptime",
            "-v",
            f"{config}:/etc/meshuptime/config.toml:ro",
            "-v",
            f"{key}:/run/token:ro",
            "-e",
            "MESHUPTIME__AUTH__BOOTSTRAP_TOKEN_FILE=/run/token",
            "-e",
            "MESHUPTIME__ORCHESTRATION__ADVERTISE_HOST=127.0.0.1",
            args.image,
            "serve",
            "--init",
            "--config",
            "/etc/meshuptime/config.toml",
        )
        base = "http://" + docker("port", name, "8080/tcp")

        def api(path, body=None, headers=None):
            req = urllib.request.Request(
                base + path,
                headers={
                    "Authorization": "Bearer " + token,
                    "Content-Type": "application/json",
                    **(headers or {}),
                },
                data=json.dumps(body).encode() if body is not None else None,
            )
            try:
                response = OPENER.open(req, timeout=12)
            except urllib.error.HTTPError as error:
                response = error
            with response:
                return response.status, response.headers, response.read()

        def monitor(label):
            return api(
                "/api/v1/monitors",
                {
                    "name": label,
                    "enabled": False,
                    "interval_seconds": 60,
                    "timeout_ms": 5000,
                    "check": {"type": "tcp", "host": "example.com", "port": 443},
                },
                {"Idempotency-Key": label},
            )

        try:
            end = time.monotonic() + 90
            while True:
                try:
                    if (
                        api("/readyz")[0] == 200
                        and api("/api/v1/tokens?limit=1")[0] == 200
                    ):
                        break
                except OSError:
                    pass
                if time.monotonic() >= end:
                    raise RuntimeError(
                        f"{name}: initial readiness or authentication timed out"
                    )
                time.sleep(0.25)
            status, _, raw = monitor("before-pressure")
            assert status == 201, status
            saved = [json.loads(raw)]
            pressure("""test ! -e /pressure/test-filler
if dd if=/dev/zero of=/pressure/test-filler bs=4096 2>/dev/null; then exit 1; fi
test "$(df -kP /pressure | awk 'END {print $4}')" = 0""")
            try:
                # Previously allocated WAL pages can still accept a few legitimate writes.
                for i in range(256):
                    status, headers, raw = monitor(f"during-pressure-{i}")
                    if status == 201:
                        saved.append(json.loads(raw))
                        continue
                    problem = json.loads(raw)
                    assert (
                        status == 503
                        and headers.get_content_type() == "application/problem+json"
                    ), (status, problem)
                    assert problem["code"] in (
                        "storage-unavailable",
                        "write-outcome-unknown",
                    ), problem
                    assert headers.get("Retry-After"), problem
                    print(
                        f"{name}: zero free blocks; write returned {status} {problem['code']}",
                        flush=True,
                    )
                    break
                else:
                    raise RuntimeError("disk pressure never reached a database write")
                assert api("/livez")[0] == 200
            finally:
                pressure(": > /pressure/test-filler")
            # Corrosion can exit on ENOSPC. Allow the normal supervisor to restart it;
            # reusing a key also covers a lost acknowledgement around its recovery.
            restored = time.monotonic()
            while True:
                status, _, raw = monitor("after-pressure")
                if status == 201:
                    break
                assert status == 503 and time.monotonic() - restored < 120, (
                    status,
                    raw[:300],
                )
                time.sleep(1)
            saved.append(json.loads(raw))
            for item in saved:
                status, _, raw = api("/api/v1/monitors/" + item["id"])
                assert (
                    status == 200
                    and json.loads(raw)["revision"]["id"] == item["revision"]["id"]
                )
            assert (
                docker("inspect", "-f", "{{.RestartCount}} {{.State.Running}}", name)
                == "0 true"
            )
            print(
                f"Recovered in {time.monotonic() - restored:.2f}s without a node restart; "
                f"all {len(saved)} acknowledged revisions are readable."
            )
        finally:
            docker("stop", name)


if __name__ == "__main__":
    main()
