"""Run with f5-desktop.sh and a read-only H02.3 binary at /opt/agent-hub."""

from contextlib import ExitStack
import hashlib
import itertools
import json
import os
import signal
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


def screen():
    return Path("/tmp/Xvfb_screen0").read_bytes()[-1400 * 960 * 4:]


def check_tasks(visible=True, worktree=False):
    # Fixed Ferron Studio Dark/Xvfb raster masks for the count and the entire title.
    pixels = screen()

    def row(y):
        start = (1400 * y + 410) * 4
        return bytes(int(value > 120) for value in pixels[start:start + 1600:4])

    lines = [hashlib.sha256(b"".join(row(y) for y in group)).hexdigest()
             for visible, group in itertools.groupby(range(326, 510), lambda y: any(row(y)))
             if visible]
    only_a = [
        "c45f7ee28009c1ef425e2ddfdc0a7a3bc0fd36a92a6e9f596dd13b68370f9ba7",  # Задачи · 1
        "1373f312721d1a60ab74c8f93fd98acfd86907d90a9bdfb81252c383bc48b012",  # Only A
    ]
    if visible:
        selected = ("d7a1c616b0e72501734b028a9ae87c197a1f177c857a41d83d6822741de1ee2c" if worktree
                    else "a1711788c927e5d84118ab4044ff9c8d086c715ed42a92c1b5cb279dfba8b28e")
        parent = "852cc2a4272b24118f5e773dc1f954906b64bf09f8d13397f231afb299a3c349"  # /tmp/A/demo
        assert lines[-4:] == [selected, parent, *only_a], lines
    else:
        assert only_a[1] not in lines


def permissions(window, name, expected):
    focus(window)
    xdo("mousemove", "900", "280")
    capture(name)
    pixels = screen()

    def pixel(x, y):
        start = (1400 * y + x) * 4
        return pixels[start:start + 3]

    # Desktop draws two buttons for pending requests and one for each grant.
    buttons = []
    for y in range(345, 790):
        edge = pixel(30, y)
        if edge == pixel(280, y) or edge != pixel(130, y) or any(pixel(x, y) != edge for x in range(25, 85)):
            continue
        if edge in (pixel(30, y - 1), pixel(30, y + 1)) or pixel(30, y + 31) != edge:
            continue
        if pixel(100, y) == edge != pixel(165, y):
            buttons.append(("granted", y + 15))
        elif pixel(100, y) != edge == pixel(165, y):
            buttons.append(("pending", y + 15))
    assert [state for state, _ in buttons] == expected, (name, buttons)
    if not expected:
        # A disconnected Desktop also has zero buttons. Require its empty permissions label.
        expected_rows = [6, 6, 3, 98, 84, 74, 96, 74, 72, 100, 6, 6, 6]
        for y, count in enumerate(expected_rows, 349):
            row = pixels[(y*1400+4)*4:(y*1400+284)*4:4]
            assert abs(sum(value > 120 for value in row) - count) <= 3, name
    return [y for _, y in buttons]


def focus(window):
    xdo("windowraise", window, "windowfocus", window)
    time.sleep(0.3)


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")


def find(title):
    return wait_for(lambda: xdo("search", "--onlyvisible", "--name", title, check=False),
                    title, timeout=30).splitlines()[0].decode()


def open_desktop_window():
    window = find("Agent Hub.*isolated")
    # Both permission rows must be visible, including the selected and canonical paths.
    xdo("windowsize", window, "960", "900")
    return window


def launch(stack, args, env):
    child = stack.enter_context(subprocess.Popen(args, env=env))
    stack.callback(child.terminate)


