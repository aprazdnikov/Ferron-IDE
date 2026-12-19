"""Run with f5-desktop.sh and a read-only H02.3 binary at /opt/agent-hub."""

from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import time

from f5_desktop import run_desktop, wait_for, xdo

profile = Path("/tmp/isolated")
hub = "/opt/agent-hub"


def capture(name):
    time.sleep(0.9)
    frame = Path("/tmp/Xvfb_screen0").read_bytes()
    if Path("/screens").is_dir():
        Path("/screens", name + ".xwd").write_bytes(frame)
    pixels = frame[-1400 * 960 * 4:]
    return b"".join(pixels[(y*1400+410)*4:(y*1400+770)*4] for y in range(264, 285))


def focus(window):
    xdo("windowraise", window, "windowfocus", window)
    time.sleep(0.3)


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")


def find(title):
    return wait_for(lambda: xdo("search", "--onlyvisible", "--name", title, check=False),
                    title, timeout=30).splitlines()[0].decode()


def launch(stack, args, env):
    child = stack.enter_context(subprocess.Popen(args, env=env))
    stack.callback(child.terminate)


def open_project(stack, name, project):
    home = Path("/tmp/ide-" + name)
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(json.dumps(dict(
        ui_language="ru-RU", theme="Ferron Studio Dark", disable_ai=False,
        base_keymap="JetBrains", auto_update=False, enable_language_server=False,
        session=dict(trust_all_worktrees=True),
        agent_hub=dict(enabled=True, profile=str(profile), binary=hub),
    )))
    (config / "keymap.json").write_text(json.dumps([{"bindings": {"ctrl-alt-j": "agent_hub::ConnectProject"}}]))
    source = project / (name + "-example.py")
    source.write_text("answer = 42\n")
    env = dict(os.environ, HOME=str(home), SHELL="/bin/bash", LANG="C.UTF-8")
    launch(stack, ["target/debug/ferron", project, source], env)
    window = find(source.name)
    focus(window)
    time.sleep(1)
    xdo("key", "ctrl+alt+j")
    capture(name + "-connect")
    click(745 if name == "A" else 515, 343)
    return window


def main():
    profile.mkdir(mode=0o700)
    env = dict(os.environ, HOME=str(profile), AGENT_HUB_ISOLATED_PROFILE=str(profile),
               XDG_CONFIG_HOME=str(profile / "config"), XDG_DATA_HOME=str(profile / "data"),
               XDG_CACHE_HOME=str(profile / "cache"))
    roots = [Path("/tmp", name, "demo") for name in "AB"]
    tasks = []
    for index, project in enumerate(roots, 1):
        project.mkdir(parents=True)
        tasks.append(dict(id=index, revision=1, project=str(project), backend="codex",
                          title="Only " + project.parent.name, prompt="Test", runs=[], isolated=True))
    data = profile / "data/agent-hub"
    data.mkdir(parents=True)
    (data / "topics.tasks.json").write_text(json.dumps(dict(version=1, next_id=3, tasks=tasks)))
    try:
        assert not (data / "run/ferron.sock").exists()
        with ExitStack() as stack:
            first = open_project(stack, "A", roots[0])
            wait_for((data / "run/ferron.sock").is_socket, "explicit service startup")
            required = capture("desktop-required")
            launch(stack, [hub], env)
            desktop = find("Agent Hub.*isolated")
            time.sleep(1.3)
            focus(first)
            click(515, 343)
            pending = capture("pending")
            assert required != pending
            focus(desktop)
            capture("grant-a")
            click(180, 424)
            time.sleep(0.6)
            focus(first)
            ready = capture("ready")
            assert ready not in (pending, required)
            xdo("key", "Escape")
            time.sleep(0.4)
            xdo("key", "ctrl+alt+j")
            assert capture("reopen") == ready
            click(459, 310)
            assert capture("disconnected") != ready
            click(515, 343)
            assert capture("rebound") == ready
            second = open_project(stack, "B", roots[1])
            assert capture("pending-b") == pending
            focus(desktop)
            capture("deny-b")
            click(50, 539)
            time.sleep(0.6)
            focus(second)
            denied = capture("denied")
            assert denied not in (ready, pending, required)
            focus(first)
            assert capture("still-ready") == ready
            focus(desktop)
            click(70, 424)
            time.sleep(1)
            focus(first)
            revoked = capture("revoked")
            assert revoked not in (ready, pending, denied, required)
            click(515, 343)
            assert capture("renew") == pending
            focus(desktop)
            click(180, 424)
            time.sleep(0.7)
            focus(first)
            assert capture("new-snapshot") == ready
            click(565, 310)
            assert capture("forgotten") == revoked
            print("PASS two windows, grant, rebind, denial, revocation and new subscription")
    finally:
        if (data / "run/ferron.sock").is_socket():
            subprocess.run([hub, "--stop-idle-service"], check=True, env=env, timeout=10)


if __name__ == "__main__":
    run_desktop(main)
