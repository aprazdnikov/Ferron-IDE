"""Install pinned public packages on disposable native GUI runners."""

import hashlib
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from f72_isolation import credentials

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "release"))
from native_cycle import BASELINE, DIGESTS, check, require, run

ZED = {
    "Zed-x86_64.exe": "24dc5959b4b39de3e547176bd09c0fb8a2705e0cc66625f56eff54d775f395d5",
    "Zed-x86_64.dmg": "41f993a702f64ade9d17f717faa7ea9888b9586d5d35f493834937c889017695",
    "Zed-aarch64.dmg": "5d80497d046a802b9b9f418a35a3ff6ff31ccb691bcbba4328a8f0168e626938",
}


def fetch(directory, release, name, expected):
    target = directory / name
    run(
        "curl.exe" if sys.platform == "win32" else "curl",
        "-fsSL",
        "--retry",
        "3",
        "-o",
        target,
        f"https://github.com/{release}/{name}",
    )
    with target.open("rb") as stream:
        digest = hashlib.sha256()
        for data in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(data)
        require(digest.hexdigest() == expected, name)
    return target


def main(directory):
    require(
        os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted",
        "Disposable runner required",
    )
    require(sys.platform in ["win32", "darwin"], sys.platform)
    windows = sys.platform == "win32"
    machine = "arm64" if os.environ["RUNNER_ARCH"] == "ARM64" else "x86_64"
    arch = "aarch64" if machine == "arm64" else machine
    suffix = "windows-x86_64.exe" if windows else f"macos-{arch}.pkg"
    name = f"Zed-{arch}." + ("exe" if windows else "dmg")
    zed = fetch(
        directory, "zed-industries/zed/releases/download/v1.33.0", name, ZED[name]
    )
    if os.environ.get("FERRON_TRIAL") == "1":
        version = os.environ["RELEASE_VERSION"]
        ferron = Path("dist").resolve() / f"Ferron-{version}-{suffix}"
        require(ferron.is_file(), ferron)
    else:
        version = BASELINE
        ferron = fetch(
            directory,
            f"aprazdnikov/Ferron-IDE/releases/download/v{BASELINE}",
            f"Ferron-{BASELINE}-{suffix}",
            DIGESTS[suffix],
        )
    if windows:
        root = Path(os.environ["LOCALAPPDATA"]) / "Programs/Ferron"
        if root.exists():
            remaining = sorted(item.name for item in root.iterdir())
            print("After NSIS /S _?=:", remaining, flush=True)
            require(
                os.environ.get("FERRON_TRIAL") == "1"
                and remaining in ([], ["Uninstall.exe"]),
                remaining,
            )
        run(zed, "/VERYSILENT", "/NORESTART", "/SP-", f"/DIR={directory / 'Zed'}")
        run(ferron, "/S")
        editor = root / "Ferron.exe"
        upstream = directory / "Zed/Zed.exe"
    else:
        root = Path("/Applications/Ferron.app")
        require(not root.exists(), root)
        volume = directory / "volume"
        run("hdiutil", "attach", zed, "-nobrowse", "-mountpoint", volume)
        try:
            run("ditto", volume / "Zed.app", directory / "Zed.app")
        finally:
            run("hdiutil", "detach", volume)
        run("sudo", "installer", "-pkg", ferron, "-target", "/")
        editor = root / "Contents/MacOS/ferron"
        upstream = directory / "Zed.app/Contents/MacOS/zed"
    check(root, version, machine)
    require(upstream.is_file(), upstream)
    subprocess.run(
        [sys.executable, Path(__file__).with_name("f33-desktop.py")],
        check=True,
        env=dict(os.environ, FERRON_BIN=str(editor), ZED_BIN=str(upstream)),
        timeout=240,
    )
    if windows:
        import time

        run(root / "Uninstall.exe", "/S")
        for _ in range(100):
            if not root.exists():
                break
            time.sleep(0.1)
        require(not root.exists(), root)
        print("NSIS complete directory removal PASS")


if __name__ == "__main__":
    require(
        os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted",
        "Disposable runner required",
    )
    if sys.platform == "win32":
        run(sys.executable, "-m", "pip", "install", "pywin32==311")
    with tempfile.TemporaryDirectory() as temporary, credentials() as verify:
        main(Path(temporary))
        verify()
