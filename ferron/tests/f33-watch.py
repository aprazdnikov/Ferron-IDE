import json
import os
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "watch-project"
    project.mkdir()
    file = project / "watch.txt"
    file.write_text("before")
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "ensure_final_newline_on_save": False,
                "autosave": "off",
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps([{"context": "Editor", "bindings": {"ctrl-9": "workspace::Save"}}])
    )
    with subprocess.Popen(
        ["target/debug/ferron", project, file],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", file.name, check=False
                    ),
                    "open file",
                    timeout=30,
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            time.sleep(2)
            file.write_text("external change")
            time.sleep(5)
            xdo("key", "ctrl+End")
            xdo("type", "x")
            xdo("key", "ctrl+9")
            wait_for(
                lambda: file.read_text().strip() == "external changex",
                "reload external edit and save",
            )
            quit_ferron()
            process.wait(timeout=10)
            print("External edit PASS")
        finally:
            if process.poll() is None:
                process.terminate()


run_desktop(main)
