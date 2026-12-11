import hashlib
import io
import unittest
from unittest.mock import patch
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit

from public_packages import verify


class PublicPackages(unittest.TestCase):
    def setUp(self):
        self.raw = b'{"schemaVersion":2}\n'
        digest = "sha256:" + hashlib.sha256(self.raw).hexdigest()
        self.proof = {
            "tag": "v1.2.3-rc.1",
            "commit": "abc",
            "images": {p: {"index": digest} for p in ("app", "corrosion", "node", "web")},
            "chart": {"manifest": digest},
        }
        self.reads = []

    def check(self, failures):
        def registry(req, timeout):
            url = urlsplit(req.full_url)
            self.assertEqual(url.netloc, "ghcr.io")
            if url.path == "/token":
                self.assertIsNone(req.get_header("Authorization"))
                (scope,) = parse_qs(url.query)["scope"]
                name = scope.removeprefix("repository:example/").removesuffix(":pull")
                if failures.get(name) in (401, 403):
                    raise HTTPError(req.full_url, failures[name], "", {}, io.BytesIO())
                return io.BytesIO(b'{"token":"anonymous"}')
            self.assertEqual(req.get_header("Authorization"), "Bearer anonymous")
            name, tag = url.path.removeprefix("/v2/example/").split("/manifests/")
            self.reads.append((name, tag))
            if failures.get(name) == 404:
                raise HTTPError(req.full_url, 404, "", {}, io.BytesIO())
            return io.BytesIO(b"another manifest" if failures.get(name) == "drift" else self.raw)

        with (
            patch.dict("os.environ", {"GH_TOKEN": "unused", "GITHUB_ACTOR": "publisher"}),
            patch("urllib.request.urlopen", side_effect=registry),
        ):
            verify(self.proof, "example", "v1.2.3-rc.1", "abc")

    def test_anonymous_read_checks_all_version_tags_including_the_chart(self):
        self.check({})
        self.assertCountEqual(self.reads, [
            (name, "v1.2.3-rc.1") for name in self.proof["images"]
        ] + [("charts/meshuptime", "1.2.3-rc.1")])

    def test_denied_missing_and_wrong_tags_are_reported_together(self):
        with self.assertRaises(ValueError) as failure:
            self.check({"node": 401, "web": 403, "app": "drift", "charts/meshuptime": 404})
        message = str(failure.exception)
        for name, reason in [("node", "401"), ("web", "403"), ("app", "digest"), ("charts/meshuptime", "404")]:
            self.assertRegex(message, rf"{name}:[^\n]+{reason}")
        self.assertNotIn("corrosion", message)

    def test_wrong_release_proof_fails_before_contacting_registry(self):
        with patch("urllib.request.urlopen") as fetch:
            for tag, commit in [("v1.2.3", "abc"), ("v1.2.3-rc.1", "other")]:
                with self.assertRaisesRegex(ValueError, "release proof"):
                    verify(self.proof, "example", tag, commit)
            fetch.assert_not_called()
