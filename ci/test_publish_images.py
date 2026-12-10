import json
import unittest
from unittest.mock import Mock

from publish_chart import INDEX_TYPES
from publish_images import promote


class PublishedImage(unittest.TestCase):
    def test_retry_accepts_both_original_builds_but_never_retargets_a_version(self):
        builds = {"amd64": "sha256:" + "a" * 64, "arm64": "sha256:" + "b" * 64}
        raw = json.dumps({
            "mediaType": INDEX_TYPES[0],
            "manifests": [
                {"digest": v, "platform": {"os": "linux", "architecture": k}}
                for k, v in builds.items()
            ],
        }).encode()
        ref = "ghcr.io/meshuptime/node"
        create = Mock()
        digest = promote(ref, "v1", builds, Mock(side_effect=[None, raw]), create)
        create.assert_called_once_with([f"{ref}@{d}" for d in builds.values()])
        create.reset_mock()
        self.assertEqual(promote(ref, "v1", builds, lambda: raw, create), digest)
        with self.assertRaisesRegex(ValueError, "refusing to replace"):
            promote(ref, "v1", {**builds, "arm64": "sha256:" + "c" * 64}, lambda: raw, create)
        create.assert_not_called()
