"""Stage an independent Ferron app and build a native macOS installer."""

import os
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
IDENTIFIER = "io.github.aprazdnikov.Ferron"


def run(*command):
    subprocess.run(command, check=True)


def stage(root, binaries, version):
    app = root / "Ferron.app"
    contents = app / "Contents"
    resources = contents / "Resources"
    executables = contents / "MacOS"
    resources.mkdir(parents=True)
    executables.mkdir()
    for executable in ("ferron", "cli", "ferron-update"):
        shutil.copy2(binaries / executable, executables / executable)
    run(
        sys.executable,
        ROOT / "ferron/release/notices.py",
        binaries,
        resources / "NOTICE.md",
    )
    templates = ROOT / "crates/zed/resources"
    for path in (
        templates / "Document.icns",
        ROOT / "LICENSE-GPL",
        ROOT / "LICENSE-APACHE",
        ROOT / "assets/licenses.md",
        ROOT / "assets/updater-licenses.md",
    ):
        shutil.copy2(path, resources)
    info = {
        "CFBundleIdentifier": IDENTIFIER,
        "CFBundleName": "Ferron",
        "CFBundleDisplayName": "Ferron IDE",
        "CFBundlePackageType": "APPL",
        "CFBundleExecutable": "ferron",
        "CFBundleIconFile": "Ferron.icns",
        "CFBundleShortVersionString": version.split("-")[0],
        "CFBundleVersion": version.replace("-", "."),
        "NSHighResolutionCapable": True,
        "LSMinimumSystemVersion": "12.0",
        "CFBundleURLTypes": [
            {"CFBundleURLName": IDENTIFIER, "CFBundleURLSchemes": ["ferron"]}
        ],
    }
    for template in ("Permissions", "DocumentTypes"):
        content = (
            (templates / f"info/{template}.plist").read_text().replace("Zed", "Ferron")
        )
        info.update(
            plistlib.loads(
                f'<plist version="1.0"><dict>{content}</dict></plist>'.encode()
            )
        )
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    return app


def package(version, binaries, destination):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*", version):
        raise ValueError("Invalid package version")
    arch = {"arm64": "aarch64", "x86_64": "x86_64"}[platform.machine()]
    output = destination / f"Ferron-{version}-macos-{arch}.pkg"
    application = os.getenv("APPLE_APPLICATION_IDENTITY")
    installer = os.getenv("APPLE_INSTALLER_IDENTITY")
    profile = os.getenv("APPLE_NOTARY_PROFILE")
    if any([application, installer, profile]) and not all(
        [application, installer, profile]
    ):
        raise ValueError("Both Developer ID identities and notary profile required")
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary) / "payload"
        app = stage(root, binaries, version)
        icons = Path(temporary) / "Ferron.iconset"
        icons.mkdir()
        for size in (16, 32, 128, 256, 512):
            for scale, suffix in [(1, ""), (2, "@2x")]:
                run(
                    "sips",
                    "-Z",
                    str(size * scale),
                    ROOT / "ferron/ferron.png",
                    "--out",
                    icons / f"icon_{size}x{size}{suffix}.png",
                )
        run(
            "iconutil",
            "-c",
            "icns",
            icons,
            "-o",
            app / "Contents/Resources/Ferron.icns",
        )
        flags = ["--force", "--sign", application or "-"]
        if application:
            flags.extend(["--timestamp", "--options", "runtime"])
        for executable in ("cli", "ferron-update"):
            run("codesign", *flags, app / "Contents/MacOS" / executable)
        run(
            "codesign",
            *flags,
            "--entitlements",
            ROOT / "crates/zed/resources/zed.entitlements",
            app,
        )
        run("codesign", "--verify", "--strict", "--deep", app)
        run(app / "Contents/MacOS/cli", "--version")
        component = Path(temporary) / "component.plist"
        run("pkgbuild", "--analyze", "--root", root, component)
        bundles = plistlib.loads(component.read_bytes())
        for bundle in bundles:
            bundle.update(BundleIsRelocatable=False, BundleOverwriteAction="upgrade")
        component.write_bytes(plistlib.dumps(bundles))
        destination.mkdir(parents=True, exist_ok=True)
        run(
            "pkgbuild",
            "--root",
            root,
            "--component-plist",
            component,
            "--identifier",
            IDENTIFIER,
            "--version",
            version.replace("-", "."),
            "--install-location",
            "/Applications",
            *(["--sign", installer] if installer else []),
            output,
        )
        if profile:
            run(
                "xcrun",
                "notarytool",
                "submit",
                output,
                "--keychain-profile",
                profile,
                "--wait",
            )
            run("xcrun", "stapler", "staple", output)
            run("spctl", "--assess", "--type", "install", output)


if __name__ == "__main__":
    package(sys.argv[1], Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve())
