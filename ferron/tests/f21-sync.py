"""Offline Linux project sync acceptance. See F18 in ferron/UPSTREAM.md for mounts."""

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


def run_command(index):
    # The change preview shifts command rows vertically. Sample the left
    # padding of each button in the fixed 1400x960 Ferron Studio Dark fixture.
    pixels = Path("/tmp/Xvfb_screen0").read_bytes()[-960 * 5600 :]
    rows = []
    height = 0
    for y in range(270, 490):
        offset = y * 5600 + 994 * 4
        if pixels[offset : offset + 3] == bytes.fromhex("3b3533"):
            height += 1
        else:
            if 16 <= height <= 26:
                rows.append(y - height // 2)
            height = 0
    assert len(rows) > index, f"Missing command {index} in rows {rows}"
    click(1050, rows[index])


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
    (config / "keymap.json").write_text(
        json.dumps([{"bindings": {"ctrl-alt-n": "ferron::ReloadProject"}}])
    )
    manifest = project / "package.json"
    manifest.write_text(json.dumps({"name": "storefront", "version": "1.0.0",
                                    "scripts": {"postinstall": "touch unexpected"}}))
    lockfile = project / "package-lock.json"
    nested = project / "lib/package.json"
    nested.parent.mkdir()
    nested.write_text("{}")
    source = project / "main.py"
    source.write_text("# existing project\n")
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
            nested.write_text("{")
            time.sleep(1)
            capture("sync-notice")
            xdo("key", "ctrl+alt+n")
            time.sleep(1)
            capture("sync-error")
            click(539, 383)
            wait_for(lambda: b"package.json" in xdo("getwindowname", window), "manifest navigation")
            xdo("key", "ctrl+alt+n")
            time.sleep(0.7)
            nested.write_text('{"name":"library"}')
            time.sleep(1)
            capture("sync-change")
            assert not lockfile.exists()
            click(1030, 192)
            capture("sync-reloaded")
            run_command(0)
            wait_for(lockfile.exists, "npm lockfile")
            time.sleep(1)
            capture("sync-result")
            assert json.loads(lockfile.read_text())["name"] == "storefront"
            assert not (project / "unexpected").exists()
            assert process.poll() is None
            xdo("key", "Escape")
            time.sleep(0.5)
            (project / "pom.xml").write_text("<project><artifactId>demo</artifactId></project>")
            wrapper = project / "mvnw"
            wrapper.write_text('#!/bin/sh\nsleep 2\necho "$@" > completed\n')
            wrapper.chmod(0o755)
            time.sleep(0.6)
            assert not (project / "completed").exists()
            xdo("key", "ctrl+alt+n")
            time.sleep(0.7)
            capture("sync-commands")
            run_command(1)
            capture("sync-running")
            xdo("key", "Escape")
            time.sleep(0.4)
            capture("sync-background")
            wait_for((project / "completed").exists, "background command")
            assert (project / "completed").read_text().strip() == "-B dependency:resolve"
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
