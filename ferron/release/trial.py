"""Bind disposable Desktop input to the checkout, runner and attempt."""

import argparse
import json
import os
import subprocess
from pathlib import Path

from cryptography.hazmat.primitives.asymmetric.ed25519 import (
    Ed25519PrivateKey,
    Ed25519PublicKey,
)

import build_profile
import publish

TARGETS = {
    "ubuntu-24.04": ("Linux", "X64", None),
    "windows-2022": ("Windows", "X64", ".exe"),
    "macos-15-intel": ("macOS", "X64", "x86_64.pkg"),
    "macos-15": ("macOS", "ARM64", "aarch64.pkg"),
}


def origin():
    env = os.environ
    platform = env["TRIAL_PLATFORM"]
    system, arch, _ = TARGETS[platform]
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if (
        env["GITHUB_EVENT_NAME"] != "push"
        or env["GITHUB_REF"] != "refs/heads/g17/integration"
        or env["GITHUB_REPOSITORY"] != publish.REPO
        or env["GITHUB_SHA"] != revision
        or env["RUNNER_ENVIRONMENT"] != "github-hosted"
        or (env["RUNNER_OS"], env["RUNNER_ARCH"]) != (system, arch)
    ):
        raise ValueError("Unexpected trial origin")
    return {
        "purpose": "disposable-desktop-only",
        "revision": revision,
        "run": env["GITHUB_RUN_ID"],
        "attempt": env["GITHUB_RUN_ATTEMPT"],
        "platform": platform,
        "version": build_profile.package_version(env["GITHUB_REF"]),
    }


def manifest(folder, identity):
    version = identity["version"]
    if version != os.environ["RELEASE_VERSION"]:
        raise ValueError("Unexpected trial version")
    suffix = TARGETS[identity["platform"]][2]
    names = publish.names(version, True)
    if suffix:
        names = [name for name in publish.names(version, False) if name.endswith(suffix)]
        if (folder / "REVISION").read_text().strip() != identity["revision"]:
            raise ValueError("Unexpected installer revision")
    packages = json.loads(publish.describe_files(folder, version, names))
    return json.dumps({**identity, "files": packages["files"]}, sort_keys=True).encode()


def main(action):
    identity = origin()
    key = Path(os.environ["RUNNER_TEMP"]) / "trial.key"
    if action == "generate":
        signer = Ed25519PrivateKey.generate()
        with key.open("xb") as stream:
            stream.write(signer.private_bytes_raw())
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print("pin=" + signer.public_key().public_bytes_raw().hex(), file=output)
        return
    folder = Path("dist")
    signature = folder / "TRIAL.sig"
    verifier = Ed25519PublicKey.from_public_bytes(bytes.fromhex(os.environ["TRIAL_PIN"]))
    if action == "sign":
        signer = Ed25519PrivateKey.from_private_bytes(key.read_bytes())
        key.unlink()
        with signature.open("xb") as stream:
            stream.write(signer.sign(manifest(folder, identity)))
    content = manifest(folder, identity)
    verifier.verify(signature.read_bytes(), content)
    print("Verified", content.decode())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["generate", "sign", "verify"])
    main(parser.parse_args().action)
