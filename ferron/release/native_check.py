"""Verify installed Ferron binaries on an isolated native acceptance runner."""

import os
import platform
import plistlib
import struct
import subprocess
import sys
from pathlib import Path


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


def pe_machine(path):
    with path.open("rb") as binary:
        require(binary.read(2) == b"MZ", path)
        binary.seek(60)
        binary.seek(struct.unpack("<I", binary.read(4))[0])
        require(binary.read(4) == b"PE\0\0", path)
        return struct.unpack("<H", binary.read(2))[0]


def check(root, version, architecture):
    host = platform.machine().lower()
    require(
        host in {"amd64", "x86_64"} if architecture == "x86_64" else host == "arm64",
        host,
    )
    if sys.platform == "win32":
        require(architecture == "x86_64", architecture)
        cli_version = version
        resources = root
        cli = root / "bin/ferron.exe"
        for path in [root / "Ferron.exe", cli, root / "bin/ferron-update.exe"]:
            require(pe_machine(path) == 0x8664, path)
    elif sys.platform == "darwin":
        cli_version = version.split("-")[0]
        contents = root / "Contents"
        resources = contents / "Resources"
        cli = contents / "MacOS/cli"
        info = plistlib.loads((contents / "Info.plist").read_bytes())
        require(
            info["CFBundleShortVersionString"] == cli_version,
            info["CFBundleShortVersionString"],
        )
        require(info["CFBundleIdentifier"] == "io.github.aprazdnikov.Ferron", root)
        require(
            info["CFBundleVersion"] == version.replace("-", "."),
            info["CFBundleVersion"],
        )
        subprocess.run(["codesign", "--verify", "--strict", "--deep", root], check=True)
        for name in ("ferron", "cli", "ferron-update"):
            subprocess.run(
                ["lipo", contents / "MacOS" / name, "-verify_arch", architecture],
                check=True,
            )
    else:
        raise RuntimeError("Run on Windows or macOS")
    for name in [
        "NOTICE.md",
        "LICENSE-APACHE",
        "LICENSE-GPL",
        "licenses.md",
        "updater-licenses.md",
    ]:
        require((resources / name).stat().st_size > 0, name)
    reported = subprocess.check_output([cli, "--version"], text=True, timeout=30)
    require("Ferron" in reported and cli_version in reported.split(), reported)
    print(architecture, reported.strip())


if __name__ == "__main__":
    check(Path(sys.argv[1]), os.environ["RELEASE_VERSION"], sys.argv[2])
