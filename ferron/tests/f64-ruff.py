"""Run real Ruff Fix All in Ferron on two disposable Python files."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.55)


def capture(name):
    time.sleep(0.7)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    project.mkdir()
    settings = {
        "theme": "Ferron Studio Dark",
        "ui_language": "ru-RU",
        "base_keymap": "JetBrains",
        "auto_update": False,
        "format_on_save": "off",
        "project_panel": {"dock": "left"},
        "languages": {"Python": {"language_servers": ["ruff"]}},
        "lsp": {"ruff": {"binary": {"path": "/tools/ruff", "arguments": ["server"]}}},
        "session": {"trust_all_worktrees": True},
    }
    (config / "settings.json").write_text(json.dumps(settings))
    files = [project / name for name in ("extra.py", "pricing.py")]
    before = ["import os\nprint('цена')\n", "import sys\nprint('товар')\n"]
    after = [text.split("\n", 1)[1] for text in before]
    for path, text in zip(files, before):
        path.write_text(text)

    def contents():
        return [path.read_text() for path in files]

    with subprocess.Popen(
        ["target/debug/ferron", project, files[1]],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "storefront",
                                          check=False), "window").splitlines()[0].decode()
            xdo("windowfocus", window)
            time.sleep(2)
            xdo("key", "alt+6")
            capture("problems")
            click(805, 642)
            click(612, 672)
            time.sleep(1)
            capture("results")
            click(1280, 672)
            click(1280, 672)
            capture("preview")
            assert contents() == before
            if os.getenv("FER_PARTIAL"):
                click(299, 203)
                after[0] = before[0]
            if os.getenv("FER_STALE"):
                for index, path in enumerate(files):
                    stamp = path.stat()
                    before[index] = before[index].replace("print", "other")
                    path.write_text(before[index])
                    os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            xdo("key", "Return")
            capture("applied")
            xdo("key", "ctrl+s")
            if os.getenv("FER_STALE"):
                time.sleep(1)
                assert contents() == before, contents()
                print("Ruff external same-size edits preserved PASS")
                return
            wait_for(lambda: contents() == after, f"Ruff corrections {contents()}")
            if os.getenv("FER_PARTIAL"):
                click(442, 140)
            else:
                click(442, 188)
            xdo("key", "ctrl+z")
            capture("undo")
            xdo("key", "ctrl+s")
            wait_for(lambda: contents() == before, "group undo")
            print("Ruff two-file preview, apply and undo PASS")
        finally:
            process.terminate()
            process.wait(timeout=10)


run_desktop(main)
