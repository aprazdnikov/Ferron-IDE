"""Run cargo-deny against two otherwise identical local dependency graphs."""

from pathlib import Path
import json
import subprocess
import tempfile
import unittest

import notices

CONFIG = Path(__file__).resolve().parents[2] / "deny.toml"


class PolicyTest(unittest.TestCase):
    def test_missing_attribution(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            for name in ("LICENSE-GPL", "LICENSE-APACHE"):
                (folder / name).write_bytes((notices.ROOT / name).read_bytes())
            for name in ("licenses.md", "updater-licenses.md"):
                (folder / name).write_text("##### Used by:\nPermission is hereby granted")
            data = [name.encode() + b"\n" + p.read_bytes() for name, p in notices.ATTRIBUTIONS.items()]
            notice = folder / "NOTICE.md"
            notice.write_bytes(b"\n".join(data))
            notices.verify(folder)
            for text in data:
                notice.write_bytes(b"\n".join(item for item in data if item != text))
                with self.assertRaisesRegex(ValueError, "Missing attribution"):
                    notices.verify(folder)

    def test_dependency_license(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            dependency = root / "probe"
            dependency.mkdir()
            for project in (root, dependency):
                (project / "lib.rs").touch()
            (root / "Cargo.toml").write_text(
                '[workspace]\n[package]\nname="consumer"\nversion="0.1.0"\n'
                'license="MIT"\nedition="2024"\n[lib]\npath="lib.rs"\n'
                '[dependencies]\nprobe={path="probe"}\n'
            )
            for license_id in ("MIT", "AGPL-3.0-only"):
                (dependency / "Cargo.toml").write_text(
                    '[package]\nname="probe"\nversion="0.1.0"\nedition="2024"\n'
                    f'license="{license_id}"\n[lib]\npath="lib.rs"\n'
                )
                subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=root, check=True)
                result = subprocess.run(
                    ["cargo", "deny", "--offline", "--locked", "--format", "json",
                     "--config", str(CONFIG), "check", "licenses"],
                    cwd=root, capture_output=True, text=True,
                )
                if license_id == "MIT":
                    self.assertEqual(result.returncode, 0, result.stderr)
                else:
                    self.assertNotEqual(result.returncode, 0)
                    errors = [
                        json.loads(line)["fields"] for line in (result.stdout + result.stderr).splitlines()
                        if line.startswith("{") and json.loads(line)["fields"].get("severity") == "error"
                    ]
                    self.assertEqual([error["code"] for error in errors], ["rejected"])
                    self.assertIn(license_id, errors[0]["labels"][0]["span"])


if __name__ == "__main__":
    unittest.main()
