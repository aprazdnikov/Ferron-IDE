"""Local Ferron builds. Requires Python 3.11+."""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path

from release import publish

ROOT = Path(__file__).resolve().parents[1]
LOCAL = ROOT / "target/ferron-local"
CACHE = LOCAL / "cache"
SOURCE = CACHE / "src"
BUILD = CACHE / "build"
DIST = LOCAL / "dist"
VERSION = (ROOT / "ferron/release/VERSION").read_text().strip()
UPDATER = "ferron/release/updater/Cargo.toml"
EXE = ".exe" if os.name == "nt" else ""
BINARIES = ["ferron", "cli", "ferron-update"]
if sys.platform == "linux" and platform.machine() == "x86_64":
    BINARIES.append("remote-server")


def run(*args, cwd=ROOT, **kwargs):
    print("+", *args, flush=True)
    subprocess.run(args, cwd=cwd, check=True, **kwargs)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def snapshot():
    # Keep ignored files, credentials and build outputs outside the source archive.
    files = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT)
    paths = {Path(os.fsdecode(name)) for name in files.split(b"\0") if name}
    paths.update(
        [
            Path("ferron/build_gui.py"),
            Path("ferron/build.sh"),
            Path("ferron/build.py"),
            Path("ferron/test_build.py"),
        ]
    )
    others = subprocess.check_output(
        ["git", "ls-files", "--others", "--exclude-standard", "-z"], cwd=ROOT
    )
    excluded = [
        os.fsdecode(name)
        for name in others.split(b"\0")
        if name and Path(os.fsdecode(name)) not in paths
    ]
    if excluded:
        print(
            f"Excluded {len(excluded)} untracked files, including {excluded[:3]}. Use git add -N to include new sources.",
            file=sys.stderr,
        )
    hashes = {}
    CACHE.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=CACHE) as temporary:
        tree = Path(temporary) / "src"
        for relative in sorted(paths):
            original = ROOT / relative
            if not original.exists() and not original.is_symlink():
                continue
            if (
                not original.parent.resolve().is_relative_to(ROOT)
                or relative.parts[0] == "target"
                or relative.name == ".local-build.sh"
            ):
                raise ValueError(f"Unexpected tracked build input: {relative}")
            dest = tree / relative
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(original, dest, follow_symlinks=False)
            if dest.is_symlink():
                hashes[relative] = "link:" + os.readlink(dest)
            else:
                checksum = digest(dest)
                hashes[relative] = checksum + str(dest.stat().st_mode)
                previous = SOURCE / relative
                if SOURCE.exists():
                    if (
                        previous.is_file()
                        and not previous.is_symlink()
                        and digest(previous) == checksum
                    ):
                        timestamp = previous.stat().st_mtime_ns
                        os.utime(dest, ns=(timestamp, timestamp))
                    else:
                        os.utime(dest, None)
        if SOURCE.exists():
            # Cargo also tracks directories such as crates/proto/proto.
            for directory, _, _ in os.walk(tree):
                directory = Path(directory)
                previous = SOURCE / directory.relative_to(tree)
                if previous.is_dir() and sorted(os.listdir(previous)) == sorted(
                    os.listdir(directory)
                ):
                    shutil.copystat(previous, directory)
            shutil.rmtree(SOURCE)
        tree.rename(SOURCE)
    return hashes


def fingerprint(values):
    return hashlib.sha256(json.dumps(values, sort_keys=True).encode()).hexdigest()


