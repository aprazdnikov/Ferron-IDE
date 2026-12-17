"""Run via ./ferron/tests/f5-desktop.sh ferron/tests/f8-run.py."""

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
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    source = project / "main.py"
    source.write_text(
        'import sys, pathlib\npathlib.Path("ran").write_text(sys.executable)\n'
    )
    debug = Path("/python-env").is_dir()
    env = project / ".venv/bin"
    if debug:
        shutil.copytree("/python-env", project / ".venv", symlinks=True)
        (project / ".zed").mkdir()
        settings = project / ".zed/settings.json"
        adapter = next(
            (project / ".venv").glob("lib/python*/site-packages/debugpy/adapter")
        )
        settings.write_text(
            json.dumps(
                {"dap": {"Debugpy": {"binary": str(adapter.relative_to(project))}}}
            )
        )
        (project / "test_example.py").write_text(
            'import sys, pathlib\ndef test_example():\n    pathlib.Path("tested").write_text(sys.executable)\n'
        )
    else:
        env.mkdir(parents=True)
        (env / "python").symlink_to("/usr/bin/python3")
        (project / ".venv/pyvenv.cfg").write_text(
            "home = /usr/bin\ninclude-system-site-packages = false\n"
        )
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
            click(1140, 17)
            if debug:
                click(1070, 198)
                click(360, 620)
                capture("dap-menu")
                click(360, 705)
                click(1068, 670)
                time.sleep(1)
                scenario = json.loads((project / ".zed/debug.json").read_text())[0]
                assert scenario["python"] == "$ZED_CUSTOM_PYTHON_ACTIVE_ZED_TOOLCHAIN"
                assert scenario["module"] == "pytest"
                click(1254, 17)
                interpreter = wait_for(
                    lambda: (
                        (project / "tested").exists()
                        and (project / "tested").read_text()
                    ),
                    "pytest via Debugpy",
                    timeout=25,
                )
                assert interpreter == str(env / "python"), interpreter
                capture("dap-result")
                print("Debugpy and pytest in the project interpreter PASS")
                return
            capture("menu")
            click(1070, 174)
            capture("editor")
            click(360, 620)
            capture("templates")
            click(360, 49)
            capture("draft")
            click(1068, 670)
            time.sleep(0.8)
            tasks = json.loads((project / ".zed/tasks.json").read_text())
            assert tasks[0]["command"] == "$ZED_CUSTOM_PYTHON_ACTIVE_ZED_TOOLCHAIN"
            assert str(home) not in json.dumps(tasks)
            assert not (project / "ran").exists()

            click(1220, 17)
            time.sleep(2)
            capture("result")
            interpreter = wait_for(
                lambda: (project / "ran").exists() and (project / "ran").read_text(),
                "active interpreter",
            )
            assert interpreter == str(env / "python"), interpreter
            click(1140, 17)
            click(1080, 294)
            capture("sdk")
            click(553, 170)
            time.sleep(0.8)
            (project / "ran").unlink()
            click(1220, 17)
            time.sleep(1)
            capture("system")
            interpreter = wait_for(
                lambda: (project / "ran").exists() and (project / "ran").read_text(),
                "system interpreter",
            )
            assert interpreter.startswith("/usr/bin/python"), interpreter
            click(500, 180)
            click(1140, 17)
            click(1070, 174)
            click(380, 596)
            xdo("type", "PYTHON")
            time.sleep(0.4)
            capture("filtered")
            xdo("key", "Escape")
            time.sleep(0.6)
            click(500, 180)
            print("Python template, .venv and system interpreter PASS")
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
