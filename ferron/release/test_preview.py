import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import preview


class PreviewTests(unittest.TestCase):
    def exercise(self, error=None):
        self.writes = []
        tag = "v2"
        asset = dict(name="file", size=1, state="uploaded",
                     digest="sha256:" + hashlib.sha256(b"a").hexdigest())

        def api(path, method="GET", body=None):
            if method == "GET":
                if "?per_page" in path:
                    return [{"tag_name": tag}] if error == "duplicate" else []
                if path.endswith("/latest") and "PATCH" in self.writes:
                    return dict(id=19 if error == "wrong_latest" else 17,
                                tag_name=tag, prerelease=False, draft=False, assets=[asset])
                if path.endswith("/latest"):
                    return {"tag_name": "v0" if error == "latest" else "v1"}
                if path.endswith("/v2"):
                    return {"sha": "wrong" if error == "tag" else "rev"}
                return dict(id=17, tag_name=tag, prerelease=True, draft=True,
                            assets=[dict(asset, size=0)] if error == "digest" else [asset])
            self.writes.append(method)
            self.assertIs(body["prerelease"], method == "POST")
            self.assertEqual(body["make_latest"], "false" if method == "POST" else "true")
            self.assertIs(body["draft"], method == "POST")
            return dict(id=17, tag_name=tag, prerelease=(method == "POST" and error != "stable") or error == "still_preview",
                        draft=method == "POST", assets=[] if method == "POST" else [asset],
                        html_url="fixture")

        with tempfile.TemporaryDirectory() as folder, patch.object(preview, "api", api), \
                patch.object(preview.subprocess, "run") as upload:
            file = Path(folder) / "file"
            file.write_bytes(b"a")
            if error == "upload":
                upload.side_effect = OSError("upload failed")
            preview.publish("owner/repo", tag, "rev", "v1", "title", "notes", [file])
            self.assertNotIn("--clobber", upload.call_args.args[0])

    def test_only_verified_draft_becomes_latest(self):
        self.exercise()
        self.assertEqual(self.writes, ["POST", "PATCH"])

    def test_wrong_publication_state(self):
        for error in ("wrong_latest", "still_preview"):
            with self.subTest(error=error), self.assertRaises(ValueError):
                self.exercise(error)
            self.assertEqual(self.writes, ["POST", "PATCH"])

    def test_stop_before_publication(self):
        for error in ("duplicate", "tag", "stable", "latest", "upload", "digest"):
            with self.subTest(error=error), self.assertRaises((ValueError, OSError)):
                self.exercise(error)
            self.assertNotIn("PATCH", self.writes)


if __name__ == "__main__":
    unittest.main()
