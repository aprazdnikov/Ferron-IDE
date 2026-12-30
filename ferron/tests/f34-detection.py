"""Offline project detection in the disposable Ferron Linux desktop."""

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
        json.dumps([{"bindings": {"ctrl-alt-n": "ferron::ProjectStructure"}}])
    )
    fixture = {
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
    def git(*args):
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@localhost", *args],
                       cwd=project, check=True, env=dict(os.environ, HOME=str(home)))

    def cache():
        for path in home.rglob("db.sqlite"):
            with sqlite3.connect(path) as database:
                if database.execute("select 1 from sqlite_master where name='kv_store'").fetchone():
                    row = database.execute("select value from kv_store where key=?",
                                           (f"ferron.detection.v1:{project}",)).fetchone()
                    if row:
                        return json.loads(row[0])["modules"]
        return {}

    if os.getenv("FER_BRANCH"):
        git("init", "-b", "base")
        git("add", ".")
        git("commit", "-m", "base")
        git("switch", "-c", "upgrade")
        (project / "web/.nvmrc").write_text("24.1.0")
        package = project / "web/package.json"
        package.write_text(package.read_text().replace("pnpm@10.0.0", "yarn@4.1.0"))
        git("commit", "-am", "upgrade")
        git("switch", "base")

    with subprocess.Popen(
        ["target/debug/ferron", project, project / "api/server.go"],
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
            xdo("key", "ctrl+alt+n")
            time.sleep(1)
            click(350, 370)
            capture("map")
            click(800, 194)
            xdo("type", "pnpm")
            capture("filtered")
            assert process.poll() is None
            xdo("key", "Escape")
            time.sleep(0.5)
            if os.getenv("FER_BRANCH"):
                before = wait_for(cache, "initial profiles")
                xdo("key", "ctrl+alt+n")
                time.sleep(1)
                click(350, 370)
                git("switch", "upgrade")
                wait_for(lambda: "24.1.0" in json.dumps(cache().get("web")), "branch change")
                capture("upgrade")
                after = cache()
                assert "4.1.0" in json.dumps(after["web"])
                assert before["api"] == after["api"] and before["worker"] == after["worker"]
                git("switch", "base")
                wait_for(lambda: cache().get("web", [None, None])[1] == before["web"][1],
                         "restored profile")
                xdo("key", "Escape")
                print("Git branch refresh PASS")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
    if os.getenv("FER_BRANCH"):
        sdk = f"ferron.sdk.node:{project}/web"
        manual = str(home / "manual/bin/node")
        database = next(path for path in home.rglob("db.sqlite")
                        if sqlite3.connect(path).execute(
                            "SELECT 1 FROM kv_store WHERE key=?",
                            (f"ferron.detection.v1:{project}",)).fetchone())
        with sqlite3.connect(database) as db:
            db.execute("INSERT OR REPLACE INTO kv_store VALUES (?,?)", (sdk, manual))
        git("switch", "upgrade")
        with subprocess.Popen(
            ["target/debug/ferron", project, project / "api/server.go"],
            env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
        ) as process:
            try:
                window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "storefront",
                                              check=False), "reopened project").splitlines()[0]
                xdo("windowfocus", window.decode())
                time.sleep(2)
                xdo("key", "ctrl+alt+n")
                time.sleep(1)
                assert cache()["web"][1] == before["web"][1]
                click(350, 370)
                wait_for(lambda: cache()["web"][1] == after["web"][1], "reopened preview")
                capture("reopened")
                with sqlite3.connect(database) as db:
                    assert db.execute("SELECT value FROM kv_store WHERE key=?", (sdk,)).fetchone() == (manual,)
                xdo("key", "Escape")
                quit_ferron()
                assert process.wait(timeout=10) == 0
            finally:
                if process.poll() is None:
                    process.terminate()
        git("switch", "base")
        print("Reopen and manual SDK PASS")
    assert {
        str(path.relative_to(project)): path.read_text()
        for path in project.rglob("*")
        if path.is_file() and ".git" not in path.parts
    } == fixture
    print("Project files unchanged PASS")


run_desktop(main)
