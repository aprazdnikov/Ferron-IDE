"""Run via f5-desktop.sh with the verified package at /opt/hub:ro and writable /screens."""

import ast
import json
import os
import shutil
import struct
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(timeout=10)


def main():
    with ExitStack() as processes:
        exercise(processes)


def exercise(processes):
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
    quota = os.environ.get("G06_CASE") == "quota"
    transfer = os.environ.get("G06_CASE") == "transfer"
    if quota:
        shutil.copyfile("/opt/hub/scripts/ferron-codex.py", home / "codex")
        (home / "codex").chmod(0o700)
        (home / "codex-turns").touch()
    else:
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
    (config / "keymap.json").write_text(json.dumps([dict(bindings={"ctrl-alt-q": "zed::Quit"})]))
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

    def allow_once(frame, delay):
        # The localized plan wraps differently. Locate the paired allow/reject glyphs
        # only in the isolated dark-theme chat, then click the upper action.
        raw = Path(f"/screens/{frame}.xwd").read_bytes()
        header = struct.unpack(">25I", raw[:100])
        assert header[4:6] == (1400, 960) and header[11] == 32
        pixels = raw[header[0] + header[19] * 12:]

        def row(y):
            start = (1400 * y + 68) * 4
            return struct.iter_unpack("BBBB", pixels[start:start + 72])

        matches = [
            y for y in range(130, 920)
            if any(green > red + 24 and green > blue + 10 for blue, green, red, _ in row(y))
            and any(red > green + 45 for _, green, red, _ in row(y + 24))
        ]
        assert len(matches) >= 5 and matches[-1] - matches[-5] == 4, frame
        click(100, matches[-3], delay)

    def grant():
        time.sleep(2)
        xdo("search", "--name", "Agent Hub", "windowraise")
        time.sleep(0.6)
        # Desktop can place a pending request before or after existing grants.
        # Only the pending card has adjacent reject and allow buttons.
        for direction in (None, "4", "5"):
            if direction:
                xdo("mousemove", "460", "560", "click", "--repeat", "12", direction)
                time.sleep(0.5)
            raw = Path("/tmp/Xvfb_screen0").read_bytes()
            header = struct.unpack(">25I", raw[:100])
            assert header[4:6] == (1400, 960) and header[11] == 32
            pixels = raw[header[0] + header[19] * 12:]

            def pixel(x, y):
                offset = (1400 * y + x) * 4
                return pixels[offset:offset + 3]

            def border(y):
                stroke = pixel(50, y)
                return (stroke != pixel(101, y) and stroke != pixel(50, y - 1)
                        and all(pixel(x, y) == stroke for x in (34, 76, 136, 209, 272)))

            rows = [y + 16 for y in range(110, 610) if border(y) and border(y + 31)]
            if rows:
                assert len(rows) == 1, rows
                print("Desktop grant row", rows[0])
                click(209, rows[0])
                break
        else:
            capture("missing-grant")
            raise AssertionError("No visible Desktop request")
        xdo("search", "--name", "quote.py", "windowraise", "windowfocus")
        time.sleep(3)

    subprocess.run([hub, "--start-service"], cwd=root, check=True)
    processes.callback(stop, subprocess.Popen([hub]))
    time.sleep(2)

    def launch():
        process = subprocess.Popen(["target/debug/ferron", root, root / "quote.py"])
        processes.callback(stop, process)
        return process

    ide = launch()
    wait_for(lambda: xdo("search", "--name", "quote.py", check=False), "editor", timeout=40)
    time.sleep(4)
    xdo("key", "ctrl+alt+shift+j")
    time.sleep(3)
    click(1111, 162)
    grant()
    click(1111, 162)
    xdo("type", "Repair total")
    click(1100, 201)
    xdo("type", "Fix total without selection")
    click(1121, 320)
    grant()
    click(1075, 242)
    click(1105, 413 if russian else 390, 2.2)
    wait_for(book.exists, "created task")
    click(1105, 626 if russian else 601)
    click(1111, 326, 1.3)
    capture("card")
    click(1090, 440)
    grant()
    xdo("key", "Return")
    time.sleep(2)
    capture("plan")
    assert not json.loads(book.read_bytes())["tasks"][0]["runs"]
    if quota:
        allow_once("plan", 2.7)
        wait_for(lambda: run_state("completed"), "quota notification")
        click(1093, 305)
        grant()
        capture("quota")
        click(1090, 275)
        click(1092, 407)
        xdo("type", "Check limit")
        click(1080, 585)
        capture("alternative")
        click(1100, 617, 1.5)
        capture("alternative-plan")
        task, = json.loads(book.read_bytes())["tasks"]
        assert task["backend"] == "codex" and len(task["runs"]) == 1
        assert not (home / "calls").exists()
        print("PASS quota no automatic assignment or launch. Inspect alternative-plan.")
        return
    allow_once("plan", 2.2)
    wait_for(lambda: run_state("running"), "active attempt")
    capture("tool")
    if os.environ.get("G06_CASE") == "restart":
        xdo("key", "ctrl+alt+q")
        assert ide.wait(timeout=15) == 0
        launch()
        time.sleep(7)
        xdo("key", "ctrl+alt+shift+j")
        time.sleep(3)
        click(1111, 162)
        grant()
        capture("pending-list")
        assert run_state("running")
        print("PASS pending turn survives Ferron restart")
        return
    if russian:
        click(1082, 251)
        grant()
        capture("loaded")
        assert run_state("running")
        allow_once("loaded", 0.6)
    else:
        allow_once("tool", 0.6)
    wait_for(lambda: run_state("completed"), "single completed attempt")
    time.sleep(2)
    capture("done")
    task, = json.loads(book.read_bytes())["tasks"]
    run, = task["runs"]
    assert run["result"] == "START-done" and run["id"] == 1
    assert (root / "unit.txt").read_text().strip() == "42"
    assert len((home / "calls").read_text().splitlines()) == 1
    print("PASS", language, "one task, one attempt, one local CLI invocation")

    if os.environ.get("G06_CASE") == "reload":
        assert russian
        click(1082, 251)
        grant()
        capture("historical")
        xdo("type", "Check result again")
        xdo("key", "Return")
        time.sleep(2)
        capture("next")
        assert run_state("completed")
        allow_once("next", 3.2)
        capture("second")
        current, = json.loads(book.read_bytes())["tasks"]
        first, second = current["runs"]
        assert first == run and second["state"] == "completed" and second["id"] == 2
        print("PASS completed resume reopens and allows one new turn")
    if transfer:
        click(1093, 305)
        grant()
        capture("handoff")
        click(1088, 218)
        click(1082, 323)
        xdo("type", "Verify local result")
        click(1080, 560)
        click(1100, 593, 1.4)
        capture("preview")
        xdo("mousemove", "1160", "815", "click", "--repeat", "15", "5")
        time.sleep(0.6)
        capture("confirm")
        click(1102, 903, 1.5)
        click(1109, 91, 1.2)
        capture("assigned")
        assigned, = json.loads(book.read_bytes())["tasks"]
        assert assigned["backend"] == "opencode" and assigned["runs"] == [run]
        xdo("key", "ctrl+alt+q")
        assert ide.wait(timeout=15) == 0
        launch()
        time.sleep(7)
        xdo("key", "ctrl+alt+shift+j")
        time.sleep(3)
        click(1111, 162)
        grant()
        capture("cold-list")
        click(1100, 400, 1.2)
        capture("cold-card")
        click(1092, 252)
        grant()
        capture("cold-chat")
        xdo("type", "Verify the result again")
        xdo("key", "Return")
        time.sleep(2)
        capture("cold-plan")
        assert json.loads(book.read_bytes())["tasks"] == [assigned]
        allow_once("cold-plan", 3.2)
        capture("cold-done")
        finished, = json.loads(book.read_bytes())["tasks"]
        first, second = finished["runs"]
        assert first == run and finished["id"] == task["id"]
        assert second["state"] == "completed" and second["backend"] == "opencode"
        calls = (home / "calls").read_text().splitlines()
        assert len(calls) == 2 and "Verify local result" in calls[1]
        print("PASS transferred task reopened after restart with both steps")


run_desktop(main)
