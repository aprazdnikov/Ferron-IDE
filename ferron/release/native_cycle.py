"""Install a pinned baseline, trial package and baseline again on disposable runners."""

import hashlib
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from native_check import check, require

from build_profile import acceptance

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tests"))
from f72_isolation import markers, credentials

VERSIONS = acceptance()
BASELINE = VERSIONS["previous"]
DIGESTS = VERSIONS["sha256"]


def run(*args):
    subprocess.run(args, check=True, timeout=300)


def cycle(directory, verify_credentials):
    require(
        os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted",
        "Disposable runner required",
    )
    require(
        os.environ.get("GITHUB_REF") == "refs/heads/ferron/fer33-native",
        "Trial branch only",
    )
    candidate = os.environ["RELEASE_VERSION"]
    require(candidate == VERSIONS["candidate"], candidate)
    windows = sys.platform == "win32"
    require(windows or sys.platform == "darwin", sys.platform)
    arch = "x86_64" if windows else os.environ["FERRON_ARCH"]
    suffix = (
        "windows-x86_64.exe"
        if windows
        else "macos-{}.pkg".format("aarch64" if arch == "arm64" else arch)
    )
    root = (
        Path(os.environ["LOCALAPPDATA"]) / "Programs/Ferron"
        if windows
        else Path("/Applications/Ferron.app")
    )
    require(not root.exists(), root)
    config = Path(os.environ["APPDATA"]) if windows else Path.home() / ".config"
    files = {
        config
        / ("Ferron" if windows else "ferron")
        / "settings.json": '{"buffer_font_size":16,"auto_update":false}',
        config
        / ("Zed" if windows else "zed")
        / "settings.json": '{"buffer_font_size":17}',
        directory / "sample/main.py": 'print("Ferron")\n',
    }
    files.update(markers(Path.home()))
    for path, content in files.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("x", encoding="utf-8", newline="") as stream:
            stream.write(content)
    old = directory / f"Ferron-{BASELINE}-{suffix}"
    new = Path("dist").resolve() / f"Ferron-{candidate}-{suffix}"
    require(new.is_file(), new)
    run(
        "curl.exe" if windows else "curl",
        "-fsSL",
        "--retry",
        "3",
        "-o",
        old,
        f"https://github.com/aprazdnikov/Ferron-IDE/releases/download/v{BASELINE}/{old.name}",
    )
    digest = hashlib.sha256()
    with old.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    require(digest.hexdigest() == DIGESTS[suffix], old)

    def verify_files():
        verify_credentials()
        for path, content in files.items():
            require(path.read_bytes() == content.encode(), path)

    for package, version in [(old, BASELINE), (new, candidate), (old, BASELINE)]:
        print("Installing", package, flush=True)
        if windows:
            run(package, "/S")
        else:
            run("sudo", "installer", "-pkg", package, "-target", "/")
        check(root, version, arch)
        verify_files()
    if windows:
        run(root / "Uninstall.exe", "/S", f"_?={root}")
        require(not (root / "Ferron.exe").exists(), root)
    else:
        run("sudo", "rm", "-rf", root)
        run("sudo", "pkgutil", "--forget", "io.github.aprazdnikov.Ferron")
        require(not root.exists(), root)
    verify_files()
    for path in files:
        path.unlink()
    print("Install, upgrade, rollback and removal passed", suffix)


if __name__ == "__main__":
    with (
        tempfile.TemporaryDirectory() as temporary,
        credentials() as verify_credentials,
    ):
        cycle(Path(temporary), verify_credentials)