def open_project(stack, name, project, neighbor=None):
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
    roots = [project] if neighbor is None else [project, neighbor]
    launch(stack, ["target/debug/ferron", *roots, source], env)
    window = find(source.name)
    focus(window)
    time.sleep(1)
    xdo("key", "ctrl+alt+j")
    capture(name + "-connect")
    if neighbor is None:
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
            selected = roots[0] / "src"
            selected.mkdir()
            if Path("/opt/ferron-test").is_file():
                launch(stack, [hub], env)
                desktop = open_desktop_window()
                time.sleep(1.3)
                with subprocess.Popen(["/opt/ferron-test", "--ignored", "forgotten_binding_is_rejected_by_real_hub"]) as probe:
                    click(180, permissions(desktop, "probe-grant", ["pending"])[0])
                    assert probe.wait(timeout=10) == 0
                permissions(desktop, "probe-forgotten", [])
                print("PASS old binding rejected by Hub")
                return
            if os.environ.get("G02_MULTI"):
                checkout = roots[0] / ".agent-hub-worktrees/1"
                git = ["git", "-C", roots[0]]
                subprocess.run([*git, "init", "-b", "main"], check=True)
                subprocess.run([*git, "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                                "commit", "--allow-empty", "-m", "Fixture"], check=True)
                subprocess.run([*git, "worktree", "add", "--detach", checkout], check=True)
                first = open_project(stack, "A", checkout, roots[1])
                click(745, 377)
                capture("ambiguous")
                assert not (data / "run/ferron.sock").exists()
                click(460, 205)
                capture("chosen")
                click(745, 377)
                wait_for((data / "run/ferron.sock").is_socket, "explicit root required")
                capture("started")
                launch(stack, [hub], env)
                desktop = open_desktop_window()
                time.sleep(1.3)
                focus(first)
                click(510, 377)
                capture("multi-request")
                click(180, permissions(desktop, "multi-grant", ["pending"])[0])
                time.sleep(0.7)
                focus(first)
                capture("worktree")
                check_tasks(worktree=True)
                if os.environ.get("G02_DELAY_REVOKE"):
                    click(459, 343)
                    capture("disconnect")
                    root_a = slice(195 * 1400 * 4, 216 * 1400 * 4)
                    selected_a = screen()[root_a]
                    owner = int(subprocess.check_output([hub, "--start-service"], env=env, timeout=10))
                    assert Path("/.dockerenv").exists() and owner > 1
                    assert Path(f"/proc/{owner}/exe").samefile(hub)
                    os.kill(owner, signal.SIGSTOP)
                    try:
                        click(916, 377)
                        time.sleep(0.2)
                        if os.environ["G02_DELAY_REVOKE"] == "switch":
                            click(470, 240)
                        time.sleep(0.2)
                    finally:
                        os.kill(owner, signal.SIGCONT)
                    xdo("mousemove", "900", "380")
                    capture("revoked-after-delay")
                    assert screen()[root_a] == selected_a, "selection changed during revoke"
                    check_tasks(visible=False)
                    permissions(desktop, "no-residual-grant", [])
                    focus(first)
                    print("PASS delayed revoke", os.environ["G02_DELAY_REVOKE"])
                click(470, 240)
                xdo("mousemove", "900", "380")
                capture("changed-root")
                if os.environ.get("G02_DELAY_REVOKE"):
                    assert screen()[root_a] != selected_a, "selection still locked"
                check_tasks(visible=False)
                print("PASS explicit root, registered worktree and old snapshot cleared")
                return
            first = open_project(stack, "A", selected)
            wait_for((data / "run/ferron.sock").is_socket, "explicit service startup")
            required = capture("desktop-required")
            launch(stack, [hub], env)
            desktop = open_desktop_window()
            time.sleep(1.3)
            permissions(desktop, "empty", [])
            focus(first)
            click(515, 343)
            pending = capture("pending")
            assert required != pending
            click(180, permissions(desktop, "grant-a", ["pending"])[0])
            time.sleep(0.6)
            focus(first)
            ready = capture("ready")
            assert ready not in (pending, required)
            check_tasks()
            xdo("key", "Escape")
            time.sleep(0.4)
            xdo("key", "ctrl+alt+j")
            assert capture("reopen") == ready
            click(460, 205)
            assert capture("same-root") == ready
            click(459, 310)
            assert capture("disconnected") != ready
            click(515, 343)
            assert capture("rebound") == ready
            second = open_project(stack, "B", roots[1])
            assert capture("pending-b") == pending
            click(50, permissions(desktop, "deny-b", ["granted", "pending"])[1])
            time.sleep(0.6)
            focus(second)
            denied = capture("denied")
            assert denied not in (ready, pending, required)
            check_tasks(visible=False)
            focus(first)
            assert capture("still-ready") == ready
            check_tasks()
            click(70, permissions(desktop, "revoke-a", ["granted"])[0])
            time.sleep(1)
            focus(first)
            revoked = capture("revoked")
            assert revoked not in (ready, pending, denied, required)
            check_tasks(visible=False)
            click(515, 343)
            assert capture("renew") == pending
            click(180, permissions(desktop, "renew-a", ["pending"])[0])
            time.sleep(0.7)
            focus(first)
            assert capture("new-snapshot") == ready
            check_tasks()
            focus(second)
            click(515, 343)
            assert capture("request-b") == pending
            click(180, permissions(desktop, "grant-b", ["granted", "pending"])[1])
            time.sleep(0.7)
            focus(second)
            assert capture("ready-b") == ready
            permissions(desktop, "both-granted", ["granted", "granted"])
            focus(first)
            click(459, 310)
            assert capture("disconnect-again") != ready
            click(916, 343)
            assert capture("forgot-disconnected") == revoked
            check_tasks(visible=False)
            permissions(desktop, "only-b", ["granted"])
            focus(second)
            click(459, 310)
            assert capture("disconnect-b") != ready
            click(515, 343)
            assert capture("rebound-b") == ready
            click(565, 310)
            assert capture("forgotten") == revoked
            permissions(desktop, "all-forgotten", [])
            print("PASS scoped task list, repeated selection, independent bind, live and disconnected revoke")
    finally:
        if (data / "run/ferron.sock").is_socket():
            subprocess.run([hub, "--stop-idle-service"], check=True, env=env, timeout=10)


if __name__ == "__main__":
    run_desktop(main)
