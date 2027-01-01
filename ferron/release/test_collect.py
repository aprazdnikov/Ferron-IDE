import hashlib
import json
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import collect


class ArtifactTests(unittest.TestCase):
    def test_only_successful_attempt_for_expected_revision(self):
        repository = {"full_name": collect.publish.REPO, "id": 17}
        run = dict(
            id=10, run_attempt=2, head_repository=repository, repository=repository,
            head_sha="abc", head_branch="g17/integration", event="workflow_dispatch",
            path=".github/workflows/ferron-release.yml",
        )
        job = dict(run_id=10, run_attempt=2, started_at="01", completed_at="03", name="package (windows-2022)", conclusion="success", head_sha="abc")
        origin = dict(id=10, repository_id=17, head_repository_id=17, head_sha="abc")
        artifact = dict(workflow_run=origin, created_at="02", name="ferron-windows-2022-attempt-2", expired=False)
        responses = {
            "runs/10/attempts/2": run,
            "runs/10/attempts/2/jobs?per_page=100": {"jobs": [job]},
            "runs/10/artifacts?per_page=100": {"artifacts": [artifact]},
        }

        def selected():
            return list(collect.artifacts("10:2", "abc", "1.33.0-4"))

        with patch.object(collect, "api", responses.__getitem__):
            self.assertEqual(selected(), [("windows-2022", artifact)])
            for key, value in (
                ("head_sha", "xyz"), ("head_branch", "main-extra"),
                ("run_attempt", 1), ("event", "pull_request"),
                ("path", ".github/workflows/ferron-trial.yml"), ("event", "push"), ("head_repository", {"full_name": "fork"}),
            ):
                with patch.dict(run, {key: value}), self.assertRaises(ValueError):
                    selected()
            for key in ("id", "repository_id", "head_repository_id", "head_sha"):
                with patch.dict(origin, {key: 99}), self.assertRaises(ValueError):
                    selected()
            with patch.dict(artifact, created_at="00"), self.assertRaises(ValueError):
                selected()
            for item, change in (
                (job, {"run_attempt": 1}),
                (job, {"conclusion": "failure"}), (job, {"name": "package (macos-26)"}),
                (artifact, {"expired": True}), (artifact, {"name": "ferron-windows-2022-attempt-1"}),
            ):
                with patch.dict(item, change):
                    self.assertEqual(selected(), [])

    def test_renamed_trial_cannot_replace_collected_package(self):
        publish = collect.publish
        version = "1.33.0-4"
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            for name in publish.names(version, False):
                (folder / name).write_bytes(b"release")
            receipt = folder / publish.RECEIPT
            snapshot = publish.describe(folder, version, False)
            with self.assertRaises(ValueError):
                publish.require_collection(folder, snapshot, version, False)
            receipt.write_text(json.dumps({"snapshot": json.loads(snapshot), "runs": ["10:2"]}))
            publish.require_collection(folder, snapshot, version, False)
            (folder / "test.exe").write_bytes(b"trial")
            (folder / "test.exe").replace(folder / f"Ferron-{version}-windows-x86_64.exe")
            changed = publish.describe(folder, version, False)
            with self.assertRaises(ValueError):
                publish.require_collection(folder, changed, version, False)
            receipt.write_text(json.dumps({"snapshot": json.loads(changed), "runs": ["10:2"]}))
            with patch.object(publish.subprocess, "run"), patch.object(
                publish, "describe", return_value=snapshot
            ), self.assertRaisesRegex(ValueError, "verified release"):
                publish.require_collection(folder, changed, version, True)

    def test_archive_and_installer_integrity(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / "1.zip"
            digest = hashlib.sha256(b"installer").hexdigest()
            with zipfile.ZipFile(archive, "w") as package:
                package.writestr("REVISION", "abc")
                package.writestr("VERSION", "1.33.0-4")
                package.writestr("SHA256SUMS", f"{digest}  ./trial.exe")
                package.writestr("trial.exe", b"modified")
            for revision, version in (("bad", "1.33.0-4"), ("abc", "bad"), ("abc", "1.33.0-4")):
                with self.assertRaises(ValueError):
                    collect.extract(archive, revision, version, ["trial.exe"], root)
            with zipfile.ZipFile(archive, "a") as package:
                package.writestr("TRIAL.sig", b"stand")
            with self.assertRaisesRegex(ValueError, "Disposable"):
                collect.extract(archive, "abc", "1.33.0-4", ["trial.exe"], root)
            artifact = dict(id=1, digest="sha256:" + digest, expired=False)
            with patch.object(collect.subprocess, "run"), self.assertRaisesRegex(ValueError, "digest"):
                collect.download(artifact, root)


if __name__ == "__main__":
    unittest.main()