def licenses(hashes):
    inputs = {
        path.as_posix(): value
        for path, value in hashes.items()
        if path.name in ("Cargo.toml", "Cargo.lock", "LICENSES", "rust-toolchain.toml")
        or path.name.startswith(("LICENSE", "NOTICE"))
        or path.as_posix().startswith(
            ("script/licenses/", "script/generate-licenses", ".cargo/")
        )
    }
    inputs["cargo-about"] = subprocess.check_output(
        ["cargo", "about", "--version"], cwd=SOURCE, text=True
    )
    key = fingerprint(inputs)
    folder = CACHE / "licenses"
    stamp = folder / "stamp"
    names = ["licenses.md", "updater-licenses.md"]

    def license_stamp():
        return fingerprint([key, *(digest(folder / name) for name in names)])

    if (
        not stamp.exists()
        or not all((folder / name).is_file() for name in names)
        or stamp.read_text() != license_stamp()
    ):
        folder.mkdir(exist_ok=True)
        stamp.unlink(missing_ok=True)
        run(
            "bash",
            "script/generate-licenses",
            (folder / names[0]).as_posix(),
            cwd=SOURCE,
        )
        with (folder / names[1]).open("wb") as stream:
            run(
                "cargo",
                "about",
                "generate",
                "--fail",
                "-m",
                UPDATER,
                "-c",
                "script/licenses/zed-licenses.toml",
                "script/licenses/template.md.hbs",
                cwd=SOURCE,
                stdout=stream,
            )
        for name in names:
            if "### All license texts:" not in (folder / name).read_text(
                encoding="utf-8"
            ):
                raise ValueError(f"Incomplete license list: {name}")
        stamp.write_text(license_stamp())
    else:
        print("License cache hit")
    for name in names:
        shutil.copy2(folder / name, SOURCE / "assets" / name)


EDITOR_PROFILES = ("compact", "mixed", "thin")


def compact_editor(profile="compact"):
    if profile not in EDITOR_PROFILES:
        raise ValueError(f"Unknown editor profile: {profile}")
    target = ROOT / f"target/ferron-{profile}"
    if target.is_symlink():
        raise ValueError("Unexpected symlink in editor build directory")
    env = dict(
        os.environ,
        CARGO_TARGET_DIR=str(target),
        CARGO_PROFILE_RELEASE_DEBUG="0",
        CARGO_PROFILE_RELEASE_LTO="thin" if profile == "thin" else "off",
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS="16",
        CARGO_PROFILE_RELEASE_OPT_LEVEL="s",
    )
    overrides = []
    if profile in ("mixed", "thin"):
        for package in ("editor", "search", "gpui"):
            overrides.extend(
                ["--config", f"profile.release.package.{package}.opt-level=2"]
            )
    # Only strip the final executable, keeping dependencies reusable across relinks.
    run(
        "cargo",
        "rustc",
        "--locked",
        "--release",
        "-p",
        "zed",
        "--bin",
        "ferron",
        *overrides,
        "--",
        "-C",
        "strip=symbols",
        env=env,
    )
    return target / "release" / ("ferron" + EXE)


def compile_binaries(release):
    cwd = SOURCE if release else ROOT
    flags = ["--release"] if release else []
    run(
        "cargo",
        "build",
        "--locked",
        *flags,
        "-p",
        "zed",
        "-p",
        "cli",
        "--bin",
        "ferron",
        "--bin",
        "cli",
        *(
            ["-p", "remote_server", "--bin", "remote-server"]
            if release and "remote-server" in BINARIES
            else []
        ),
        cwd=cwd,
    )
    run("cargo", "build", "--locked", *flags, "--manifest-path", UPDATER, cwd=cwd)


def release():
    hashes = snapshot()
    os.environ.update(
        CARGO_TARGET_DIR=str(BUILD),
        GIT_CEILING_DIRECTORIES=str(SOURCE),
        CARGO_PROFILE_RELEASE_DEBUG="0",
        CARGO_PROFILE_RELEASE_LTO="off",
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS="256",
        RELEASE_CHANNEL="stable",
    )
    os.environ.setdefault("CARGO_PROFILE_RELEASE_OPT_LEVEL", "2")
    for name in ("ZED_RELEASE_CHANNEL", "ZED_COMMIT_SHA"):
        os.environ.pop(name, None)
    if (SOURCE / "crates/zed/RELEASE_CHANNEL").read_text().strip() != "stable":
        raise ValueError("Expected stable core")
    os.environ.pop("ALLOW_MISSING_LICENSES", None)
    licenses(hashes)
    # Zed and CLI track the reflog even in a source export. A missing input
    # makes Cargo relink both binaries every time. Never ship this placeholder.
    reflog = SOURCE / ".git/logs/HEAD"
    reflog.parent.mkdir(parents=True)
    try:
        reflog.touch()
        os.utime(reflog, (1, 1))
        compile_binaries(True)
    finally:
        shutil.rmtree(SOURCE / ".git")
    return hashes


