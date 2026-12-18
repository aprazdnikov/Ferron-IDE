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

    @unittest.skipUnless(Path("/proc/self/smaps").is_file(), "Linux memory accounting")
    def test_benchmark_counts_resident_executable_pages(self):
        from release.benchmark import memory_sample

        metrics = memory_sample(os.getpid())
        self.assertGreater(metrics["binary_mib"], 0)
        self.assertGreater(metrics["binary_rss_mib"], 0)
        self.assertLessEqual(metrics["binary_rss_mib"], metrics["rss_mib"])

    def test_no_arguments_selects_only_compact_editor(self):
        editor = build.ROOT / "ferron"
        editor.touch()
        with (
            patch("sys.argv", ["build.py"]),
            patch.object(build, "compact_editor", return_value=editor) as compact,
            patch.object(build, "compile_binaries") as binaries,
            patch.object(build, "release") as release,
        ):
            build.main()
        compact.assert_called_once_with("compact")
        binaries.assert_not_called()
        release.assert_not_called()

    def test_compact_build_isolated_from_release(self):
        with patch.dict(os.environ, CARGO_PROFILE_RELEASE_OPT_LEVEL="2"):
            with patch.object(build, "run") as run:
                editor = build.compact_editor()
            self.assertEqual(os.environ["CARGO_PROFILE_RELEASE_OPT_LEVEL"], "2")
        run.assert_called_once()
        args = run.call_args.args
        self.assertEqual(args[args.index("--bin") + 1], "ferron")
        self.assertEqual(args.count("--bin"), 1)
        self.assertEqual(
            run.call_args.kwargs["env"]["CARGO_PROFILE_RELEASE_STRIP"], "symbols"
        )
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["CARGO_PROFILE_RELEASE_OPT_LEVEL"], "s")
        self.assertEqual(env["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"], "16")
        target = build.ROOT / "target/ferron-compact"
        self.assertEqual(Path(env["CARGO_TARGET_DIR"]), target)
        self.assertEqual(editor, target / "release" / ("ferron" + build.EXE))

    def test_editor_profiles_keep_separate_caches_and_match_hot_packages(self):
        for profile in build.EDITOR_PROFILES:
            with self.subTest(profile=profile), patch.object(build, "run") as run:
                editor = build.compact_editor(profile)
                env = run.call_args.kwargs["env"]
                self.assertEqual(
                    editor.parent.parent, build.ROOT / f"target/ferron-{profile}"
                )
                self.assertEqual(
                    env["CARGO_PROFILE_RELEASE_LTO"],
                    "thin" if profile == "thin" else "off",
                )
                packages = [] if profile == "compact" else ["editor", "search", "gpui"]
                self.assertEqual(
                    [
                        arg
                        for arg in run.call_args.args
                        if arg.startswith("profile.release.package.")
                    ],
                    [
                        f"profile.release.package.{package}.opt-level=2"
                        for package in packages
                    ],
                )
        with self.assertRaises(ValueError):
            build.compact_editor("../other")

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

    def test_package_version_and_upgrade_direction(self):
        profile = build.build_profile
        directory = build.ROOT / "ferron/release"
        directory.mkdir(parents=True)
        (directory / "VERSION").write_text("1.2.3-7")
        manifest = build.ROOT / "crates/zed/Cargo.toml"
        manifest.parent.mkdir(parents=True)
        manifest.write_text('[package]\nversion = "1.2.3"\n')
        branch = "refs/heads/ferron/fer33-native"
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
            for candidate in ("1.2.3-6", "1.2.3-7", "1.2.3-8", "1.2.4-1"):
                (directory / "acceptance.json").write_text(
                    json.dumps({"previous": "1.2.3-7", "candidate": candidate})
                )
                if candidate == "1.2.3-8":
                    self.assertEqual(profile.package_version(branch), candidate)
                else:
                    with self.assertRaises(ValueError):
                        profile.package_version(branch)

    def test_package_commands(self):
        profile = build.build_profile
        self.assertEqual(
            profile.environment(),
            {
                "CARGO_PROFILE_RELEASE_LTO": "thin",
                "CARGO_PROFILE_RELEASE_OPT_LEVEL": "s",
                "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "16",
                "CARGO_PROFILE_RELEASE_DEBUG": "0",
                "CARGO_PROFILE_RELEASE_STRIP": "symbols",
            },
        )
        for linux in (True, False):
            editor, updater = profile.commands(linux)
            self.assertEqual("remote-server" in editor, linux)
            self.assertEqual(editor[-6:], profile.overrides("thin"))
            for command in (editor, updater):
                self.assertEqual(
                    command[:4], ["cargo", "build", "--locked", "--release"]
                )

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
            with patch.dict(os.environ, CARGO_PROFILE_RELEASE_LTO="test-change"):
                build.package(False)
                self.assertEqual(package.call_count, 4)
            with patch.object(build.build_profile, "overrides", return_value=[]):
                build.package(False)
                self.assertEqual(package.call_count, 5)


if __name__ == "__main__":
    unittest.main()
