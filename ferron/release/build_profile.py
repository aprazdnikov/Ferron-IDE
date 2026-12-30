"""One Cargo profile for packaged Ferron binaries and local editor builds."""

import json
import os
import re
import subprocess
import sys
from pathlib import Path


def environment():
    return {
        "CARGO_PROFILE_RELEASE_DEBUG": "0",
        "CARGO_PROFILE_RELEASE_LTO": "off",
        "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "256",
        "CARGO_PROFILE_RELEASE_OPT_LEVEL": "2",
    }


def commands(linux):
    binaries = ["-p", "zed", "-p", "cli", "--bin", "ferron", "--bin", "cli"]
    if linux:
        binaries.extend(["-p", "remote_server", "--bin", "remote-server"])
    prefix = ["cargo", "build", "--locked", "--release"]
    return [
        [*prefix, *binaries],
        [*prefix, "--manifest-path", "ferron/release/updater/Cargo.toml"],
    ]


DIRECTORY = Path(__file__).resolve().parent


def version_number(value):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*", value):
        raise ValueError(f"Invalid Ferron version {value}")
    return tuple(map(int, re.split("[.-]", value)))


def acceptance():
    data = json.loads((DIRECTORY / "acceptance.json").read_text())
    if version_number(data["candidate"]) <= version_number(data["previous"]):
        raise ValueError("Candidate must be newer than the previous installer")
    return data


def package_version(ref):
    version = (DIRECTORY / "VERSION").read_text().strip()
    version_number(version)
    if version != acceptance()["candidate"]:
        raise ValueError("Acceptance candidate does not match release version")
    if ref.startswith("refs/tags/") and ref != f"refs/tags/v{version}":
        raise ValueError("Tag does not match release version")
    manifest = (DIRECTORY.parents[1] / "crates/zed/Cargo.toml").read_text(
        encoding="utf-8"
    )
    if not re.search(
        r'^version\s*=\s*"' + re.escape(version.split("-")[0]) + r'"',
        manifest,
        re.MULTILINE,
    ):
        raise ValueError("Release version does not match Zed")
    return version


def main():
    if sys.argv[1:] == ["version"]:
        print(package_version(os.environ.get("GITHUB_REF", "")))
        return
    if sys.argv[1:]:
        raise SystemExit("Expected no arguments or version")
    env = {**os.environ, **environment()}
    ref = env.get("GITHUB_REF", "")
    if ref.startswith("refs/tags/") or ref == "refs/heads/ferron/fer33-native":
        expected = package_version(ref)
        if env.setdefault("RELEASE_VERSION", expected) != expected:
            raise ValueError("RELEASE_VERSION disagrees with the build reference")
    env.setdefault("CARGO_TARGET_DIR", str(Path("target").resolve()))
    editor, updater = commands(sys.platform == "linux")
    subprocess.run(editor, env=env, check=True)
    env.pop("FERRON_HUB_PUBLIC_KEY_HEX", None)
    subprocess.run(updater, env=env, check=True)


if __name__ == "__main__":
    main()
