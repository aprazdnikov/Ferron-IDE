import os
import tempfile
import unittest
from contextlib import chdir
from pathlib import Path
from unittest.mock import patch

from cryptography.exceptions import InvalidSignature

import trial


class TrialTests(unittest.TestCase):
    def test_native_origin_and_signature(self):
        version = trial.build_profile.package_version("")
        for platform, (system, arch, suffix) in trial.TARGETS.items():
            with (
                self.subTest(platform=platform),
                tempfile.TemporaryDirectory() as directory,
                chdir(directory),
                patch.dict(
                    os.environ,
                    TRIAL_PLATFORM=platform, RUNNER_OS=system, RUNNER_ARCH=arch,
                    GITHUB_SHA="abc", GITHUB_RUN_ID="1", GITHUB_RUN_ATTEMPT="2",
                    GITHUB_EVENT_NAME="push", GITHUB_REF="refs/heads/g17/integration",
                    GITHUB_REPOSITORY=trial.publish.REPO, RUNNER_ENVIRONMENT="github-hosted",
                    GITHUB_OUTPUT="outputs", RUNNER_TEMP=directory, RELEASE_VERSION=version,
                ),
                patch.object(trial.subprocess, "check_output", return_value="abc"),
            ):
                folder = Path("dist")
                folder.mkdir()
                (folder / "REVISION").write_text("abc")
                for name in trial.publish.names(version, suffix is None):
                    if not suffix or name.endswith(suffix):
                        package = folder / name
                        package.write_bytes(b"trial")
                trial.main("generate")
                os.environ["TRIAL_PIN"] = Path("outputs").read_text().strip().removeprefix("pin=")
                trial.main("sign")
                self.assertFalse(Path("trial.key").exists())
                trial.main("verify")
                with patch.dict(os.environ, GITHUB_SHA="bad"), self.assertRaises(ValueError):
                    trial.main("verify")
                with patch.dict(os.environ, GITHUB_RUN_ATTEMPT="3"), self.assertRaises(InvalidSignature):
                    trial.main("verify")
                package.write_bytes(b"substitution")
                with self.assertRaises(InvalidSignature):
                    trial.main("verify")


if __name__ == "__main__":
    unittest.main()
