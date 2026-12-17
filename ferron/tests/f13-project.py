"""Offline Linux project wizard acceptance. See F10 in ferron/UPSTREAM.md for mounts."""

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
                "theme": "Ferron Studio Dark",
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps([{"bindings": {"ctrl-alt-n": "ferron::NewProject"}}])
    )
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
            capture("wizard")
            click(550, 185)
            xdo("type", "storefront")
            click(1060, 670)
            capture("collision")
            assert source.is_file() and not (project / "README.md").exists()
            click(550, 185)
            xdo("key", "ctrl+a")
            xdo("type", "demo")
            click(503, 460)
            click(360, 670)
            capture("checked")
            click(1060, 670)
            root = home / "demo"
            wait_for((root / ".venv/bin/pip").is_file, "creation")
            assert (root / ".git/HEAD").exists()
            for name in ("tasks", "debug"):
                assert json.loads((root / f".zed/{name}.json").read_text())
            wait_for(
                lambda: xdo("search", "--onlyvisible", "--name", "demo", check=False),
                "new window",
            )
            time.sleep(1)
            capture("created")
            task = json.loads((root / ".zed/tasks.json").read_text())[0]
            output = subprocess.check_output(
                [root / task["command"], *task["args"]], cwd=root, text=True
            )
            assert output.strip() == "Hello, world!"
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
