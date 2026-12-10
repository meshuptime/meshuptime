import hashlib
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch
from urllib.error import HTTPError

from publish_chart import (
    CHART_LAYER,
    INDEX_TYPES,
    check_platforms,
    existing_layer,
    publish,
    verify_published_chart,
)


class ReleaseTag(unittest.TestCase):
    def test_release_verifies_the_index_bytes_and_both_architectures(self):
        def index(arches):
            raw = json.dumps(
                {
                    "mediaType": INDEX_TYPES[0],
                    "manifests": [
                        {
                            "platform": {"os": "linux", "architecture": a},
                            "digest": "sha256:" + "a" * 64,
                        }
                        for a in arches
                    ],
                }
            ).encode()
            return raw, "sha256:" + hashlib.sha256(raw).hexdigest()

        raw, digest = index(["arm64", "amd64"])
        self.assertEqual(
            check_platforms(raw, digest),
            {a: "sha256:" + "a" * 64 for a in ("arm64", "amd64")},
        )
        with self.assertRaisesRegex(ValueError, "digest"):
            check_platforms(raw + b" ", digest)
        for arches in (["amd64"], ["amd64", "amd64"]):
            with self.assertRaisesRegex(ValueError, "platforms"):
                check_platforms(*index(arches))

    def test_only_an_explicit_registry_miss_allows_first_publish(self):
        for status, code, allowed in [
            (404, "MANIFEST_UNKNOWN", True),
            (404, "DENIED", False),
            (401, "UNAUTHORIZED", False),
            (503, "UNAVAILABLE", False),
        ]:
            error = HTTPError(
                "https://registry.example",
                status,
                "",
                {},
                io.BytesIO(json.dumps({"errors": [{"code": code}]}).encode()),
            )
            self.addCleanup(error.close)
            get = Mock(side_effect=error)
            if allowed:
                self.assertIsNone(existing_layer(get, None))
            else:
                with self.assertRaises(HTTPError):
                    existing_layer(get, None)

    def test_existing_tags_are_never_pushed(self):
        with (
            tempfile.TemporaryDirectory() as d,
            patch("publish_chart.subprocess.run") as run,
        ):
            path = Path(d) / "chart.tgz"
            path.write_bytes(b"known release")
            digest = "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest()
            get = Mock(
                return_value=io.BytesIO(
                    json.dumps(
                        {"layers": [{"digest": digest, "mediaType": CHART_LAYER}]}
                    ).encode()
                )
            )
            publish(path, existing_layer(get, None), "registry/charts", "helm")
            with self.assertRaises(ValueError):
                publish(path, "sha256:" + "a" * 64, "registry/charts", "helm")
            run.assert_not_called()
            publish(path, None, "registry/charts", "helm")
            run.assert_called_once_with(
                ["helm", "push", str(path), "oci://registry/charts"], check=True
            )

    def test_publication_requires_the_registry_layer_and_pulled_bytes_to_match(self):
        data = b"registry chart bytes"
        digest = "sha256:" + hashlib.sha256(data).hexdigest()
        manifest = json.dumps(
            {"layers": [{"mediaType": CHART_LAYER, "digest": digest}]}
        ).encode()
        ref = "registry.example/project/charts/meshuptime"
        with (
            tempfile.TemporaryDirectory() as d,
            patch("publish_chart.subprocess.run") as run,
        ):
            archive = Path(d) / "meshuptime-1.2.3.tgz"

            def check():
                return verify_published_chart(
                    lambda *_a, **_kw: io.BytesIO(manifest),
                    None,
                    archive,
                    "helm",
                    ref,
                    "1.2.3",
                )

            archive.write_bytes(b"another build")
            with self.assertRaisesRegex(ValueError, "published chart layer"):
                check()
            run.assert_not_called()
            archive.write_bytes(data)

            def pull(args, *, check):
                self.assertTrue(check)
                self.assertEqual(
                    args[:-1],
                    [
                        "helm",
                        "pull",
                        "oci://" + ref,
                        "--version",
                        "1.2.3",
                        "--destination",
                    ],
                )
                (Path(args[-1]) / archive.name).write_bytes(registry_bytes)

            run.side_effect = pull
            registry_bytes = b"wrong download"
            with self.assertRaisesRegex(ValueError, "pulled chart bytes"):
                check()
            registry_bytes = data
            proof = check()
            self.assertEqual(
                proof["manifest"], "sha256:" + hashlib.sha256(manifest).hexdigest()
            )
            self.assertEqual(proof["layer"], digest)
            self.assertEqual(proof["bytes"], len(data))
