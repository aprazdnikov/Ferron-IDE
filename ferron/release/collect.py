"""Combine verified installer archives from successful jobs for one revision."""

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import tempfile
import zipfile
from pathlib import Path

import build_profile
import publish


def api(path):
    return json.loads(
        subprocess.check_output(["gh", "api", f"repos/{publish.REPO}/actions/{path}"])
    )


def sha256(path):
    with path.open("rb") as stream:
        digest = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
        return digest.hexdigest()


def download(artifact, cache):
    digest = artifact["digest"]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest) or artifact["expired"]:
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


def extract(archive, revision, version, names, destination):
    with zipfile.ZipFile(archive) as package:
        members = package.namelist()
        if "TRIAL.sig" in members:
            raise ValueError("Disposable Desktop package")
        if len(set(members)) != len(members):
            raise ValueError("Duplicate archive members")
        if (
            package.read("REVISION").decode().strip() != revision
            or package.read("VERSION").decode().strip() != version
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


def artifacts(spec, revision, version):
    if not re.fullmatch(r"[1-9][0-9]*:[1-9][0-9]*", spec):
        raise ValueError("Expected RUN_ID:ATTEMPT")
    run_id, attempt = spec.split(":")
    path = f"runs/{run_id}"
    attempt_path = f"{path}/attempts/{attempt}"
    run = api(attempt_path)
    branches = {"ferron/f7-release", "ferron/fer33-native", f"v{version}"}
    if run["event"] == "workflow_dispatch":
        branches.update({"main", "g17/integration"})
    if (
        run["id"] != int(run_id)
        or run["run_attempt"] != int(attempt)
        or run["head_repository"]["full_name"] != publish.REPO
        or run["repository"]["full_name"] != publish.REPO
        or run["head_repository"]["id"] != run["repository"]["id"]
        or run["head_sha"] != revision
        or run["head_branch"] not in branches
        or run["event"] not in ("push", "workflow_dispatch")
        or run["path"] != ".github/workflows/ferron-release.yml"
    ):
        raise ValueError(f"Unexpected workflow or revision for {spec}")
    passed = {
        job["name"]: job
        for job in api(f"{attempt_path}/jobs?per_page=100")["jobs"]
        if job["conclusion"] == "success"
        and job["head_sha"] == revision
        and job["run_id"] == int(run_id)
        and job["run_attempt"] == int(attempt)
    }
    suffix = f"-attempt-{attempt}"
    seen = set()
    for artifact in api(f"{path}/artifacts?per_page=100")["artifacts"]:
        name = artifact["name"]
        if name.startswith("ferron-") and name.endswith(suffix):
            platform = name[7:-len(suffix)]
            job = passed.get(f"package ({platform})")
            if not job or artifact["expired"]:
                continue
            origin = artifact["workflow_run"]
            if (
                origin["id"] != run["id"]
                or origin["repository_id"] != run["repository"]["id"]
                or origin["head_repository_id"] != run["repository"]["id"]
                or origin["head_sha"] != revision
                or platform in seen
                or not job["started_at"] <= artifact["created_at"] <= job["completed_at"]
            ):
                raise ValueError(f"Unexpected artifact origin for {spec}: {name}")
            seen.add(platform)
            yield platform, artifact


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("runs", nargs="+")
    parser.add_argument(
        "--cache", type=Path, default=Path("target/ferron-local/artifacts")
    )
    parser.add_argument("--desktop", choices=["windows-2022", "macos-15-intel", "macos-15", "macos-26"])
    args = parser.parse_args()
    version = build_profile.package_version("")
    ref = "HEAD" if args.desktop else f"v{version}"
    revision = subprocess.check_output(
        ["git", "rev-parse", f"{ref}^{{commit}}"], text=True
    ).strip()
    names = publish.names(version, False)
    platforms = {
        "ubuntu-24.04": publish.names(version, True),
        "windows-2022": [name for name in names if name.endswith(".exe")],
        "macos-15-intel": [name for name in names if name.endswith("x86_64.pkg")],
        "macos-26": [name for name in names if name.endswith("aarch64.pkg")],
    }
    if args.desktop:
        platforms["macos-15"] = platforms["macos-26"]
        platforms = {args.desktop: platforms[args.desktop]}
    selected = {}
    for spec in args.runs:
        for platform, artifact in artifacts(spec, revision, version):
            if not args.desktop and platform == "macos-15":
                platform = "macos-26"
            if platform in platforms:
                selected[platform] = artifact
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
            extract(archive, revision, version, packages, output)
            print(f"Verified {platform} from {archive.name}")
        if not args.desktop:
            snapshot = publish.describe(output, version, False)
            (output / publish.RECEIPT).write_text(json.dumps({
                "runs": args.runs,
                "snapshot": json.loads(snapshot),
            }), encoding="utf-8")
        output.rename(args.destination)


if __name__ == "__main__":
    main()
