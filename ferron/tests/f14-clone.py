"""Clone a temporary local repository through the Linux GTK folder picker."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def check():
    home = Path.home()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "auto_update": False,
                "enable_language_server": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    (config / "keymap.json").write_text('[{"bindings":{"ctrl-alt-n":"git::Clone"}}]')
    source = home / "storefront"
    target = home / "projects"
    target.mkdir()
    source.mkdir()
    (source / "README.md").write_text("Ferron test")
    for args in (
        ["init"],
        ["add", "README.md"],
        [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "-m",
            "fixture",
        ],
    ):
        subprocess.run(["git", *args], cwd=source, check=True)
    with subprocess.Popen(["target/debug/ferron"]) as process:
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--pid", str(process.pid), check=False
                ),
                "window",
            ).splitlines()[0]
            xdo("windowfocus", window.decode())
            time.sleep(2)
            xdo("key", "ctrl+alt+n")
            time.sleep(0.6)
            xdo("type", source.as_uri())
            time.sleep(0.5)
            capture("url")
            xdo("key", "Return")
            time.sleep(2)
            capture("dialog")
            dialog = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "Open Folder", check=False
                ),
                "GTK",
            )
            xdo("windowfocus", dialog.splitlines()[0].decode())
            xdo("mousemove", "47", "57", "click", "1")
            time.sleep(1)
            capture("home")
            xdo("mousemove", "215", "85", "click", "1")
            time.sleep(0.5)
            capture("selected")
            xdo("mousemove", "965", "795", "click", "1")
            time.sleep(1)
            capture("destination")
            wait_for((target / "storefront/.git").is_dir, "clone")
            assert (target / "storefront/README.md").read_text() == "Ferron test"
            time.sleep(1)
            capture("opened")
            quit_ferron()
            assert process.wait(timeout=10) == 0
            print("Local Git clone PASS")
        finally:
            if process.poll() is None:
                process.terminate()


def main():
    home = Path(tempfile.mkdtemp())
    portal = home / ".config/xdg-desktop-portal"
    portal.mkdir(parents=True)
    (portal / "portals.conf").write_text("[preferred]\ndefault=gtk\n")
    subprocess.run(
        ["dbus-run-session", "--", sys.executable, __file__, "check"],
        env=dict(
            os.environ,
            HOME=str(home),
            XDG_RUNTIME_DIR=tempfile.mkdtemp(),
            XDG_CURRENT_DESKTOP="GTK",
            SHELL="/bin/bash",
        ),
        check=True,
    )


if sys.argv[1:] == ["check"]:
    check()
else:
    run_desktop(main)
