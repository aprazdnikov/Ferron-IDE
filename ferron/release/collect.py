"""Combine verified installer archives from successful jobs for one revision."""

import argparse
import hashlib
import json
import shutil
import subprocess
import tempfile
import zipfile
from pathlib import Path

import publish


def api(path):
    return json.loads(
        subprocess.check_output(["gh", "api", f"repos/{publish.REPO}/actions/{path}"])
    )


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def download(artifact, cache):
    digest = artifact["digest"]
    if not digest.startswith("sha256:") or artifact["expired"]:
        raise ValueError(f"Missing digest or expired artifact: {artifact['name']}")
    path = cache / f"{int(artifact['id'])}.zip"
    if path.exists() and "sha256:" + sha256(path) == digest:
        return path
    with tempfile.TemporaryDirectory(dir=cache) as temp:
        archive = Path(temp) / "download.zip"
        with archive.open("wb") as stream:
            subprocess.run(
                [
                    "gh",
                    "api",
                    f"repos/{publish.REPO}/actions/artifacts/{artifact['id']}/zip",
                ],
                stdout=stream,
                check=True,
            )
        if "sha256:" + sha256(archive) != digest:
            raise ValueError(f"Archive digest mismatch: {path.name}")
        archive.replace(path)
    return path


def extract(archive, revision, names, destination):
    with zipfile.ZipFile(archive) as package:
        members = package.namelist()
        if len(set(members)) != len(members):
            raise ValueError("Duplicate archive members")
        if (
            "REVISION" in members
            and package.read("REVISION").decode().strip() != revision
        ):
            raise ValueError("Installer built from another revision")
        checksums = {}
        for line in package.read("SHA256SUMS").decode().splitlines():
            digest, name = line.split(maxsplit=1)
            checksums[name.removeprefix("*").removeprefix("./")] = digest
        for name in names:
            if not 0 < package.getinfo(name).file_size <= 2_000_000_000:
                raise ValueError(f"Invalid size: {name}")
            output = destination / name
            with package.open(name) as source, output.open("xb") as target:
                shutil.copyfileobj(source, target)
            if sha256(output) != checksums[name]:
                raise ValueError(f"Package checksum mismatch: {name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("runs", type=int, nargs="+")
    parser.add_argument(
        "--cache", type=Path, default=Path("target/ferron-local/artifacts")
    )
    args = parser.parse_args()
    version = (publish.HERE / "VERSION").read_text().strip()
    revision = subprocess.check_output(
        ["git", "rev-parse", f"v{version}^{{commit}}"], text=True
    ).strip()
    names = publish.names(version, False)
    platforms = {
        "ubuntu-24.04": publish.names(version, True),
        "windows-2022": [name for name in names if name.endswith(".exe")],
        "macos-15-intel": [name for name in names if name.endswith("x86_64.pkg")],
        "macos-26": [name for name in names if name.endswith("aarch64.pkg")],
    }
    selected = {}
    for run_id in args.runs:
        path = f"runs/{run_id}"
        run = api(path)
        if (
            run["head_repository"]["full_name"] != publish.REPO
            or run["head_sha"] != revision
            or run["event"] not in ("push", "workflow_dispatch")
            or run["path"] != ".github/workflows/ferron-release.yml"
        ):
            raise ValueError(f"Unexpected workflow or revision for {run_id}")
        passed = {
            job["name"]
            for job in api(f"{path}/jobs?filter=all&per_page=100")["jobs"]
            if job["conclusion"] == "success"
        }
        for artifact in api(f"{path}/artifacts?per_page=100")["artifacts"]:
            platform = artifact["name"].removeprefix("ferron-")
            target = "macos-26" if platform == "macos-15" else platform
            if (
                target in platforms
                and f"package ({platform})" in passed
                and not artifact["expired"]
            ):
                selected[target] = artifact
    missing = platforms.keys() - selected.keys()
    if missing:
        raise ValueError(f"Missing successful jobs: {sorted(missing)}")
    args.cache.mkdir(parents=True, exist_ok=True)
    args.destination.parent.mkdir(parents=True, exist_ok=True)
    if args.destination.exists():
        raise FileExistsError(args.destination)
    with tempfile.TemporaryDirectory(dir=args.destination.parent) as temp:
        output = Path(temp) / "dist"
        output.mkdir()
        for platform, packages in platforms.items():
            archive = download(selected[platform], args.cache)
            extract(archive, revision, packages, output)
            print(f"Verified {platform} from {archive.name}")
        publish.describe(output, version, False)
        output.rename(args.destination)


if __name__ == "__main__":
    main()
