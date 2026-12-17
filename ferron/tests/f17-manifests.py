"""Offline Linux package manager acceptance. See F14 in ferron/UPSTREAM.md for mounts."""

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
    manifest = project / "pom.xml"
    original = '<project xmlns="http://maven.apache.org/POM/4.0.0">\n  <!-- keep -->\n</project>\n'
    manifest.write_text(original)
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
            capture("dep-menu")
            click(1220, 79)
            time.sleep(1)
            capture("jvm-manager")
            click(440, 209)
            xdo("type", "org.example:demo")
            click(930, 210)
            xdo("type", "1.0")
            click(554, 248)
            time.sleep(1)
            capture("manifest-preview")
            assert manifest.read_text() == original
            click(1010, 645)
            wait_for(lambda: "<version>1.0</version>" in manifest.read_text(), "add")
            click(935, 210)
            xdo("key", "ctrl+a")
            xdo("type", "2.0")
            click(655, 248)
            click(1010, 645)
            wait_for(lambda: "<version>2.0</version>" in manifest.read_text(), "update")
            click(765, 248)
            external = manifest.read_text().replace("keep", "external edit")
            manifest.write_text(external)
            click(1010, 645)
            time.sleep(1)
            capture("manifest-conflict")
            assert manifest.read_text() == external
            click(765, 248)
            click(1010, 645)
            wait_for(lambda: "<dependency>" not in manifest.read_text(), "remove")
            assert "external edit" in manifest.read_text()
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
