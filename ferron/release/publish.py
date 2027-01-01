"""Prepare and verify a release offline. Only prerelease contacts GitHub."""

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = "aprazdnikov/Ferron-IDE"
PUBLIC = HERE / "updater/public.der"
KEY = Path.home() / ".local/share/ferron-release/updates-ed25519.pem"
RECEIPT = "collected-release.json"
MESSAGE = "ferron-update.json"
SIGNATURE = "ferron-update.sig"


def names(version, linux_only):
    linux = f"ferron-{version}-linux-x86_64"
    packages = [
        f"{linux}.AppImage",
        f"{linux}.tar.gz",
        f"{linux}-source.tar.gz",
        f"ferron_{version}_amd64.deb",
    ]
    if not linux_only:
        packages += [
            f"Ferron-{version}-windows-x86_64.exe",
            f"Ferron-{version}-macos-x86_64.pkg",
            f"Ferron-{version}-macos-aarch64.pkg",
        ]
    return packages


def describe(folder, version, linux_only):
    return describe_files(folder, version, names(version, linux_only))


def describe_files(folder, version, packages):
    files = {}
    for name in packages:
        path = folder / name
        if (
            not path.is_file()
            or path.is_symlink()
            or not 0 < path.stat().st_size <= 2_000_000_000
        ):
            raise ValueError(f"Missing or invalid package: {name}")
        with path.open("rb") as stream:
            checksum = hashlib.file_digest(stream, "sha256").hexdigest()
        files[name] = {"size": path.stat().st_size, "sha256": checksum}
    return (
        json.dumps(
            {"schema": 1, "version": version, "files": files}, sort_keys=True, indent=2
        ).encode()
        + b"\n"
    )


def verify(message, signature):
    subprocess.run(
        [
            "openssl",
            "pkeyutl",
            "-verify",
            "-rawin",
            "-pubin",
            "-keyform",
            "DER",
            "-inkey",
            PUBLIC,
            "-in",
            message,
            "-sigfile",
            signature,
        ],
        check=True,
    )


def sign(folder, content, key):
    if key.resolve().is_relative_to(HERE.parents[1]):
        raise ValueError("Keep the private key outside the checkout")
    with tempfile.TemporaryDirectory(dir=folder) as temp:
        message = Path(temp) / MESSAGE
        signature = Path(temp) / SIGNATURE
        message.write_bytes(content)
        subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-sign",
                "-rawin",
                "-inkey",
                key,
                "-in",
                message,
                "-out",
                signature,
            ],
            check=True,
        )
        verify(message, signature)
        signature.replace(folder / SIGNATURE)
        message.replace(folder / MESSAGE)


def require_collection(folder, snapshot, version, draft):
    receipt = folder / RECEIPT
    if (
        (folder / "TRIAL.sig").exists()
        or receipt.is_symlink()
        or not receipt.is_file()
    ):
        raise ValueError("Expected unchanged release packages from collect.py")
    record = json.loads(receipt.read_bytes())
    if record["snapshot"] != json.loads(snapshot):
        raise ValueError("Package set changed after collection")
    if draft:
        runs = record["runs"]
        if not isinstance(runs, list) or not runs or not all(
            re.fullmatch(r"[1-9][0-9]*:[1-9][0-9]*", run) for run in runs
        ):
            raise ValueError("Invalid collection origin")
        # A local receipt alone cannot establish provenance for publication.
        with tempfile.TemporaryDirectory() as temporary:
            verified = Path(temporary) / "dist"
            subprocess.run(
                [sys.executable, HERE / "collect.py", verified, *runs], check=True
            )
            if describe(verified, version, False) != snapshot:
                raise ValueError("Packages differ from verified release artifacts")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["sign", "verify", "prerelease"])
    parser.add_argument("directory", type=Path)
    parser.add_argument("--key", type=Path, default=KEY)
    parser.add_argument(
        "--linux-only", action="store_true", help="Local acceptance only"
    )
    args = parser.parse_args()
    version = (HERE / "VERSION").read_text().strip()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*", version):
        parser.error("Invalid VERSION")
    folder = args.directory.resolve()
    snapshot = describe(folder, version, args.linux_only)
    if args.action in {"sign", "prerelease"} and not args.linux_only:
        require_collection(folder, snapshot, version, args.action == "prerelease")
    if args.action == "sign":
        sign(folder, snapshot, args.key)
        return
    verify(folder / MESSAGE, folder / SIGNATURE)
    if snapshot != (folder / MESSAGE).read_bytes():
        raise ValueError("Package set differs from signed manifest")
    if args.action == "prerelease":
        if args.linux_only:
            parser.error("Prerelease requires all platforms")
        import preview

        if version != "1.33.0-4":
            parser.error("Unexpected prerelease version")
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        preview.publish(
            REPO, f"v{version}", revision, "v1.33.0-2",
            f"Ferron IDE {version} — предварительный выпуск",
            (HERE.parent / f"RELEASE-NOTES-{version}.md").read_text(),
            [folder / name for name in [*names(version, False), MESSAGE, SIGNATURE]],
        )


if __name__ == "__main__":
    main()
