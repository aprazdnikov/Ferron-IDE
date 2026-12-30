"""Install and exercise local packages only in the disposable test container."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from benchmark import until, xdo


def visible(title):
    windows = subprocess.run(
        [
            "xdotool",
            "search",
            "--onlyvisible",
            "--name",
            title,
        ],
        check=False,
        capture_output=True,
    ).stdout.splitlines()
    return windows and windows[0].decode()


def exercise(command, file):
    before = file.read_text()
    with subprocess.Popen([*command, file.parent, file]) as process:
        try:
            window = until(lambda: visible(file.name))
            xdo("windowfocus", window)
            time.sleep(1)
            xdo("key", "ctrl+Home")
            xdo("type", "ok")
            xdo("key", "ctrl+s")
            until(lambda: file.read_text() == "ok" + before)
            xdo("key", "ctrl+alt+q")
            assert process.wait(timeout=15) == 0
            print(command[0], "edit/save/quit PASS")
        finally:
            if process.poll() is None:
                print("File after edit", repr(file.read_text()))
                if Path("/shots").is_dir():
                    shutil.copyfile("/tmp/Xvfb_screen0", "/shots/failure")
                process.terminate()


def main():
    home = Path(tempfile.mkdtemp())
    os.environ.update(HOME=str(home), APPIMAGE_EXTRACT_AND_RUN="1")
    root = home / "system"
    database = root / "var/lib/dpkg"
    database.mkdir(parents=True)
    shutil.copyfile("/var/lib/dpkg/status", database / "status")
    (database / "info").mkdir()
    for listing in Path("/var/lib/dpkg/info").glob("*.list"):
        shutil.copyfile(listing, database / "info" / listing.name)
    dist = Path("/dist")
    subprocess.run(["sha256sum", "-c", "SHA256SUMS"], check=True, cwd=dist)
    (package,) = dist.glob("*.deb")
    (image,) = dist.glob("*.AppImage")
    (archive,) = dist.glob("*x86_64.tar.gz")
    project = home / "fixture"
    project.mkdir()
    file = project / "document.txt"
    file.write_text("test\n")
    zed_file = home / "baseline.txt"
    zed_file.write_text("Zed\n")
    sentinels = {}
    for app in ("zed", "ferron"):
        config = home / ".config" / app
        config.mkdir(parents=True)
        sentinels[config / "settings.json"] = json.dumps(
            {
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
                "disable_ai": True,
                "buffer_font_size": 16 if app == "zed" else 18,
            }
        )
        sentinels[config / "keymap.json"] = json.dumps(
            [{"bindings": {"ctrl-alt-q": "zed::Quit"}}]
        )
        data = home / ".local/share" / app
        data.mkdir(parents=True)
        sentinels[data / "keep.txt"] = app
    for path, content in sentinels.items():
        path.write_text(content)
    if sys.argv[1:] == ["--trial"]:
        subprocess.run(["dpkg-deb", "-x", package, root], check=True)
        exercise([root / "usr/bin/ferron", "--foreground"], file)
        subprocess.run(["tar", "-xzf", archive, "-C", home], check=True)
        exercise([home / "usr/bin/ferron", "--foreground"], file)
        exercise([image], file)
        return
    dpkg = ["dpkg", "--log=/tmp/install.log", f"--root={root}", "--force-not-root"]
    cli = root / "usr/bin/ferron"
    with subprocess.Popen(["/Zed", zed_file]) as zed:
        try:
            until(lambda: visible(zed_file.name))
            for current in [Path("/previous.deb"), package, Path("/previous.deb")]:
                subprocess.run([*dpkg, "-i", current], check=True)
                version = subprocess.check_output(
                    ["dpkg-deb", "-f", current, "Version"], text=True
                ).strip()
                assert version in subprocess.check_output([cli, "--version"], text=True)
                exercise([cli, "--foreground"], file)
                assert visible(zed_file.name) and zed.poll() is None
                assert all(
                    path.read_text() == value for path, value in sentinels.items()
                )
            subprocess.run([*dpkg, "-r", "ferron"], check=True)
            assert not cli.exists() and all(
                path.read_text() == value for path, value in sentinels.items()
            )
            assert (
                zed_file.read_text() == "Zed\n" and file.read_text() == "okokoktest\n"
            )
            print("Coexistence, upgrade, rollback and uninstall PASS")
        finally:
            zed.terminate()
    subprocess.run(["tar", "-xzf", archive, "-C", home], check=True)
    exercise([home / "usr/bin/ferron", "--foreground"], file)
    exercise([image], file)


if __name__ == "__main__":
    if not Path("/.dockerenv").exists():
        raise SystemExit("Run via verify.sh")
    os.environ["DISPLAY"] = ":9"
    with subprocess.Popen(
        [
            "Xvfb",
            ":9",
            "-noreset",
            "-screen",
            "0",
            "1400x960x24",
            "-fbdir",
            "/tmp",
            "-nolisten",
            "tcp",
        ]
    ) as display:
        try:
            time.sleep(0.6)
            main()
        finally:
            display.terminate()