def packages():
    if sys.platform == "linux" and platform.machine() == "x86_64":
        return publish.names(VERSION, True)
    source = f"ferron-{VERSION}-source.tar.gz"
    if sys.platform == "darwin":
        arch = {"arm64": "aarch64", "x86_64": "x86_64"}[platform.machine()]
        return [source, f"Ferron-{VERSION}-macos-{arch}.pkg"]
    if sys.platform == "win32" and platform.machine().lower() in ("amd64", "x86_64"):
        return [source, f"Ferron-{VERSION}-windows-x86_64.exe"]
    raise ValueError(f"Unsupported packaging host: {sys.platform} {platform.machine()}")


def build_package(destination):
    binaries = BUILD / "release"
    if sys.platform == "linux":
        os.environ.setdefault("APPIMAGE_RUNTIME", str(CACHE / "appimage-runtime"))
        run(
            "bash",
            "ferron/release/linux.sh",
            VERSION,
            destination.parent,
            BUILD,
            cwd=SOURCE,
        )
        (destination.parent / f"ferron-{VERSION}-linux-x86_64").rename(destination)
    else:
        if sys.platform == "darwin":
            run(
                sys.executable,
                "ferron/release/macos.py",
                VERSION,
                binaries,
                destination,
                cwd=SOURCE,
            )
        else:
            run(
                "pwsh",
                "-NoProfile",
                "-File",
                "ferron/release/windows.ps1",
                "-BuildDirectory",
                binaries,
                "-OutputDirectory",
                destination,
                cwd=SOURCE,
            )
        shutil.make_archive(
            str(destination / f"ferron-{VERSION}-source"), "gztar", SOURCE
        )


def verify(folder, sign=False):
    data = publish.describe_files(folder, VERSION, packages())
    if data != (folder / "local-manifest.json").read_bytes():
        raise ValueError("Package checksum mismatch. Rebuild with package --force.")
    if sys.platform == "linux":
        run("sha256sum", "--check", "--quiet", "SHA256SUMS", cwd=folder)
    if sign:
        publish.sign(
            folder, data, Path(os.getenv("FERRON_UPDATE_KEY", publish.KEY)).expanduser()
        )
    message = folder / publish.MESSAGE
    signature = folder / publish.SIGNATURE
    if message.exists() or signature.exists():
        publish.verify(message, signature)
        if message.read_bytes() != data:
            raise ValueError("Signed release differs from local packages")
        print("Verified Ed25519 signature and package checksums")
    else:
        print("Verified checksums only (unsigned update manifest)")


def check_candidate(revision):
    head = subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True
    ).strip()
    if revision != head:
        raise ValueError(f"Candidate revision must match the full HEAD commit {head}")
    if subprocess.check_output(
        ["git", "status", "--porcelain", "--untracked-files=normal"], cwd=ROOT
    ):
        raise ValueError("Candidate requires a clean working tree")
    with (ROOT / "crates/zed/Cargo.toml").open("rb") as manifest:
        editor = tomllib.load(manifest)["package"]["version"]
    if VERSION.split("-")[0] != editor:
        raise ValueError(f"Release {VERSION} differs from editor {editor}")
    packages()


def candidate(revision, force):
    check_candidate(revision)
    package(force)
    folder = current()
    verify(folder)
    check_candidate(revision)
    record = {
        "commit": revision,
        "version": VERSION,
        "platform": sys.platform,
        "machine": platform.machine(),
        "manifest_sha256": digest(folder / "local-manifest.json"),
        "inputs_sha256": (folder / "inputs.sha256").read_text().strip(),
    }
    receipt = folder / f"candidate-{revision}.json"
    with tempfile.TemporaryDirectory(dir=folder) as temporary:
        staged = Path(temporary) / receipt.name
        staged.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
        staged.replace(receipt)
    print("Candidate:", receipt)


