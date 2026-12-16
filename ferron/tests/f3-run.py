"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f3-run.py."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.8)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.4)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "project_panel": {"dock": "left"},
                "theme": "Ferron Studio Dark",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    settings = project / ".zed"
    settings.mkdir(parents=True)
    source = project / "main.rs"
    source.write_text('fn main() {\n    println!("Cart total = 526");\n}\n')
    (settings / "tasks.json").write_text(
        json.dumps(
            [
                {
                    "label": "Check prices",
                    "command": "echo 'Cart total = 526' && touch checked",
                },
                {"label": "Build storefront", "command": "touch built"},
            ]
        )
    )
    (settings / "debug.json").write_text(
        json.dumps(
            [
                {
                    "label": "Storefront (GDB)",
                    "adapter": "GDB",
                    "request": "launch",
                    "program": "/usr/bin/touch",
                    "args": [str(project / "debugged")],
                }
            ]
        )
    )

    def startup(restart):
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
                            "storefront",
                            check=False,
                        ),
                        "window",
                    )
                    .splitlines()[0]
                    .decode()
                )
                xdo("windowfocus", window)
                time.sleep(1.3)
                if restart:
                    capture("runrestored")
                    click(1220, 17)
                    wait_for(
                        lambda: (project / "reloaded").exists(),
                        "restored task with updated command",
                    )
                    (project / "reloaded").unlink()
                    (settings / "tasks.json").write_text(
                        json.dumps(
                            [{"label": "Another task", "command": "touch wrong"}]
                        )
                    )
                    time.sleep(1.5)
                    click(1220, 17)
                    capture("missing")
                    if (project / "reloaded").exists() or (project / "wrong").exists():
                        raise RuntimeError("Removed task executed")
                    click(1140, 17)
                    click(1070, 174)
                    time.sleep(0.6)
                    click(690, 176)
                    xdo("type", "draft")
                    new_content = json.dumps(
                        [{"label": "External edit", "command": "echo external"}]
                    )
                    (settings / "tasks.json").write_text(new_content)
                    click(1068, 670)
                    capture("conflict")
                    if (settings / "tasks.json").read_text() != new_content:
                        raise RuntimeError("Concurrent edit overwritten")
                    click(1015, 670)
                else:
                    click(1140, 17)
                    capture("dropdown")
                    click(1070, 198)
                    capture("edit-tasks.json")
                    click(366, 136)
                    capture("copy")
                    click(416, 136)
                    click(325, 136)
                    click(680, 176)
                    xdo("type", "New task")
                    click(680, 237)
                    xdo("type", "echo test")
                    click(390, 162)
                    capture("added")
                    click(680, 427)
                    xdo("type", "MODE=testing")
                    click(1068, 670)
                    capture("saved-run")
                    tasks = json.loads((settings / "tasks.json").read_text())
                    if [task["label"] for task in tasks] != [
                        "Check prices",
                        "Build storefront",
                        "New task",
                    ] or tasks[0].get("env") != {"MODE": "testing"}:
                        raise RuntimeError(f"Run form did not save: {tasks}")
                    click(1140, 17)
                    click(1070, 222)
                    time.sleep(0.6)
                    click(390, 212)
                    click(416, 136)
                    click(1068, 670)
                    time.sleep(0.8)
                    if len(json.loads((settings / "tasks.json").read_text())) != 2:
                        raise RuntimeError("Delete did not persist")
                    click(1140, 17)
                    click(1070, 221)
                    capture("edit-debug.json")
                    click(710, 332)
                    xdo("key", "ctrl+a")
                    xdo("type", str(project / "debugged-ui"))
                    click(710, 520)
                    xdo("type", "Build storefront")
                    capture("before-launch")
                    click(1068, 670)
                    capture("saved-debug")
                    if json.loads((settings / "debug.json").read_text())[0]["args"] != [
                        str(project / "debugged-ui")
                    ]:
                        raise RuntimeError("Debug form did not save")
                    click(1140, 17)
                    click(1070, 70)
                    capture("chosen")
                    click(1220, 17)
                    capture("executed")
                    wait_for(lambda: (project / "checked").exists(), "check prices")
                    if (project / "built").exists():
                        raise RuntimeError("Unexpected second task")
                    click(1140, 17)
                    capture("runselected")
                    click(1070, 139)
                    capture("debugselected")
                    click(1254, 17)
                    time.sleep(2)
                    capture("debugsession")
                    wait_for(lambda: (project / "debugged-ui").exists(), "GDB launch")
                    wait_for(lambda: (project / "built").exists(), "Before launch")
                    click(1140, 17)
                    click(1070, 70)
                    capture("before_restart")
                click(500, 180)
                time.sleep(0.5)
                quit_ferron()
                if process.wait(timeout=6):
                    raise RuntimeError("Ferron exit failed")
            except Exception:
                capture("runfailed")
                for path in (home / ".local/share/ferron/logs").glob("*.log"):
                    print(path.read_text(errors="replace")[-1400:])
                raise
            finally:
                if process.poll() is None:
                    process.terminate()

    startup(False)
    (settings / "tasks.json").write_text(
        json.dumps([{"label": "Check prices", "command": "touch reloaded"}])
    )
    startup(True)
    print("Editing, Run, GDB, configuration persistence, reload and removal PASS")


if __name__ == "__main__":
    run_desktop(main)
