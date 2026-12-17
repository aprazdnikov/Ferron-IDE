import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.8)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", Path("/screens") / name)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "Checkout"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    settings = dict(base_keymap="JetBrains", format_on_save="off", auto_update=False,
                    enable_language_server=False, ui_language="ru-RU",
                    theme=os.getenv("FER_THEME", "Ferron Studio Dark"),
                    session={"trust_all_worktrees": True})
    (config / "settings.json").write_text(json.dumps(settings))
    files = [project / name for name in ("main.txt", "prices.txt", "ignore.md")]
    original = "price12 price34\n"
    for path in files:
        path.write_text(original)
    with subprocess.Popen(["target/debug/ferron", project, files[0]],
                          env=dict(os.environ, HOME=str(home), SHELL="/bin/bash")) as process:
        try:
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "Checkout", check=False), "window")
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(2)
            xdo("key", "ctrl+shift+r")
            time.sleep(0.6)
            xdo("key", "alt+r")
            xdo("type", "price([0-9]+)")
            xdo("key", "Tab")
            xdo("type", "cost$1")
            capture("search")
            xdo("mousemove", "430", "100", "click", "1")
            time.sleep(0.3)
            xdo("type", "*.txt")
            capture("mask")
            xdo("mousemove", "1010", "100", "click", "1")
            capture("preview")
            xdo("key", "Escape")
            time.sleep(0.4)
            xdo("mousemove", "180", "298", "click", "1")
            xdo("key", "ctrl+s")
            time.sleep(0.4)
            assert all(path.read_text() == original for path in files)
            xdo("mousemove", "1010", "100", "click", "1")
            time.sleep(0.8)
            xdo("key", "Return")
            time.sleep(0.6)
            xdo("mousemove", "180", "298", "click", "1")
            xdo("key", "ctrl+s")
            capture("applied")
            print([path.read_text() for path in files])
            wait_for(lambda: all(path.read_text() == "cost12 cost34\n" for path in files[:2]), "both replacements")
            assert files[2].read_text() == original
            print("FER-54 passed", settings["theme"])
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
