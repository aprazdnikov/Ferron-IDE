"""Offline Linux project module acceptance. See F16 in ferron/UPSTREAM.md for mounts."""

import json
import os
import shutil
import sqlite3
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
    (config / "keymap.json").write_text(
        json.dumps(
            [
                {
                    "bindings": {
                        "ctrl-alt-n": "ferron::ProjectStructure",
                        "ctrl-alt-j": ["task::Spawn", {"task_name": "Check SDK"}],
                    }
                }
            ]
        )
    )
    for folder in ("app", "lib"):
        module = project / folder
        (module / "src").mkdir(parents=True)
        manifest = {"name": folder}
        if folder == "app":
            manifest["dependencies"] = {"lib": "*"}
        (module / "package.json").write_text(json.dumps(manifest))
    (project / "package.json").write_text('{"workspaces":["app","lib"]}')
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
            xdo("key", "ctrl+alt+n")
            time.sleep(1)
            assert process.poll() is None, "Ferron stopped opening Project Structure"
            capture("modules")
            click(552, 240)
            capture("selected")
            click(360, 178)
            capture("folders")
            click(1070, 268)
            capture("roles")
            click(938, 318)
            capture("assigned")
            click(925, 664)
            capture("applied")
            click(1098, 663)
            xdo("key", "ctrl+alt+n")
            time.sleep(0.7)
            click(552, 240)
            click(360, 178)
            capture("reopened")
            click(360, 244)
            capture("libraries")
            click(360, 276)
            capture("manifests")
            click(560, 188)
            capture("structure-packages")
            xdo("key", "Escape")
            time.sleep(0.5)
            xdo("key", "ctrl+alt+n")
            time.sleep(0.7)
            click(552, 240)
            click(360, 206)
            capture("structure-sdks")
            click(510, 221)
            time.sleep(1)
            capture("structure-manager")
            click(1068, 655)
            time.sleep(1)
            capture("module-sdk")
            xdo("key", "Escape")
            time.sleep(0.5)
            assert process.poll() is None
            quit_ferron()
            assert process.wait(timeout=10) == 0
            saved = []
            sdks = []
            for database in home.rglob("db.sqlite"):
                with sqlite3.connect(database) as connection:
                    if connection.execute(
                        "SELECT 1 FROM sqlite_master WHERE name='kv_store'"
                    ).fetchone():
                        sdks.extend(
                            connection.execute(
                                "SELECT key,value FROM kv_store WHERE key LIKE 'ferron.sdk.java:%'"
                            )
                        )
                        saved.extend(
                            connection.execute(
                                "SELECT value FROM kv_store WHERE key=?",
                                (f"ferron.structure.v1:{project}",),
                            )
                        )
            assert len(sdks) == 1 and sdks[0][0] == f"ferron.sdk.java:{project}/app", (
                sdks
            )
            assert Path(sdks[0][1]).is_file()
            assert [json.loads(value) for (value,) in saved] == [
                {"app/src": "Sources"}
            ], saved
            assert (
                project / "package.json"
            ).read_text() == '{"workspaces":["app","lib"]}'
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)

    (project / ".zed").mkdir(exist_ok=True)
    (project / ".zed/tasks.json").write_text(
        json.dumps(
            [
                {
                    "label": "Check SDK",
                    "command": "python3",
                    "args": ["check.py"],
                    "cwd": "$ZED_WORKTREE_ROOT",
                    "reveal": "never",
                }
            ]
        )
    )
    (project / "check.py").write_text(
        'import os,pathlib;pathlib.Path("sdk-result").write_text(os.environ.get("JAVA_HOME","none"))'
    )
    result = project / "sdk-result"
    for folder in ("app", "lib"):
        source = project / folder / "src/example.txt"
        source.write_text(folder)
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
                            "example.txt",
                            check=False,
                        ),
                        "restored module",
                    )
                    .splitlines()[0]
                    .decode()
                )
                xdo("windowfocus", window)
                time.sleep(2)
                xdo("key", "ctrl+alt+j")
                wait_for(lambda: result.exists() and result.read_text(), "SDK task")
                expected = (
                    str(Path(sdks[0][1]).parent.parent) if folder == "app" else "none"
                )
                assert result.read_text() == expected, (
                    folder,
                    result.read_text(),
                    expected,
                )
                result.unlink()
                print(folder, "SDK after restart PASS")
                quit_ferron()
                assert process.wait(timeout=10) == 0
            finally:
                if process.poll() is None:
                    process.terminate()


run_desktop(main)
