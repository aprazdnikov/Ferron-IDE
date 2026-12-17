"""Offline Linux project panel acceptance. See F12 in ferron/UPSTREAM.md for mounts."""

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
    project = home / "storefront"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "ui_language": "ru-RU",
                "theme": "Ferron Studio Dark",
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    source = project / "main.py"
    source.write_text("print('Ferron')\n")
    (project / "requirements.txt").write_text("httpx>=0.26\npydantic==2.10\n")
    package = project / "src/main/java/com/example"
    package.mkdir(parents=True)
    (package / "App.java").write_text("package com.example;\nclass App {}\n")
    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", "storefront", check=False
                    ),
                    "window",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            time.sleep(2)
            capture("tree")
            click(1346, 51)
            capture("deps")
            click(1346, 51)
            click(1159, 51)
            capture("views")
            click(1170, 124)
            capture("files")
            click(1159, 51)
            click(1170, 100)
            capture("packages")
            xdo("mousemove", "1180", "78", "click", "3")
            time.sleep(0.6)
            capture("context")
            xdo("mousemove", "1000", "141")
            time.sleep(0.7)
            capture("templates")
            click(1230, 192)
            time.sleep(0.5)
            capture("creating")
            xdo("type", "Product")
            xdo("key", "Return")
            wait_for((project / "Product.py").is_file, "Python class")
            time.sleep(1)
            capture("product")
            assert (project / "Product.py").read_text() == "class Product:\n    pass\n"
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
