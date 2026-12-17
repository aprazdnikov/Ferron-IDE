"""Offline Linux project module links acceptance. See F17 in ferron/UPSTREAM.md for mounts."""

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
    (config / "keymap.json").write_text(
        json.dumps([{"bindings": {"ctrl-alt-n": "ferron::ProjectStructure"}}])
    )
    for folder in ("app", "lib", "web"):
        module = project / folder
        (module / "src").mkdir(parents=True)
        manifest = {"name": folder}
        if folder == "app":
            manifest["dependencies"] = {"lib": "*"}
        if folder == "web":
            manifest["dependencies"] = {"app": "*"}
        (module / "package.json").write_text(json.dumps(manifest))
    (project / "package.json").write_text('{"workspaces":["app","lib","web"]}')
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
            click(552, 244)
            click(360, 308)
            capture("graph")
            file = project / "app/package.json"
            original = file.read_text()
            click(1062, 294)
            capture("graph-preview")
            assert file.read_text() == original
            xdo("key", "Escape")
            time.sleep(0.4)
            assert file.read_text() == original
            click(1062, 294)
            file.write_text(original + "\n")
            click(1015, 665)
            capture("graph-stale")
            assert file.read_text() == original + "\n"
            xdo("key", "Escape")
            time.sleep(0.4)
            click(1062, 294)
            click(1015, 665)
            capture("graph-removed")
            assert "lib" not in json.loads(file.read_text()).get("dependencies", {})
            click(1062, 294)
            capture("graph-add")
            click(1015, 665)
            assert json.loads(file.read_text()) == json.loads(original)
            assert not (project / "package-lock.json").exists()
            xdo("key", "Escape")
            time.sleep(0.4)
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
