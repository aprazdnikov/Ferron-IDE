import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = (ROOT / "ferron/release/linux.sh").read_text()
BINARIES = ("bin/ferron", "bin/ferron-update", "libexec/ferron-editor", "remote-server")


class LinuxPackagingTests(unittest.TestCase):
    def check_package(self, diagnostic="", requirement="2.35", status=0):
        with tempfile.TemporaryDirectory() as directory:
            # Exercise the production checks without building or running release binaries.
            checks = SCRIPT[SCRIPT.index("binaries=("):SCRIPT.index("dpkg-deb ")]
            result = subprocess.run(
                ["bash", "-euo", "pipefail", "-c", r'''
stage=$PWD
app=$PWD
prefix=$PWD
version=1.0.0-1
FERRON_MAX_GLIBC=2.35
diagnostic=$1
requirement=$2
status=$3
function /lib64/ld-linux-x86-64.so.2 {
    [[ $1 == --inhibit-cache && $2 == --list ]] || return 2
    echo "${3#"$PWD/"}"
    if [[ $3 == "$PWD/$diagnostic" ]]; then
        if [[ $status == 0 ]]; then echo "version missing" >&2; fi
        return "$status"
    fi
}
readelf() {
    [[ $1 == --version-info && $2 == --wide ]] || return 2
    shift 2
    for binary in "$@"; do
        echo "${binary#"$PWD/"}" >> inspected
        echo "Name: GLIBC_2.9 Flags: none"
        if [[ $binary == "$stage/remote-server" ]]; then
            echo "Name: GLIBC_$requirement Flags: none"
        fi
    done
}
''' + checks, "test", diagnostic, requirement, str(status)],
                cwd=directory, capture_output=True, text=True,
            )
            control = Path(directory, "DEBIAN/control")
            if diagnostic or requirement == "2.36":
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(control.exists())
                return result.stderr
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertCountEqual(result.stdout.splitlines(), BINARIES)
            self.assertCountEqual(Path(directory, "inspected").read_text().splitlines(), BINARIES)
            return control.read_text()

    def test_loader_diagnostics(self):
        for binary in BINARIES:
            with self.subTest(binary=binary):
                error = self.check_package(binary)
                self.assertIn("version missing", error)
                self.assertIn("Cannot load", error)
                self.assertIn(binary, error)

    def test_loader_failure_without_diagnostics(self):
        self.assertIn("Cannot load", self.check_package("remote-server", status=1))

    def test_glibc_and_dependencies(self):
        self.assertIn("glibc 2.36, above the release baseline 2.35", self.check_package(requirement="2.36"))
        for version in ("2.31", "2.35"):
            control = self.check_package(requirement=version)
            self.assertIn("Architecture: amd64", control)
            depends = control.split("Depends: ")[1].splitlines()[0].split(", ")
            for package in (f"libc6 (>= {version})", "libstdc++6 (>= 11)",
                            "libasound2t64 | libasound2", "libglib2.0-0t64 | libglib2.0-0"):
                self.assertIn(package, depends)

    def test_release_baseline(self):
        docker = (ROOT / "ferron/release/Dockerfile").read_text()
        workflow = (ROOT / ".github/workflows/ferron-release.yml").read_text()
        workflow += (ROOT / ".github/actions/ferron-package/action.yml").read_text()
        docs = (ROOT / "ferron/RELEASE.md").read_text()
        self.assertTrue(docker.startswith("FROM ubuntu:22.04\n"))
        self.assertIn("ENV FERRON_MAX_GLIBC=2.35 CXX=clang++", docker)
        self.assertIn("Ubuntu 22.04 x86_64 с glibc 2.35", docs)
        self.assertIn("ubuntu-24.04", workflow)
        self.assertIn("docker build -t ferron-build - < ferron/release/Dockerfile", workflow)
        self.assertIn("ferron-build /work/src/ferron/release/linux.sh", workflow)
        self.assertIn("CARGO_PROFILE_RELEASE_LTO=off", SCRIPT)
        self.assertIn("$(uname -m) == x86_64", SCRIPT)


if __name__ == "__main__":
    unittest.main()
