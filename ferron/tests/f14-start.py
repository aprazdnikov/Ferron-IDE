"""Offline Linux start screen acceptance."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.5)


def capture(name):
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "theme": "Ferron Studio Dark",
                "ui_language": "ru-RU",
                "restore_on_startup": "launchpad",
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    for index in range(3):
        if index == 2:
            settings = json.loads((config / "settings.json").read_text())
            settings["restore_on_startup"] = "last_session"
            (config / "settings.json").write_text(json.dumps(settings))
        with subprocess.Popen(
            ["target/debug/ferron"],
            env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
        ) as process:
            try:
                window = wait_for(
                    lambda: xdo("search", "--onlyvisible", "--pid", str(process.pid), check=False),
                    "window",
                ).splitlines()[0].decode()
                xdo("windowfocus", window)
                time.sleep(2)
                capture(f"start{index}")
                if index == 0:
                    click(563, 160)
                    capture("start-wizard")
                    click(550, 185)
                    xdo("type", "sample")
                    click(1060, 670)
                    wait_for((home / "sample/.venv/bin/pip").is_file, "creation")
                elif index == 1:
                    click(565, 238)
                wait_for(
                    lambda: xdo("search", "--onlyvisible", "--name", "sample", check=False),
                    "opened project",
                )
                time.sleep(1)
                capture(f"opened{index}")
                quit_ferron()
                process.wait(timeout=10)
            finally:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=10)


run_desktop(main)
