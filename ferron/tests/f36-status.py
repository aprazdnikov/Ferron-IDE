"""Offline status bar acceptance with distinct module and project SDKs."""

import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.8)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "ui_language": "ru-RU",
                "theme": "Ferron Studio Dark",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    files = [
        project / name
        for name in ["app/src/main.ts", "lib/src/lib.ts", "hello.py", "notes.txt"]
    ]
    for file in files:
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text("")
    for folder in ["app", "lib"]:
        (project / folder / "package.json").write_text("{}")
    with subprocess.Popen(
        ["target/debug/ferron", project, *files],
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
            for database in home.rglob("db.sqlite"):
                with sqlite3.connect(database) as connection:
                    if connection.execute(
                        "SELECT 1 FROM sqlite_master WHERE name='kv_store'"
                    ).fetchone():
                        for folder in [project, project / "app"]:
                            executable = folder / "tools/node"
                            executable.parent.mkdir()
                            executable.symlink_to("/usr/bin/true")
                            connection.execute(
                                "INSERT INTO kv_store(key,value) VALUES (?,?)",
                                (f"ferron.sdk.node:{folder}", str(executable)),
                            )
                        break
            else:
                raise AssertionError("SDK database missing")

            def status():
                frame = Path("/tmp/Xvfb_screen0").read_bytes()
                return b"".join(
                    frame[-row * 1400 * 4 : -(row - 1) * 1400 * 4]
                    for row in range(2, 27)
                )

            bars = {}
            for number in [4, 1, 2, 3, 4, 1]:
                xdo("key", "ctrl+p")
                time.sleep(0.25)
                xdo("type", files[number - 1].name)
                time.sleep(0.4)
                xdo("key", "Return")
                capture(f"tab{number}")
                assert process.poll() is None
                title = xdo("getwindowname", window).decode()
                print(title)
                assert files[number - 1].name in title
                bars[number] = status()
            assert len(set(bars.values())) == 4
            xdo("mousemove", "1340", "943", "click", "1")
            capture("manager")
            xdo("mousemove", "490", "655", "click", "1")
            capture("reset")
            with sqlite3.connect(database) as connection:
                rows = connection.execute(
                    "SELECT key FROM kv_store WHERE key LIKE 'ferron.sdk.node:%'"
                ).fetchall()
                assert rows == [(f"ferron.sdk.node:{project}",)], rows
            xdo("key", "Escape")
            capture("inherited")
            assert status() == bars[2], (
                "expected inherited project SDK without switching files"
            )
            time.sleep(0.5)
            xdo("key", "ctrl+q")
            assert process.wait(timeout=10) == 0
            print("Switch tabs PASS")
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
