"""Run via f5-desktop.sh with the verified package at /opt/hub:ro and writable /screens."""

import ast
import json
import os
import shutil
import subprocess
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def main():
    home = Path("/tmp/profile")
    home.mkdir(mode=0o700)
    root = home / "A/Заказ с пробелами"
    root.mkdir(parents=True)
    hub = "/opt/hub/agent-hub"
    fixture = Path("/opt/hub/scripts/ferron-working.py").read_text()
    # Read the literal only. The package driver launches a separate desktop.

    candidates = [
        node.value for node in ast.walk(ast.parse(fixture))
        if isinstance(node, ast.Constant) and isinstance(node.value, str)
        and node.value.startswith("#!/usr/bin/python3 -I") and "session/request_permission" in node.value
    ]
    script, = candidates
    cli = home / "qwen"
    cli.write_text(script.replace("price.txt", "unit.txt"))
    cli.chmod(0o700)
    shutil.copy2(cli, home / "opencode")
    os.environ.update(
        G06="1", ASK="1", HOME=str(home), PATH=f"{home}:{os.environ['PATH']}",
        XDG_DATA_HOME=str(home / "data"), XDG_CONFIG_HOME=str(home / "config"),
        XDG_CACHE_HOME=str(home / "cache"), XDG_RUNTIME_DIR=str(home),
        LANG="C.UTF-8", SHELL="/bin/bash", GIT_ALLOW_PROTOCOL="file",
    )
    language = os.environ["LANG_CASE"]
    russian = language == "ru-RU"
    config = home / "config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(json.dumps(dict(
        ui_language=language, theme="Ferron Studio Dark", disable_ai=False,
        auto_update=False, enable_language_server=False, session=dict(trust_all_worktrees=True),
        agent_hub=dict(enabled=True, binary=hub),
    )))
    (root / "quote.py").write_text("amount = 41\n")
    (root / "verify_total.py").write_text("from quote import amount\nassert amount == 42\n")
    (root / "unit.txt").write_text("41\n")
    (root / "label.txt").write_text("sum\n")
    book = home / "data/agent-hub/topics.tasks.json"

    def run_state(state):
        if not book.exists():
            return False
        tasks = json.loads(book.read_bytes())["tasks"]
        return len(tasks) == 1 and len(tasks[0]["runs"]) == 1 and tasks[0]["runs"][0]["state"] == state

    def click(x, y, delay=0.6):
        xdo("mousemove", str(x), str(y), "click", "1")
        time.sleep(delay)

    def capture(name):
        shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{name}.xwd")

    def grant(y, scroll=0):
        time.sleep(2)
        xdo("search", "--name", "Agent Hub", "windowraise")
        time.sleep(0.6)
        if scroll:
            xdo("mousemove", "210", "560", "click", "--repeat", str(scroll), "5")
            time.sleep(0.5)
        click(209, y)
        xdo("search", "--name", "quote.py", "windowraise", "windowfocus")
        time.sleep(3)

    subprocess.run([hub, "--start-service"], cwd=root, check=True)
    subprocess.Popen([hub])
    time.sleep(2)
    subprocess.Popen(["target/debug/ferron", root, root / "quote.py"])
    wait_for(lambda: xdo("search", "--name", "quote.py", check=False), "editor", timeout=40)
    time.sleep(4)
    xdo("key", "ctrl+alt+shift+j")
    time.sleep(3)
    click(1111, 162)
    grant(247)
    click(1111, 162)
    xdo("type", "Repair total")
    click(1100, 201)
    xdo("type", "Fix total without selection")
    click(1121, 320)
    grant(417)
    click(1075, 242)
    click(1105, 413 if russian else 390, 2.2)
    wait_for(book.exists, "created task")
    click(1105, 626 if russian else 601)
    click(1111, 326, 1.3)
    capture("card")
    click(1090, 440)
    grant(609, 4)
    xdo("key", "Return")
    time.sleep(2)
    capture("plan")
    assert not json.loads(book.read_bytes())["tasks"][0]["runs"]
    click(100, 651, 2.2)
    wait_for(lambda: run_state("running"), "active attempt")
    capture("tool")
    if russian:
        click(1082, 251)
        grant(609, 12)
        capture("loaded")
        assert run_state("running")
        click(100, 284)
    else:
        click(100, 420)
    wait_for(lambda: run_state("completed"), "single completed attempt")
    time.sleep(2)
    capture("done")
    task, = json.loads(book.read_bytes())["tasks"]
    run, = task["runs"]
    assert run["result"] == "START-done" and run["id"] == 1
    assert (root / "unit.txt").read_text().strip() == "42"
    assert len((home / "calls").read_text().splitlines()) == 1
    print("PASS", language, "one task, one attempt, one local CLI invocation")


run_desktop(main)
