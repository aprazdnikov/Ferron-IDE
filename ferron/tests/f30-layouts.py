"""Verify editor focus and saved docks across launches in both UI languages."""

import json
import os
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def press(keys):
    xdo("key", keys)
    time.sleep(0.45)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "layout-project"
    project.mkdir()
    source = project / "notes.txt"
    source.write_text("test")
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    bindings = {
        "ctrl-alt-1": "ferron::SaveLayout",
        "ctrl-alt-2": "ferron::SaveRunLayout",
        "ctrl-alt-3": "ferron::RestoreLayout",
        "ctrl-alt-4": "ferron::RestoreRunLayout",
        "ctrl-alt-5": "ferron::ResetLayout",
        "ctrl-alt-b": "ferron::ToggleBuild",
    }
    (config / "keymap.json").write_text(json.dumps([{"bindings": bindings}]))
    for language in ("ru-RU", "en-US"):
        (config / "settings.json").write_text(
            json.dumps(
                {
                    "ui_language": language,
                    "base_keymap": "JetBrains",
                    "enable_language_server": False,
                    "auto_update": False,
                    "session": {"trust_all_worktrees": True},
                }
            )
        )
        with subprocess.Popen(
            ["target/debug/ferron", project, source],
            env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
        ) as process:
            try:
                window = (
                    wait_for(
                        lambda: xdo(
                            "search",
                            "--onlyvisible",
                            "--name",
                            "layout-project",
                            check=False,
                        ),
                        "window",
                    )
                    .splitlines()[0]
                    .decode()
                )
                xdo("windowfocus", window)
                time.sleep(2)
                if language == "ru-RU":
                    press("ctrl+alt+5")
                    press("ctrl+alt+1")
                    press("ctrl+alt+b")
                    press("ctrl+alt+2")
                press("ctrl+alt+5")
                press("ctrl+alt+4")
                xdo("type", "hidden")
                press("ctrl+alt+3")
                press("ctrl+End")
                xdo("type", language)
                press("ctrl+s")
                wait_for(
                    lambda language=language: language in source.read_text(),
                    "editor focus restored",
                )
                assert "hidden" not in source.read_text()
                quit_ferron()
                assert process.wait(timeout=10) == 0
            finally:
                if process.poll() is None:
                    process.terminate()
    layouts = {}
    for database in home.rglob("db.sqlite"):
        with sqlite3.connect(database) as connection:
            if connection.execute(
                "SELECT 1 FROM sqlite_master WHERE name='kv_store'"
            ).fetchone():
                layouts.update(
                    (key.split(":")[1], json.loads(value))
                    for key, value in connection.execute(
                        "SELECT key,value FROM kv_store WHERE key LIKE 'layout:%'"
                    )
                )
    assert layouts["Run"]["focus"] == "bottom", layouts
    assert layouts["Edit"]["focus"] is None, layouts
    assert layouts["Run"]["docks"] != layouts["Edit"]["docks"], layouts
    print("Layout restart and focus PASS")


run_desktop(main)