def package(force):
    packages()
    hashes = release()
    inputs = {path.as_posix(): value for path, value in hashes.items()}
    for name in BINARIES:
        inputs[name] = digest(BUILD / "release" / (name + EXE))
    for name in ("licenses.md", "updater-licenses.md"):
        inputs[name] = digest(SOURCE / "assets" / name)
    for name in (
        "FERRON_SIGN_THUMBPRINT",
        "APPLE_APPLICATION_IDENTITY",
        "APPLE_INSTALLER_IDENTITY",
        "APPLE_NOTARY_PROFILE",
        "SOURCE_DATE_EPOCH",
        "CARGO_PROFILE_RELEASE_OPT_LEVEL",
    ):
        inputs[name] = os.getenv(name)
    if os.getenv("LK_CUSTOM_WEBRTC"):
        inputs["webrtc"] = digest(Path(os.environ["LK_CUSTOM_WEBRTC"]) / "LICENSE.md")
    identity = fingerprint(inputs)
    DIST.mkdir(parents=True, exist_ok=True)
    pointer = DIST / f"{VERSION}-{sys.platform}-{platform.machine()}.txt"
    if pointer.exists() and not force:
        existing = current()
        if (existing / "inputs.sha256").read_text() == identity:
            verify(existing)
            print("Package cache hit:", existing)
            return
    with tempfile.TemporaryDirectory(dir=DIST) as temporary:
        destination = Path(temporary) / "dist"
        build_package(destination)
        (destination / "inputs.sha256").write_text(identity)
        (destination / "local-manifest.json").write_bytes(
            publish.describe_files(destination, VERSION, packages())
        )
        verify(destination)
        output = DIST / f"{VERSION}-{identity[:12]}-{time.time_ns()}"
        destination.rename(output)
        staged = Path(temporary) / "latest"
        staged.write_text(output.name)
        staged.replace(pointer)
    print("Packages:", output)


def current():
    pointer = DIST / f"{VERSION}-{sys.platform}-{platform.machine()}.txt"
    if not pointer.exists():
        raise ValueError("No packages for this version. Run package first.")
    folder = DIST / pointer.read_text().strip()
    if folder.resolve().parent != DIST.resolve() or folder.is_symlink():
        raise ValueError("Invalid local package path")
    return folder


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "command",
        nargs="?",
        default="compact",
        choices=[
            "gui",
            "dev",
            *EDITOR_PROFILES,
            "release",
            "package",
            "candidate",
            "verify",
            "sign",
            "clean",
        ],
    )
    parser.add_argument(
        "--force", action="store_true", help="Package again, keeping previous outputs"
    )
    parser.add_argument("--revision", help="Full Git commit for FER-33")
    args = parser.parse_args()
    if (args.revision is not None) != (args.command == "candidate"):
        parser.error("--revision is required exclusively for candidate")
    if args.force and args.command not in ("package", "candidate"):
        parser.error("--force requires package or candidate")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*", VERSION):
        parser.error("Invalid ferron/release/VERSION")
    if args.command == "gui":
        try:
            import build_gui
        except ImportError as error:
            parser.error(
                f"{error}. Install Python with Tk support (python3-tk on Ubuntu)."
            )
        build_gui.main(ROOT, VERSION, DIST)
        return
    os.environ["RELEASE_VERSION"] = VERSION
    if any(path.is_symlink() for path in (LOCAL, CACHE, DIST, SOURCE, BUILD)):
        parser.error("Unexpected symlink in local build directories")
    LOCAL.mkdir(parents=True, exist_ok=True)
    with (LOCAL / "build.lock").open("a+b") as lock:
        if os.name == "nt":
            import msvcrt

            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.command == "dev":
            os.environ["CARGO_TARGET_DIR"] = str(ROOT / "target")
            os.environ.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
            compile_binaries(False)
            print("Editor:", ROOT / "target/debug" / ("ferron" + EXE))
        elif args.command in EDITOR_PROFILES:
            editor = compact_editor(args.command)
            print(f"Editor: {editor} ({editor.stat().st_size / 2**20:.1f} MiB)")
        elif args.command == "release":
            release()
            print("Binaries:", BUILD / "release")
        elif args.command == "candidate":
            candidate(args.revision, args.force)
        elif args.command == "package":
            package(args.force)
        elif args.command == "clean":
            if CACHE.exists():
                shutil.rmtree(CACHE)
            print(
                "Removed local release cache. Packages and shared Cargo data retained."
            )
        else:
            folder = current()
            verify(folder, sign=args.command == "sign")
            print("Packages:", folder)


if __name__ == "__main__":
    start = time.monotonic()
    try:
        main()
    except BlockingIOError:
        sys.exit("Ferron: another local build is running")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"Ferron: {error}")
    print(f"Finished in {time.monotonic() - start:.1f}s")
