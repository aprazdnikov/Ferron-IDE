"""Run via f5-desktop.sh with -v "$HUB_BIN:/opt/Hub test/agent-hub:ro"."""

import json
import os
import shutil
import subprocess
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo

project = Path("/tmp/Проект A")
worktree = project / ".agent-hub-worktrees/1"
hub = "/opt/Hub test/agent-hub"


def capture(name):
    time.sleep(0.7)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def git(*args):
    return subprocess.check_output(["git", "-C", project, *args])


def prepare():
    os.environ.update(
        XDG_CONFIG_HOME="/tmp/config",
        XDG_DATA_HOME="/tmp/data",
        XDG_RUNTIME_DIR="/tmp/runtime",
        LANG="C.UTF-8",
    )
    Path("/tmp/runtime").mkdir(mode=0o700)
    project.mkdir()
    git("init", "-b", "main")
    git(
        "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
        "commit", "--allow-empty", "-m", "Initial",
    )
    git("worktree", "add", "--detach", worktree)
    (worktree / "sentinel.txt").write_text("G01")

    # Hub clears Vulkan and library paths. Restore only the container test dependencies.
    launcher = Path("/tmp/Ferron test")
    launcher.write_text("""#!/bin/sh
echo $$ > /tmp/launcher.pid
printf '%s\\0' "$@" > /tmp/arguments
export ZED_ALLOW_EMULATED_GPU=1 LD_LIBRARY_PATH=/deps/lib/x86_64-linux-gnu
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json
exec /repo/target/debug/ferron "$@" >/tmp/ferron.log 2>&1
""")
    launcher.chmod(0o700)
    config = Path("/tmp/config/agent-hub")
    config.mkdir(parents=True)
    (config / "ferron.json").write_text(json.dumps(str(launcher)))
    data = Path("/tmp/data/agent-hub")
    data.mkdir(parents=True)
    task = dict(
        id=1, revision=1, project=str(project), backend="codex",
        title="G01", prompt="Test", runs=[], isolated=True,
    )
    book = dict(version=1, next_id=2, tasks=[task])
    (data / "topics.tasks.json").write_text(json.dumps(book))

    ferron = Path("/tmp/config/ferron")
    ferron.mkdir()
    settings = {
        "base_keymap": "VSCode",
        "ui_language": "en-US",
        "auto_update": False,
        "enable_language_server": False,
        "disable_ai": True,
    }
    (ferron / "settings.json").write_text(json.dumps(settings))


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.6)


def windows():
    pid = Path("/tmp/launcher.pid").read_text().strip()
    return xdo("search", "--onlyvisible", "--pid", pid, check=False)


def main():
    prepare()
    before = git("worktree", "list", "--porcelain")
    with subprocess.Popen([hub]) as desktop:
        try:
            wait_for(
                lambda: xdo("search", "--onlyvisible", "--name", "agent-hub", check=False),
                "Agent Hub",
            )
            capture("inbox")
            click(232, 78)  # Задачи
            click(452, 295)  # Параметры и контекст
            xdo("mousemove", "580", "468", "click", "--repeat", "18", "--delay", "40", "5")
            capture("worktree")
            click(831, 581)  # Открыть в Ferron
            arguments = Path("/tmp/arguments")
            wait_for(arguments.exists, "Ferron launcher")
            assert arguments.read_bytes() == os.fsencode(worktree) + b"\0"
            print("PASS Hub opened the registered task worktree with one argument")
            window = wait_for(windows, "Ferron window", timeout=10).splitlines()[0].decode()
            xdo("windowfocus", window)
            time.sleep(1)
            xdo("key", "ctrl+alt+shift+s")
            time.sleep(1)
            capture("ferron")
            title = xdo("getwindowname", window)
            assert title == worktree.name.encode(), title
            xdo("key", "ctrl+shift+w")
            wait_for(lambda: not windows(), "close Ferron")
            assert desktop.poll() is None
            assert git("worktree", "list", "--porcelain") == before
            assert (worktree / "sentinel.txt").read_text() == "G01"
            capture("closed")
            print("PASS closing Ferron preserved the Hub worktree")
        finally:
            desktop.terminate()
            log = Path("/tmp/ferron.log")
            if log.exists() and Path("/screens").is_dir():
                shutil.copyfile(log, "/screens/ferron.log")


run_desktop(main)
