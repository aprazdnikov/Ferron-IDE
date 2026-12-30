import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import build


class LocalBuildTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        cache = root / "cache"
        self.enterContext(
            patch.multiple(
                build,
                ROOT=root,
                LOCAL=root,
                CACHE=cache,
                SOURCE=cache / "src",
                BUILD=cache / "build",
                DIST=root / "dist",
            )
        )
        self.enterContext(patch.dict(os.environ))

    def test_only_public_hub_key_reaches_editor_build(self):
        pin = "FERRON_HUB_PUBLIC_KEY_HEX"
        os.environ["FERRON_HUB_PRIVATE_KEY"] = "unused-test-value"
        os.environ["FERRON_UPDATE_KEY"] = "unused-updater-path"
        for value in (None, "", "0" * 64, "A" * 64, "a" * 63, "a1" * 32):
            if value is None:
                os.environ.pop(pin, None)
            else:
                os.environ[pin] = value
            for release in (False, True):
                with patch.object(build, "run") as run:
                    build.compile_binaries(release)
                editor, updater = (call.kwargs["env"] for call in run.call_args_list)
                self.assertEqual(editor.get(pin), value if value == "a1" * 32 else None)
                self.assertNotIn(pin, updater)
                for environment in (editor, updater):
                    self.assertNotIn("FERRON_HUB_PRIVATE_KEY", environment)
                    self.assertNotIn("FERRON_UPDATE_KEY", environment)

    def test_snapshot_uses_worktree_and_detects_backdated_changes(self):
        original = build.ROOT / "main.rs"
        original.write_text("before")
        (build.ROOT / ".local-build.sh").write_text("private")
        with patch.object(
            build.subprocess, "check_output", side_effect=[b"main.rs\0", b""] * 3
        ):
            first = build.snapshot()
            cached = build.SOURCE / "main.rs"
            timestamp = cached.stat().st_mtime_ns
            directory_time = cached.parent.stat().st_mtime_ns
            original.touch()
            self.assertEqual(first, build.snapshot())
            self.assertEqual(timestamp, cached.stat().st_mtime_ns)
            self.assertEqual(directory_time, cached.parent.stat().st_mtime_ns)
            original.write_text("after")
            os.utime(original, (1, 1))
            self.assertNotEqual(first, build.snapshot())
            self.assertGreater(cached.stat().st_mtime, 1)
            self.assertFalse((build.SOURCE / ".local-build.sh").exists())

    def test_license_integrity_and_dependency_changes(self):
        (build.SOURCE / "assets").mkdir(parents=True)

        def generate(*args, **kwargs):
            if "stdout" in kwargs:
                kwargs["stdout"].write(b"### All license texts:")
            else:
                Path(args[-1]).write_text("### All license texts:")

        with (
            patch.object(build.subprocess, "check_output", return_value="cargo-about"),
            patch.object(build, "run", side_effect=generate) as run,
        ):
            build.licenses({})
            build.licenses({})
            self.assertEqual(run.call_count, 2)
            (build.CACHE / "licenses/licenses.md").write_text("corrupt")
            build.licenses({})
            self.assertEqual(run.call_count, 4)
            build.licenses({Path("Cargo.lock"): "changed"})
            self.assertEqual(run.call_count, 6)

    @unittest.skipUnless(shutil.which("openssl"), "requires OpenSSL")
    def test_signature_with_disposable_key(self):
        folder = build.ROOT
        private = folder / "test.pem"
        public = folder / "public.der"
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "Ed25519", "-out", private], check=True
        )
        subprocess.run(
            [
                "openssl",
                "pkey",
                "-in",
                private,
                "-pubout",
                "-outform",
                "DER",
                "-out",
                public,
            ],
            check=True,
        )
        os.environ["FERRON_UPDATE_KEY"] = str(private)
        (folder / "installer").write_bytes(b"binary")
        (folder / "local-manifest.json").write_bytes(
            build.publish.describe_files(folder, build.VERSION, ["installer"])
        )
        with (
            patch.object(build.sys, "platform", "darwin"),
            patch.object(build, "packages", return_value=["installer"]),
            patch.object(build.publish, "PUBLIC", public),
        ):
            build.verify(folder, sign=True)
            build.verify(folder)
            (folder / build.publish.SIGNATURE).write_bytes(b"invalid")
            with self.assertRaises(subprocess.CalledProcessError):
                build.verify(folder)

    def test_clean_preserves_packages(self):
        build.CACHE.mkdir()
        build.DIST.mkdir()
        with patch("sys.argv", ["build.py", "clean"]):
            build.main()
        self.assertFalse(build.CACHE.exists())
        self.assertTrue(build.DIST.exists())

    def test_candidate_rejects_mismatched_revision_dirty_tree_and_stale_version(self):
        manifest = build.ROOT / "crates/zed/Cargo.toml"
        manifest.parent.mkdir(parents=True)
        manifest.write_text('[package]\nversion = "0.0.0"')
        with patch.object(
            build.subprocess,
            "check_output",
            side_effect=["other", "rev", b" M file", "rev", b""],
        ):
            for message in ["commit", "clean", "editor"]:
                with self.assertRaisesRegex(ValueError, message):
                    build.check_candidate("rev")

    @unittest.skipUnless(Path("/proc/self/smaps").is_file(), "Linux memory accounting")
    def test_benchmark_counts_resident_executable_pages(self):
        from release.benchmark import memory_sample

        metrics = memory_sample(os.getpid())
        self.assertGreater(metrics["binary_mib"], 0)
        self.assertGreater(metrics["binary_rss_mib"], 0)
        self.assertLessEqual(metrics["binary_rss_mib"], metrics["rss_mib"])

    def test_package_version_and_upgrade_direction(self):
        from release import build_profile as profile
        directory = build.ROOT / "ferron/release"
        directory.mkdir(parents=True)
        (directory / "VERSION").write_text("1.2.3-7")
        manifest = build.ROOT / "crates/zed/Cargo.toml"
        manifest.parent.mkdir(parents=True)
        manifest.write_text('[package]\nversion = "1.2.3"\n')
        (directory / "acceptance.json").write_text(
            json.dumps({"previous": "1.2.3-6", "candidate": "1.2.3-7"})
        )
        branch = "refs/heads/g17/integration"
        with patch.object(profile, "DIRECTORY", directory):
            self.assertEqual(profile.package_version("refs/tags/v1.2.3-7"), "1.2.3-7")
            with self.assertRaisesRegex(ValueError, "Tag"):
                profile.package_version("refs/tags/v1.2.3-8")
            with (
                patch.dict(
                    os.environ,
                    GITHUB_REF="refs/tags/v1.2.3-7",
                    RELEASE_VERSION="1.2.3-8",
                ),
                patch.object(profile.sys, "argv", ["build_profile.py"]),
                self.assertRaisesRegex(ValueError, "RELEASE_VERSION"),
            ):
                profile.main()
            (directory / "VERSION").write_text("1.2.3-8")
            for candidate in ("1.2.3-6", "1.2.3-7", "1.2.3-8", "1.2.4-1"):
                (directory / "acceptance.json").write_text(
                    json.dumps({"previous": "1.2.3-7", "candidate": candidate})
                )
                if candidate == "1.2.3-8":
                    self.assertEqual(profile.package_version(branch), candidate)
                else:
                    with self.assertRaises(ValueError):
                        profile.package_version(branch)

    def test_linux_prebuilt_package_tracks_effective_hub_key(self):
        for folder, names in [
            (build.BUILD / "release", [name + build.EXE for name in build.BINARIES]),
            (build.SOURCE / "assets", ["licenses.md", "updater-licenses.md"]),
        ]:
            folder.mkdir(parents=True)
            for name in names:
                (folder / name).write_bytes(b"input")

        def stage(*args, cwd):
            self.assertEqual(args[:2], ("bash", "ferron/release/linux.sh"))
            self.assertEqual(cwd, build.SOURCE)
            self.assertEqual(args[4], build.BUILD)
            output = args[3] / f"ferron-{build.VERSION}-linux-x86_64"
            output.mkdir()
            (output / "installer").write_bytes(b"binary")

        with (
            patch.dict(os.environ, {}, clear=True),
            patch.object(build.sys, "platform", "linux"),
            patch.object(build, "packages", return_value=["installer"]),
            patch.object(build, "release", return_value={}),
            patch.object(build, "verify"),
            patch.object(build, "run", side_effect=stage) as package,
        ):
            for key, builds in [
                ("", 1), ("0" * 64, 1), ("A" * 64, 1),
                ("ab" * 32, 2), ("ab" * 32, 2), ("cd" * 32, 3), ("", 4),
            ]:
                os.environ["FERRON_HUB_PUBLIC_KEY_HEX"] = key
                build.package(False)
                self.assertEqual(package.call_count, builds)

    def test_package_cache_and_tamper_detection(self):
        def stage(destination):
            destination.mkdir()
            (destination / "installer").write_bytes(b"binary")

        for folder, names in [
            (build.BUILD / "release", [name + build.EXE for name in build.BINARIES]),
            (build.SOURCE / "assets", ["licenses.md", "updater-licenses.md"]),
        ]:
            folder.mkdir(parents=True)
            for name in names:
                (folder / name).write_bytes(b"input")
        os.environ.pop("LK_CUSTOM_WEBRTC", None)
        with (
            patch.object(build.sys, "platform", "darwin"),
            patch.object(build, "packages", return_value=["installer"]),
            patch.object(build, "release", return_value={}),
            patch.object(build, "build_package", side_effect=stage) as package,
        ):
            build.package(False)
            first = build.current()
            build.package(False)
            package.assert_called_once()
            (first / "installer").write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "checksum"):
                build.package(False)
            build.package(True)
            self.assertNotEqual(first, build.current())
            self.assertTrue(first.exists())
            (build.BUILD / "release" / ("cli" + build.EXE)).write_bytes(b"new")
            build.package(False)
            self.assertEqual(package.call_count, 3)
            with (
                patch.object(
                    build, "check_candidate", side_effect=[None, ValueError("dirty")]
                ),
                self.assertRaisesRegex(ValueError, "dirty"),
            ):
                build.candidate("rev", False)
            receipt = build.current() / "candidate-rev.json"
            self.assertFalse(receipt.exists())
            with patch.object(build, "check_candidate"):
                build.candidate("rev", False)
            record = json.loads(receipt.read_text())
            self.assertEqual(record["commit"], "rev")
            self.assertEqual(
                record["manifest_sha256"],
                build.digest(build.current() / "local-manifest.json"),
            )
            self.assertEqual(package.call_count, 3)


if __name__ == "__main__":
    unittest.main()
