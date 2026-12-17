"""Offline project setup in the disposable Ferron Linux desktop."""

import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.6)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.5)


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
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps([{"bindings": {"ctrl-alt-n": "ferron::SetupProject"}}])
    )
    fixture = {
        "core/Cargo.toml": "[package]\nname='core'\nversion='1.0.0'",
        "core/src/lib.rs": "pub fn example() {}",
        "core/tests/test.rs": "",
        "api/go.mod": "module example.com/api\ngo 1.24\n",
        "api/server.go": "package main",
        "web/package.json": json.dumps(
            {
                "packageManager": "pnpm@10.0.0",
                "scripts": {"postinstall": "touch executed"},
            }
        ),
        "web/yarn.lock": "",
        "web/.nvmrc": "20",
        "web/.node-version": "22",
        "web/src/main.ts": "export const name = 'storefront';",
        "worker/pyproject.toml": "[project]\nrequires-python='>=3.12'",
        "worker/uv.lock": "",
    }
    for file, text in fixture.items():
        path = project / file
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def saved():
        values = {}
        for database in home.rglob("db.sqlite"):
            with sqlite3.connect(f"file:{database}?mode=ro", uri=True) as db:
                if db.execute(
                    "SELECT 1 FROM sqlite_master WHERE name='kv_store'"
                ).fetchone():
                    values.update(
                        db.execute(
                            "SELECT key,value FROM kv_store WHERE key LIKE 'ferron.setup.%' OR key LIKE 'ferron.sdk.%' OR key LIKE 'ferron.structure.%'"
                        )
                    )
        return values

    roles = f"ferron.structure.v1:{project}"
    sdk = f"ferron.sdk.rustc:{project}/core"
    journal = f"ferron.setup.v1:{project}"
    for restart in (False, True):
        with subprocess.Popen(
            ["target/debug/ferron", project, project / "api/server.go"],
            env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
        ) as process:
            try:
                window = (
                    wait_for(
                        lambda: xdo(
                            "search",
                            "--onlyvisible",
                            "--name",
                            "storefront",
                            check=False,
                        ),
                        "window",
                    )
                    .splitlines()[0]
                    .decode()
                )
                xdo("windowfocus", window)
                time.sleep(1.5)
                if not restart:
                    capture("toast")
                    click(970, 893)
                    capture("preview")
                    assert not saved(), saved()
                    click(502, 280)
                    click(502, 307)
                    click(1086, 666)
                    assert not saved(), saved()
                    xdo("key", "ctrl+alt+n")
                    time.sleep(1)
                    click(502, 280)
                    click(502, 307)
                    capture("selection")
                    click(1060, 612)
                    capture("applied")
                    values = saved()
                    assert set(values) == {roles, sdk, journal}, values
                    assert values[sdk] == "/rust/bin/rustc", values
                    assert json.loads(values[roles]) == {
                        "core/src": "Sources",
                        "web/src": "Sources",
                    }, values
                    print("Preview, cancellation and selective apply PASS", flush=True)
                else:
                    capture("restart")
                    assert journal in saved()
                    xdo("key", "ctrl+alt+n")
                    time.sleep(1)
                    click(1060, 612)
                    capture("undone")
                    assert not saved(), saved()
                    print("Undo after restart PASS", flush=True)
                xdo("key", "Escape")
                time.sleep(0.5)
                quit_ferron()
                assert process.wait(timeout=10) == 0
            finally:
                if process.poll() is None:
                    process.terminate()
    assert {
        str(path.relative_to(project)): path.read_text()
        for path in project.rglob("*")
        if path.is_file()
    } == fixture
    print("Project files unchanged PASS")


run_desktop(main)
