"""Run via f5-desktop.sh with -v "$HUB_BIN:/opt/Hub test/agent-hub:ro"."""

import json
import os
import shutil
import subprocess
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo

sharing = os.environ.get("G01_CASE") == "share"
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
    if sharing:
        probe = Path("/tmp/Hub probe")
        probe.write_text("""#!/bin/sh
if test "$1" = "--memory-mcp"; then
    tee -a /tmp/requests | "/opt/Hub test/agent-hub" "$@"
else
    exec "/opt/Hub test/agent-hub" "$@"
fi
""")
        probe.chmod(0o700)
        settings.update(disable_ai=False, session=dict(trust_all_worktrees=True),
                        agent_hub=dict(enabled=True, binary=str(probe), auto_start=True,
                                       memory_mode="read_only"))
        (ferron / "keymap.json").write_text(json.dumps([
            {"bindings": {"ctrl-alt-j": "agent_hub::OpenMemory"}}
        ]))
    (ferron / "settings.json").write_text(json.dumps(settings))


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.6)


def windows():
    pid = Path("/tmp/launcher.pid").read_text().strip()
    return xdo("search", "--onlyvisible", "--pid", pid, check=False)


def check_sharing(open_row):
    from runpy import run_path
    memory = run_path("ferron/tests/agent-hub-memory.py")["memory"]
    memory("memory_write", root=project, key="pricing", title="Decimal",
           body="All costs in decimal", kind="decision", sources=["pricing.py"],
           expected_revision=0)
    clone = Path("/tmp/clone")
    git("clone", project, clone)

    def hits(root):
        return memory("memory_search", root=root, query="Decimal")["hits"]

    def sharing_prompt():
        return xdo("search", "--onlyvisible", "--name", "Подключить", check=False)

    assert hits(project) and not hits(worktree)
    for answer in ["Escape", "Return"]:
        click(540, open_row + (44 if answer == "Escape" else 71))
        dialog = wait_for(sharing_prompt, "Hub sharing prompt").splitlines()[0].decode()
        capture("dialog-" + answer)
        xdo("windowfocus", dialog)
        xdo("key", answer)
        wait_for(lambda: not sharing_prompt(), "sharing prompt to close")
        if answer == "Escape":
            assert not Path("/tmp/arguments").exists() and not hits(worktree)
    wait_for(Path("/tmp/arguments").exists, "confirmed worktree launch")
    assert hits(worktree) and not hits(clone)


def check_panel():
    for answer in ["decline", "read"]:
        xdo("key", "ctrl+alt+j")
        capture("open")
        click(410, 260)
        capture("consent")
        assert not Path("/tmp/requests").exists()
        if answer == "decline":
            xdo("key", "Escape")
            capture("refused")
            assert not Path("/tmp/requests").exists()
    click(417, 260)
    capture("shared")
    click(375, 274)
    capture("pricing")
    requests = [json.loads(line) for line in Path("/tmp/requests").read_text().splitlines()]
    assert any(request.get("params", {}).get("name") == "memory_get" and
               request["params"]["arguments"]["key"] == "pricing" for request in requests), requests
    xdo("key", "Escape")
    print("PASS explicit sharing, refusal and independent clone")


def main():
    prepare()
    before = git("worktree", "list", "--porcelain")
    with subprocess.Popen([hub]) as desktop:
        try:
            desktop_windows = wait_for(
                lambda: xdo("search", "--onlyvisible", "--pid", str(desktop.pid), check=False),
                "Agent Hub",
            )
            window = desktop_windows.splitlines()[0].decode()
            title = xdo("getwindowname", window)
            open_row = 536 if title.lower() == b"agent-hub" else 499
            print("Desktop", title, "open row", open_row)
            capture("inbox")
            click(232, 78)  # Задачи
            click(452, 295)  # Параметры и контекст
            xdo("mousemove", "580", "468", "click", "--repeat", "18", "--delay", "40", "5")
            capture("worktree")
            if sharing:
                check_sharing(open_row)
            else:
                click(831, open_row)  # Открыть в Ferron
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
            if sharing:
                check_panel()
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
