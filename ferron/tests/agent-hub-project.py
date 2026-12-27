"""Run with f5-desktop.sh and a read-only Hub delivery at /opt/agent-hub."""

from contextlib import ExitStack
import hashlib
import itertools
import json
import os
import select
import signal
from pathlib import Path
import subprocess
import time

from f5_desktop import run_desktop, wait_for, xdo

profile = Path("/tmp/isolated")
panel_scale = float(os.environ.get("F03_PANEL", "1"))
settings_case = os.environ.get("G02_SETTINGS")
keyboard = settings_case in ("keyboard", "disabled")
english = os.environ.get("G02_LANGUAGE") == "en-US"
hub = "/opt/agent-hub"
scenario = os.environ.get("G02_RESUME")
crash = scenario in ("crash", "worker", "timeout")
external = crash or scenario in ("run", "permission", "team")
step_scenario = os.getenv("F03_STEP", "")
step_case = (step_scenario.removeprefix("options-").removeprefix("text-")
             .removeprefix("edited-").removeprefix("escape-"))
panel_case = os.getenv("F04_PANEL_CASE", "")
explain = os.getenv("F04_EXPLAIN", "")
enqueue_case = panel_case.removeprefix("enqueue-") if panel_case.startswith("enqueue") else ""
editor_commands = {
    "explain": ("explain selection", 495),
    "line": ("explain current line", None),
    "symbol": ("explain current symbol", None),
    "find": ("find errors", 522),
    "refactor": ("refactoring", 543),
    "tests": ("tests", 568),
    "documentation": ("documentation", 593),
    "review": ("review", 618),
}
intent, separator, mode = explain.partition("-")
if intent in editor_commands and separator:
    explain = mode
else:
    intent = "explain"
palette_command, menu_position = editor_commands[intent]
find_errors = intent == "find"
lost_creation = explain.endswith("-recovered")
if lost_creation:
    explain = explain.removesuffix("-recovered")
creation = explain.startswith("create")
return_case = explain in ("edit-busy-list", "edit-busy-newer")
edit_loss = explain.removeprefix("edit-") if explain.startswith("edit-") else ""
resend = enqueue_case.removeprefix("live-error-busy-resend-") if "resend-" in enqueue_case else ""
edit_after_enqueue = enqueue_case.startswith("edit-")
temporary_lookup = enqueue_case.startswith("live-error-")
damaged_lookup = enqueue_case.startswith(("manual-bad-", "live-bad-"))
bad_lookups = 2 if enqueue_case.endswith("-twice") else 1
damaged_receipt = enqueue_case.startswith("receipt-")
restart_case = panel_case.startswith("restart") or enqueue_case.startswith("restart")
options_case = panel_case.startswith("options-")
edit_case = panel_case.startswith("dirty-")
seed_options = options_case or (edit_case and "options" in panel_case)
fixture_mode = "run" if scenario == "crash" else scenario


def fixture(action):
    return subprocess.check_output(
        ["python3", "/opt/ferron-fixture.py", hub, str(profile), fixture_mode, action],
        text=True, timeout=12,
    ).strip()


def process_marker(name):
    marker = profile / name
    wait_for(lambda: marker.exists() and marker.stat().st_size, name)
    pid, folder = marker.read_text().strip().split(" ", 1)
    assert pid.isdecimal() and int(pid) > 1
    assert Path("/proc", pid, "cwd").samefile(folder)
    return pid, folder


def parent_pid(pid):
    return Path("/proc", pid, "stat").read_text().rsplit(")", 1)[1].split()[1]


def observe_processes(stack, child, folder):
    processes = {"CLI": child}
    assert process_marker(f"invocation-implement-{child}") == (child, folder)
    if scenario in ("worker", "timeout"):
        worker, checkout = process_marker("worker")
        assert checkout == folder
        assert os.getpgid(int(child)) == int(child)
        assert os.getsid(int(child)) == os.getsid(int(worker))
        parent = parent_pid(worker)
        if scenario == "timeout":
            assert parent_pid(parent) == child
            assert Path("/proc", parent, "exe").samefile("/usr/bin/timeout")
            assert os.getsid(int(parent)) == os.getsid(int(child)) == int(child)
            assert os.getpgid(int(parent)) == int(parent) == os.getpgid(int(worker))
            processes["timeout"] = parent
        else:
            assert parent == child
            assert os.getpgid(int(worker)) == int(child)
        processes["worker"] = worker
    # Keep stable process references across restart even if Linux recycles a PID.
    descriptors = {}
    for role, pid in processes.items():
        descriptor = os.pidfd_open(int(pid))
        stack.callback(os.close, descriptor)
        descriptors[descriptor] = role
    assert not select.select(list(descriptors), [], [], 0)[0]
    return descriptors


def gone(pid):
    try:
        return Path("/proc", str(pid), "stat").read_text().rsplit(")", 1)[1].split()[0] in ("X", "Z")
    except FileNotFoundError:
        return True


def capture(name):
    time.sleep(0.9)
    frame = Path("/tmp/Xvfb_screen0").read_bytes()
    if Path("/screens").is_dir():
        Path("/screens", name + ".xwd").write_bytes(frame)
    pixels = frame[-1400 * 960 * 4:]
    return b"".join(pixels[(y*1400+410)*4:(y*1400+770)*4] for y in range(264, 285))


def screen():
    return Path("/tmp/Xvfb_screen0").read_bytes()[-1400 * 960 * 4:]


def panel_rows(top, bottom, left=1055, right=1330):
    pixels = screen()
    return b"".join(pixels[(1400*y+left)*4:(1400*y+right)*4] for y in range(top, bottom))


def selection_status(pixels, english, status):
    # Fixed Studio Dark masks cover the comparison and buffer labels, excluding the editor.
    if status in ("saved", "dirty"):
        rows = range(414, 463) if english else range(436, 484)
    else:
        rows = range(514, 555)
    expected = {
        "saved": ("8593e40cd6b579ea", "b2ed2b686bd126b9"),
        "dirty": ("cdb3b0fc53cc3964", "d88a6aa4965548cf"),
        "unknown": ("2fea8c24888bc4e7", "dde8d0daa6fbe42d"),
        "matches": ("b9b74bc3babe5d49", "c8fd72ecd1cd2794"),
        "differs": ("94653a0321637f9e", "81f4e567b4c5b423"),
    }
    label = b"".join(pixels[(1400*y+1055)*4:(1400*y+1359)*4] for y in rows)
    actual = hashlib.sha256(label).hexdigest()[:16]
    assert actual == expected[status][0 if english else 1], (status, actual)


def task_lines():
    # Fixed Ferron Studio Dark/Xvfb raster masks for the count and the entire title.
    pixels = screen()

    def row(y):
        start = (1400 * y + 410) * 4
        return bytes(int(value > 120) for value in pixels[start:start + 1600:4])

    return [hashlib.sha256(b"".join(row(y) for y in group)).hexdigest()
             for visible, group in itertools.groupby(range(326, 510), lambda y: any(row(y)))
             if visible]


def check_tasks(visible=True, worktree=False):
    lines = task_lines()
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
    if len(expected) == 3:
        # The team report can clip the last consent button at the bottom of the viewport.
        xdo("mousemove", "240", "780", "click", "--repeat", "3", "5")
    xdo("mousemove", "900", "280")
    capture(name)
    def detect():
        pixels = screen()

        def pixel(x, y):
            start = (1400 * y + x) * 4
            return pixels[start:start + 3]

        # Desktop draws two buttons for pending requests and one for each grant.
        buttons = []
        for y in range(240, 928 if external or len(expected) == 3 else 850):
            edge = pixel(30, y)
            if edge == pixel(380 if "F03_WRITE" in os.environ else 280, y) or edge != pixel(130, y) or any(pixel(x, y) != edge for x in range(25, 85)):
                continue
            if edge in (pixel(30, y - 1), pixel(30, y + 1)) or pixel(30, y + 31) != edge:
                continue
            if pixel(100, y) == edge != pixel(165, y):
                buttons.append(("granted", y + 15))
            elif pixel(100, y) != edge == pixel(165, y):
                buttons.append(("pending", y + 15))
        return buttons

    previous = None

    def ready():
        nonlocal previous
        current = detect()
        confirmed = current == previous and sorted(state for state, _ in current) == sorted(expected)
        previous = current
        return confirmed

    wait_for(ready, name + " stable consent rows")
    buttons = previous
    pixels = screen()
    # Desktop versions group pending requests before or after existing grants.
    assert sorted(state for state, _ in buttons) == sorted(expected), (name, buttons)
    rows = {state: iter([y for kind, y in buttons if kind == state]) for state in set(expected)}
    if not expected:
        # A disconnected Desktop also has zero buttons. Require its empty permissions label.
        expected_rows = [6, 6, 3, 98, 84, 74, 96, 74, 72, 100, 6, 6, 6]
        def matches_empty(start):
            for y, count in enumerate(expected_rows, start):
                row = pixels[(y*1400+4)*4:(y*1400+284)*4:4]
                if abs(sum(value > 120 for value in row) - count) > 3:
                    return False
            return True

        # The isolated H02.4 Desktop puts permissions directly below task controls.
        assert matches_empty(243) or matches_empty(349), name
    return [next(rows[state]) for state in expected]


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
    xdo("windowsize", window, "960", "960" if external else "900")
    return window


def launch(stack, args, env):
    child = stack.enter_context(subprocess.Popen(args, env=env))
    stack.callback(child.terminate)
    return child


def activate_source(window, name):
    # Startup file opens can finish in either order. Verify the active tab before typing.
    for position in (110, 305):
        if name in xdo("getwindowname", window).decode():
            return
        click(position, 60)
        time.sleep(0.5)
    assert name in xdo("getwindowname", window).decode(), xdo("getwindowname", window)


def open_project(stack, name, project, neighbor=None):
    home = Path("/tmp/ide-" + name)
    config = home / ".config/ferron"
    config.mkdir(parents=True, exist_ok=True)
    binary = None if keyboard else "/opt/missing-hub" if settings_case == "missing" else hub
    (config / "settings.json").write_text(json.dumps(dict(
        ui_language=os.environ.get("G02_LANGUAGE", "ru-RU"),
        theme="Ferron Studio Light" if english and "F03_PANEL" in os.environ else "Ferron Studio Dark",
        disable_ai=False,
        base_keymap="JetBrains", auto_update=False, enable_language_server=False,
        session=dict(trust_all_worktrees=True),
        agent_hub=dict(
            enabled=True,
            profile=None if settings_case == "disabled" else (
                "/tmp/queue-client" if os.getenv("F03_LIVE_QUEUE") and name == "Main" else str(profile)
            ),
            binary=binary,
        ),
    )))
    (config / "keymap.json").write_text(json.dumps([{"bindings": {
        "ctrl-alt-q": "zed::Quit",
        "ctrl-alt-t": "ferron::RunProjectTests",
        "ctrl-alt-k": "workspace::AddFolderToProject",
        "ctrl-alt-m": "editor::StopLanguageServer",
        "ctrl-alt-r": "editor::RestartLanguageServer",
        "ctrl-alt-n": "ferron::BuildProject",
        "ctrl-alt-j": "agent_hub::ConnectProject",
        "ctrl-alt-h": ["zed::OpenSettingsAt", {"path": "agent_hub", "target": "user"}],
    }}]))
    if os.getenv("F04_ALT_LSP") or os.getenv("F04_GIT_STATE") in ("inspections", "comparison", "by-type"):
        import sys
        settings_file = config / "settings.json"
        settings = json.loads(settings_file.read_text())
        settings["enable_language_server"] = True
        settings["file_types"] = {"Rust": ["Main-example.py"]}
        settings["languages"] = {"Rust": {"language_servers": ["rust-analyzer"]}}
        settings["lsp"] = {"rust-analyzer": {"binary": {"path": sys.executable,
            "arguments": [str(Path(__file__).with_name("f3-studio.py").resolve()), "symbols", str(profile if os.getenv("F04_GIT_STATE") in ("inspections", "comparison", "by-type") else project)]}}}
        settings_file.write_text(json.dumps(settings))
    if os.getenv("F04_PROBE") == "selection-private":
        settings_file = config / "settings.json"
        settings_file.write_text(json.dumps(dict(json.loads(settings_file.read_text()), private_files=["**/Main-example.py"])))
    if os.getenv("F04_PROBE") == "selection-ignored":
        (project / ".gitignore").write_text("Main-example.py\n")
    source = project / ("Main-example.py" if os.getenv("F04_PROBE") == "selection-neighbor" else name + "-example.py")
    if os.getenv("F04_PROBE") == "selection-multi":
        source.write_text("answer = 42\nsecond = 2\n")
    elif os.getenv("F04_PROBE") == "selection-ru":
        source.write_text("ответ = 42\n")
    else:
        source.write_text("переключить панель" if "F03_PALETTE" in os.environ else "answer = 42\n")
    if os.getenv("F04_CLOSED_FILES"):
        (project / "Neighbor.py").write_text("another = 43\n")
    if os.getenv("F04_EXPLAIN") == "refactor-create-scope":
        (project / "Sibling.py").write_text("draft = 71")
    env = dict(os.environ, HOME=str(home), SHELL="/bin/bash", LANG="C.UTF-8")
    if "F03_PANEL" in os.environ:
        env["GPUI_X11_SCALE_FACTOR"] = str(panel_scale)
    roots = [project] if neighbor is None else [project, neighbor]
    if name == "Other" and os.getenv("F04_PROBE") == "selection-neighbor":
        previous_windows = xdo("search", "--onlyvisible", "--name", source.name, check=False).splitlines()
    if os.getenv("F04_EXPLAIN") == "refactor-create-scope":
        roots.append(project / "Sibling.py")
    if size := os.getenv("F04_LENGTH"):
        source.write_text("я" * (int(size) // 2) + "a" * (int(size) % 2))
    child = launch(stack, ["target/debug/ferron", *roots, source], env)
    if os.getenv("F04_GIT_STATE") == "descriptors" or os.getenv("F04_DELAY_ACK"):
        (profile / "editor.pid").write_text(str(child.pid))
    if name == "Other" and os.getenv("F04_PROBE") == "selection-neighbor":
        window = wait_for(lambda: next((item for item in xdo("search", "--onlyvisible", "--name", source.name, check=False).splitlines() if item not in previous_windows), None), "second editor").decode()
    elif os.getenv("F04_EXPLAIN") == "refactor-create-scope":
        window = find("Main-example.py|Sibling.py")
    else:
        window = find(source.name)
    focus(window)
    time.sleep(1)
    if os.getenv("F04_EXPLAIN") == "refactor-create-scope":
        activate_source(window, source.name)
    if "F03_WRITE" in os.environ or keyboard or "F03_PALETTE" in os.environ or "FERRON_HUB_TEST_CLIENT" in os.environ:
        return window
    xdo("key", "ctrl+alt+j")
    capture(name + "-connect")
    if "F03_PANEL" in os.environ:
        click(round(700 - 185 * panel_scale), round((320 if english else 343) * panel_scale))
    elif neighbor is None:
        click((640 if english else 745) if name == "A" else 515, 320 if english else 343)
    return window


def status_pixels(pixels, start, end, success):
    # Ferron Studio Dark uses distinct green and amber text for these statuses.
    data = b"".join(pixels[(1400*y+510)*4:(1400*y+1090)*4] for y in range(start, end))
    colors = zip(data[::4], data[1::4], data[2::4])
    if success:
        return sum(g > r+22 and g > b+10 and g > 110 for b, g, r in colors)
    return sum(r > 180 and r > b+80 and g > 100 for b, g, r in colors)


def keyboard_settings(stack, selected, env):
    # Mount a private executable tmpfs on /usr/local/bin in the test container.
    program = Path("/tmp/Hub test")
    program.write_text('#!/bin/sh\necho "$1" >> /screens/calls\nexec /opt/agent-hub "$@"\n')
    program.chmod(0o700)
    Path("/usr/local/bin/agent-hub").symlink_to(program)
    calls = Path("/screens/calls")
    calls.write_text("")
    if settings_case == "keyboard":
        launch(stack, [hub], env)
        open_desktop_window()
    open_project(stack, "A", selected)
    xdo("key", "ctrl+alt+h")
    time.sleep(1.3)
    xdo("mousemove", "700", "366")
    window = xdo("getmouselocation", "--shell").decode().split("WINDOW=")[1].strip()
    focus(window)
    xdo("mousemove", "1200", "800")
    y = 352 if english else 375

    def key(name, shot):
        xdo("key", name)
        capture(shot)

    def text_mask(left, right, top, bottom):
        pixels = screen()
        rows = b"".join(pixels[(i*1400+left)*4:(i*1400+right)*4:4] for i in range(top, bottom))
        return hashlib.sha256(bytes(int(v > 120) for v in rows)).hexdigest()

    def focused(row):
        start = (1400*row + 512)*4
        return screen()[start] == 153

    for _ in range(24):
        xdo("key", "Tab")
        time.sleep(0.2)
        if focused(y):
            break
    assert focused(y), "Find Agent Hub skipped"
    capture("find")
    key("Return", "canonical-path")
    # Both locales must show the resolved /tmp/Hub test before any invocation.
    assert text_mask(508, 830, y+20, y+44) == "4a97e8051ec998ef2c3f2b5ab61d759577fe1ff24e1ac3a24d1b9f262ddd0058"
    assert not calls.read_text()
    assert focused(y+63), "confirm lost focus"
    key("Tab", "cancel")
    assert not focused(y+63)
    key("shift+Tab", "back-confirm")
    assert focused(y+63)
    key("Tab", "cancel-again")
    key("space", "cancelled")
    assert focused(y) and not calls.read_text()
    key("Return", "found-again")
    assert not calls.read_text()
    key("Return", "checked")
    expected = ["--help", "--version", "--capabilities-json"]
    assert calls.read_text().splitlines() == expected
    key("Tab", "next")
    if settings_case == "keyboard":
        key("shift+Tab", "back-find")
        assert focused(y+32)
        key("Tab", "desktop")
        key("Return", "opened")
        assert calls.read_text().splitlines() == expected * 2 + ["--open-desktop"]
        key("Tab", "connect")
    key("Return", "project")
    # Only the project dialog has this title. Opening memory also closes settings.
    title = ("d7779e4b0fac73b60146bc9f5f8ce5b0cbeccd168cb81d2f85982d7cfccb166d" if english
             else "0a25c3e1c1eb5511d64c93234ab56e20770bfde019da7e125bd3f9071e63418e")
    assert text_mask(405, 825, 98, 125) == title
    print("PASS", settings_case, calls.read_text().splitlines())


def settings():
    xdo("key", "Escape")
    time.sleep(0.5)
    xdo("key", "ctrl+alt+h")
    time.sleep(1.3)
    xdo("mousemove", "1200", "800")
    capture("settings")
    before = screen()
    y = 352 if english else 375
    click(560, y)
    xdo("mousemove", "1200", "800")
    if settings_case != "missing":
        capture("canonical-path")
        click(560, y + 63)
        xdo("mousemove", "1200", "800")
    capture("checked")
    after = screen()
    # Checking the binary inserts its version or a diagnostic below the service.
    region = slice((y - 10) * 1400 * 4, (y + 60) * 1400 * 4)
    assert before[region] != after[region], "missing executable check result"
    if os.environ["G02_SETTINGS"] == "missing":
        assert status_pixels(after, y+20, y+52, False) > 60
        print("PASS missing program diagnostic")
        return
    xdo("mousemove", "1030", "683", "click", "--repeat", "7", "5")
    time.sleep(0.3)
    xdo("mousemove", "1200", "800")
    capture("executors")
    if os.environ["G02_SETTINGS"] == "fixture":
        assert status_pixels(after, 460, 880, False) > 600, "missing unavailable CLI rows"
        assert status_pixels(screen(), 490, 550, True) > 100, "missing offline fixture"
    xdo("mousemove", "1030", "683", "click", "--repeat", "20", "4")
    time.sleep(0.5)
    click(720 if english else 790, y + 32)
    capture("open-desktop")
    assert status_pixels(screen(), y+50, y+76, True) > 200, "Desktop did not confirm activation"
    print("PASS Hub settings and executable check")


def resume(stack, env, neighbor, data):
    project = profile / "repo"
    if external:
        initial_pid = fixture("--start-service")
    else:
        project.mkdir()
    desktop_process = launch(stack, [hub], env)
    desktop = open_desktop_window()
    time.sleep(1.3)

    def owner():
        pid = xdo("getwindowname", desktop).split()[-1].decode()
        assert pid.isdigit()
        return pid, generation(pid)

    def generation(pid):
        process = Path("/proc", pid)
        assert (process / "exe").samefile(hub)
        # Linux stat field 22 distinguishes process lifetimes even when a PID is reused.
        started = (process / "stat").read_text().rsplit(")", 1)[1].split()[19]
        endpoints = [data / "run" / name for name in ("owner.sock", "ferron.sock")]
        assert all(path.is_socket() for path in endpoints)
        return started, tuple(path.stat().st_ino for path in endpoints)

    original = owner()
    if external:
        assert original[0] == initial_pid

    def grant(name, count):
        rows = permissions(desktop, name, ["granted"] * count + ["pending"])
        click(180, rows[-1])
        time.sleep(0.7)

    # Full raster masks for the selected root, granted root, task count and title.
    main = [
        "cd6979d3063d27a12290eff1d3ef28c91d78b5e0e740345ee8dc9b048c4f3023",
        "0b5c4ceb399c565a884e7e31c1de6d49a25b4e9d23b8dc330b7e199ccf0100e7",
    ]
    one = "c45f7ee28009c1ef425e2ddfdc0a7a3bc0fd36a92a6e9f596dd13b68370f9ba7"
    empty = [*main, "e50e611a8f83e4b6a63b822a70a2daeb74a1305b0b3fbba313b143715843c1d4"]
    work = [*main, one, "284302c5809f2d1784b3fe96f69d05fdb9fac43497e24574b3c05260ec399fb9"]
    other = [
        "d999446b16e529ed92fd1a348c04f2dbf74623860fe28fdd05a1176114845ce4",
        "49e4f12aef12fcfd67dfa899dde36aedd837da6d9dfab7e38f67e55b172a212b",
        one,
        "b7d885b3d6904a13a21a76d6660dfb0801af8e12446a0a9bafe3212afe6717f5",
    ]

    # H02.5 configures the external workflow only when creating the first task.
    if external:
        other = [*other[:2], empty[-1]]

    def check(window, name, expected):
        focus(window)
        wait_for(lambda: task_lines() == expected, name + " task rows")
        capture(name)
        assert task_lines() == expected, name

    def check_hidden(window, name):
        focus(window)
        status = capture(name)
        # Neither the count nor either title or access label may remain visible.
        assert set(task_lines()).isdisjoint([*empty[1:], *work[1:], *other[1:]]), name
        return status

    with ExitStack() as windows:
        second = open_project(windows, "B", neighbor)
        pending = check_hidden(second, "other-pending")
        grant("other-grant", 0)
        check(second, "other", other)
        first = open_project(windows, "Main", project)
        assert check_hidden(first, "main-pending") == pending
        rows = permissions(desktop, "live-revoke", ["granted", "pending"])
        click(70, rows[0])
        assert check_hidden(second, "other-revoked") != pending
        grant("main-grant", 0)
        check(first, "main-empty", empty)
        focus(second)
        click(515, 343)
        assert check_hidden(second, "other-renew") == pending
        grant("other-renewed", 1)
        check(second, "other-rebound", other)
        print("PASS no data before consent, live revoke and fresh grant")
        probe = stack.enter_context(subprocess.Popen(
            ["/opt/ferron-test", "--ignored", "pending_decision_survives_ferron_restart", "--nocapture"]))
        stack.callback(probe.terminate)
        grant("probe-grant", 2)
        wait_for((profile / "subscribed").exists, "initial subscription")
        click(70, 137)
        xdo("type", "--delay", "100", "Work")
        time.sleep(0.35)
        click(249, 139)
        xdo("type", "offline")
        click(438, 139)
        capture("created")
        wait_for((profile / "created").exists, "task creation event")
        check(first, "created-main", work)
        focus(desktop)
        click(402 if crash else 300, 183)
        capture("running")
        if external:
            child, folder = process_marker("started")
            assert parent_pid(child) == original[0]
            assert Path(folder).is_relative_to(project)
            assert Path(folder, "sample.txt").read_text() == "before\n"
            assert not (profile / "finished").exists()
            book = data / "topics.tasks.json"
            initial = json.loads(book.read_bytes())["tasks"][-1]
            [attempt] = initial["runs"]
            assert attempt["id"] == 1 and attempt["state"] == "running"
            assert (profile / "planned").exists() == (scenario == "team")
        wait_for((profile / "observed").exists, "active subscription")
        check(first, "subscription", work)
        check(second, "neighbor-running", other)
        if crash:
            assert owner() == original
            processes = observe_processes(stack, child, folder)
            sample = Path(folder, "sample.txt")
            before = sample.stat()
            # Wake on owner death alone. Polling both processes can hide a surviving writer.
            descriptor = os.pidfd_open(int(original[0]))
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGKILL)
                assert select.select([descriptor], [], [], 10)[0], "owner did not exit"
            finally:
                os.close(descriptor)
            replacement = fixture("--start-service")
            assert replacement.isdigit() and replacement != original[0]
            exited = select.select(list(processes), [], [], 0)[0]
            survivors = [role for descriptor, role in processes.items() if descriptor not in exited]
            fixture("release")
            print("At replacement readiness, observed", list(processes.values()), "alive", survivors)
            wait_for((profile / "cleared").exists, "stale snapshot discarded")
            wait_for(lambda: len(select.select(list(processes), [], [], 0)[0]) == len(processes),
                     "previous execution processes to exit after release")
            wait_for(lambda: xdo("getwindowname", desktop).split()[-1].decode() == replacement,
                     "Desktop reconnect")
            assert owner()[0] == replacement
            (profile / "reopened").touch()
            wait_for((profile / "requested").exists, "fresh consent after crash")
            grant("crash-grant", 0)
            assert probe.wait(timeout=12) == 0
            check_hidden(first, "main-after-crash")
            check_hidden(second, "neighbor-after-crash")
            recovered = json.loads(book.read_bytes())["tasks"][-1]
            [result] = recovered["runs"]
            assert recovered["id"] == initial["id"]
            assert recovered["revision"] == initial["revision"] + 1
            assert result["id"] == attempt["id"] and result["started_at"] == attempt["started_at"]
            assert result["state"] == "interrupted" and result["diagnostic"]
            assert not result["result"] and not result.get("workflow_report")
            after = sample.stat()
            unchanged = (before.st_ino, before.st_mtime_ns) == (after.st_ino, after.st_mtime_ns)
            finished = (profile / "finished").exists()
            unchanged = unchanged and sample.read_bytes() == b"before\n"
            invocations = list(profile.glob("invocation-*"))
            print("After release, sample unchanged =", unchanged, "finished =", finished,
                  "invocations =", len(invocations))
            assert unchanged, "late write after owner crash"
            assert not finished and not (profile / "reviewed").exists()
            assert not survivors, ("processes alive at replacement readiness", survivors)
            assert invocations == [profile / f"invocation-implement-{child}"]
            print("PASS new owner, writer gone, one recovery and no retry or false success")
            return
        for window in (second, first):
            focus(window)
            xdo("key", "ctrl+alt+q")
            wait_for(lambda: window.encode() not in xdo(
                "search", "--onlyvisible", "--name", "example.py", check=False
            ).splitlines(), "Ferron exit")
    print("PASS subscribed Work, isolated neighbor, both Ferron windows closed")
    assert owner() == original
    if scenario == "closed" or external:
        focus(desktop)
        click(679, 23)
        assert desktop_process.wait(timeout=10) == 0
        time.sleep(1)
        assert not xdo("search", "--onlyvisible", "--name", "Agent Hub.*isolated|example.py", check=False)
        assert generation(original[0]) == original[1]
        if external:
            assert not gone(child) and not (profile / "release").exists()
            assert not (profile / "allowed").exists()
        launch(stack, [hub], env)
        desktop = open_desktop_window()
        time.sleep(1.3)
        assert owner() == original
        print("PASS all windows closed and Desktop reopened with the same owner and sockets")
    # Grant order is not stable. Request fresh consent for all three clients.
    for count in (3, 2, 1):
        rows = permissions(desktop, f"closed-{count}", ["granted"] * count)
        click(70, rows[0])
        time.sleep(0.5)
    first = open_project(stack, "Main", project)
    capture("reopen")
    grant("new-grant", 0)
    check(first, "restored", work)
    second = open_project(stack, "B", neighbor)
    grant("new-other-grant", 1)
    check(second, "neighbor-restored", other)
    (profile / "reopened").touch()
    wait_for((profile / "requested").exists, "new probe consent")
    grant("new-probe-grant", 2)
    wait_for((profile / "restored").exists, "restored decision on live subscription")
    assert open_desktop_window() == desktop and owner() == original
    focus(desktop)
    if external:
        assert not gone(child) and not (profile / "finished").exists()
        if scenario == "permission":
            assert not (profile / "allowed").exists()
            click(438, 139)
            wait_for((profile / "allowed").exists, "explicit permission")
        fixture("release")
    else:
        click(567, 140)
    capture("finished")
    assert probe.wait(timeout=12) == 0
    assert owner() == original
    check(second, "neighbor-completed", other)
    tasks = json.loads((data / "topics.tasks.json").read_text())["tasks"]
    assert len(tasks) == (1 if external else 3) and not any(task["runs"] for task in tasks[:-1])
    assert tasks[-1]["project"] == str(project) and tasks[-1]["title"] == "Work"
    assert len(tasks[-1]["runs"]) == 1 and tasks[-1]["runs"][0]["state"] == "completed"
    if external:
        assert tasks[-1]["id"] == initial["id"]
        final = tasks[-1]["runs"][0]
        assert final["id"] == attempt["id"] and final["started_at"] == attempt["started_at"]
        assert gone(child) and Path(folder, "sample.txt").read_text() == "after\n"
        assert (profile / "finished").exists() and (profile / "reviewed").exists()
        assert "-before\n+after" in final["attempt_diff"] and final["activity"]
        flow = final["workflow_report"]
        [test] = flow["checks"]
        assert test["passed"] and flow["review"] == "fixture review passed"
        roles = sorted(path.name.split("-")[1] for path in profile.glob("invocation-*"))
        if scenario == "team":
            team = tasks[-1]["team"]
            assert team["plan"] and len(team["reports"]) == 1 and team["attempt"] == 1
            assert (project / "sample.txt").read_text() == "before\n"
            assert roles == ["implement", "plan", "review"]
        else:
            assert roles == ["implement", "review"]
        print("PASS external CLI markers, diff, checks, review and exact role counts", scenario)
    print("PASS one completed attempt")


def recovery_scenario(stack, data, project, failure):
    import socket
    import threading

    server = stack.enter_context(socket.socket(socket.AF_UNIX))
    run = data / "run"
    run.mkdir(mode=0o700)
    for folder in (data.parent, data, run):
        folder.chmod(0o700)
    path = run / "ferron.sock"
    server.bind(str(path))
    stack.callback(path.unlink, missing_ok=True)
    path.chmod(0o600)
    server.listen(4)
    attempts, lookups = [], []
    card = dict(task_id="1", status="planned", title="Existing", revision="1",
                allowed_actions=["tasks.edit", "tasks.preview"], archived=False)

    state = {}
    reads = []
    lease = failure in ("short-lease", "lease-aba", "lease-denied", "lease-reverse", "lease-restricted")
    restricted = failure in ("lease-reverse", "lease-restricted")
    preparation = failure in ("claim", "message-claim", "message-late", "reservation")
    if preparation:
        fixture = Path(__file__).parent / "fixtures/agent-hub/v1/preparation.jsonl"
        examples = {entry["id"]: entry["result"] for entry in map(json.loads, fixture.read_text().splitlines())
                    if "result" in entry}
    dual = failure == "dual-draft" or lease or preparation
    actions = ["tasks.read", "tasks.write"] + (["messages"] if dual else [])
    count = {"review-status": 1, "queue-edge": 31, "dual-draft": 31, "edge": 31, "limit31": 31, "limit32": 32, "step": 2}.get(failure, 0)
    if lease:
        count = 1
    if count:
        card["status"] = "needs_review"
        if count == 32:
            card["allowed_actions"] = ["tasks.edit"]
    if dual or failure == "queue-edge":
        card["allowed_actions"].append("queue.enqueue")
        if dual:
            card["allowed_actions"].extend(["messages.list", "messages.enqueue"])
    if failure == "reservation":
        card.update(task_id="7", revision="2", allowed_actions=["tasks.preview"])
    if failure in ("message-claim", "message-late"):
        card.update(revision="5", allowed_actions=["tasks.stop"] if failure == "message-claim" else ["messages.list", "messages.enqueue"])
        count = 1
    if restricted:
        card["allowed_actions"].remove("messages.enqueue")
    edits = []
    copy = project / ".agent-hub-worktrees" / "1"
    copy.mkdir(parents=True)
    (copy / "example.txt").write_text("Selected working copy")
    options = dict(model="alpha", mode="custom", effort="high")

    message_calls = []
    def serve(connection):
        with connection.makefile("rb") as stream:
            for frame in stream:
                request = json.loads(frame)
                method, params = request["method"], request["params"]
                if method.startswith("messages."):
                    message_calls.append(method)
                reply = dict(jsonrpc="2.0", id=request["id"])
                if method == "system.hello":
                    result = dict(version="1.1", app_version="1.6", capabilities=actions,
                                  limits=dict(frame_bytes=1048576, prompt_bytes=16384, title_bytes=256))
                elif method in ("access.request", "access.status", "access.bind"):
                    result = dict(request_id="r", project_id="a", actions=actions,
                                  binding_id="fixture", state="granted")
                elif method == "projects.resolve":
                    result = dict(project_id="a", canonical_root=str(project), actual_root=str(project),
                                  repository_id="repo", confirmed=True)
                elif method == "agents.list":
                    result = dict(project_id="a", agents=[])
                elif method == "events.subscribe":
                    subscription = result = dict(project_id="a", tasks=[card], active=[], pending=[], queue=[],
                                  results=[dict(task_id="1", run=number, step=number, state="completed")
                                           for number in range(1, count + 1)],
                                  cursor=dict(epoch="one", seq=card["revision"]))
                    if failure == "claim":
                        subscription.update(examples["1"], project_id="a")
                    if failure == "message-claim":
                        subscription["active"] = [dict(examples["1"]["active"][0], task_id="1")]
                    state.update(snapshot=subscription, connection=connection)
                elif method == "messages.list":
                    reads.append(list(card["allowed_actions"]))
                    if failure == "dual-draft" and len(reads) == 4:
                        time.sleep(0.35)
                    result = dict(project_id="a", task_id="1", revision=card["revision"], rules_revision="1",
                                  messages=[], paused=False, allowed_actions=reads[-1])
                    if failure == "message-late":
                        card["allowed_actions"] = ["tasks.stop"]
                        subscription["active"] = [dict(examples["1"]["active"][0], task_id="1")]
                        subscription["cursor"]["seq"] = "6"
                        event = dict(jsonrpc="2.0", method="events.changed", params=subscription)
                        connection.sendall(json.dumps(event).encode() + b"\n")
                        time.sleep(0.35)
                        result = dict(examples["3"], project_id="a")
                    if lease and (len(reads) == 1 or failure == "lease-denied" and len(reads) <= 3):
                        temporary = ["messages.list"]
                        if restricted:
                            temporary.append("messages.enqueue")
                        if failure in ("lease-aba", "lease-reverse"):
                            for sequence, actions_now in enumerate([temporary, reads[-1]], 2):
                                card["allowed_actions"] = actions_now
                                subscription["cursor"]["seq"] = str(sequence)
                                event = dict(jsonrpc="2.0", method="events.changed", params=subscription)
                                connection.sendall(json.dumps(event).encode() + b"\n")
                            time.sleep(0.25)
                        result["allowed_actions"] = temporary
                elif method == "worktrees.list":
                    result = dict(project_id="a", worktrees=[dict(project_id="a", canonical_root=str(project),
                                  actual_root=str(copy), repository_id="repo", confirmed=True)])
                elif method == "tasks.get":
                    result = dict(project_id="a", task=card, prompt="Old" if card["revision"] == "1" else "Remote",
                                  options=options)
                    if card["revision"] == "2" and failure in ("legacy", "partial"):
                        result.pop("options")
                        if failure == "legacy":
                            result.pop("prompt")
                elif method == "tasks.preview" and failure == "reservation":
                    attempts.append(params)
                    result = dict(examples["4"], project_id="a")
                elif method in ("tasks.preview", "queue.enqueue"):
                    attempts.append(params)
                    reply["error"] = dict(code=-32000, message="Rejected", data=dict(kind="limit_exceeded"))
                elif method == "tasks.edit" and count:
                    edits.append(params)
                    card["revision"] = "2"
                    subscription["cursor"]["seq"] = card["revision"]
                    event = dict(jsonrpc="2.0", method="events.changed", params=subscription)
                    connection.sendall(json.dumps(event).encode() + b"\n")
                    result = dict(project_id="a", operation_id=params["operation_id"], task=card, active=None)
                elif method == "tasks.edit":
                    attempts.append(params["operation_id"])
                    card["revision"] = "2"
                    reply["error"] = dict(code=-32000, message="Request rejected", data=dict(kind="stale_revision"))
                elif method == "tasks.create":
                    attempts.append(params["operation_id"])
                    if failure == "operation_conflict":
                        reply["error"] = dict(code=-32000, message="Request rejected", data=dict(kind=failure))
                    else:
                        return
                elif method == "operations.get":
                    lookups.append(params["operation_id"])
                    if failure == "operation_conflict":
                        result = dict(operation_id=attempts[0], project_id="a",
                                      task=dict(card, title="Existing" if len(lookups) == 1 else "Example"), active=None)
                    elif len(lookups) == 1:
                        reply["error"] = dict(code=-32000, message="Request rejected", data=dict(kind=failure))
                    else:
                        result = dict(operation_id=attempts[0], project_id="a",
                                      task=dict(card, task_id="2", title="Example"), active=None)
                else:
                    raise ValueError(method)
                if "error" not in reply:
                    reply["result"] = result
                connection.sendall(json.dumps(reply).encode() + b"\n")

    def accept():
        while server.fileno() != -1:
            connection, _ = server.accept()
            with connection:
                serve(connection)

    threading.Thread(target=accept, daemon=True).start()
    window = open_project(stack, "Main", project)

    def keys(*names):
        xdo("key", "--delay", "140", *names)
        time.sleep(0.7)

    keys("ctrl+alt+shift+j")
    if dual:
        keys("Tab", "Tab", "Return")
    elif english:
        click(1150, 163)
    else:
        keys("Tab", "Return")
    time.sleep(1)
    focus(window)
    if preparation:
        capture("card")
        if failure == "reservation":
            keys(*["Tab"] * 8, "Return")
            keys("shift+Tab", "Return")
            capture("plan")
            assert len(attempts) == 1 and attempts[0]["task_id"] == "7", attempts
        else:
            keys(*["Tab"] * 7, "Return")
            capture("queue")
            if failure in ("message-claim", "message-late"):
                if failure == "message-late":
                    keys("shift+Tab", "Return")
                time.sleep(1.0)
                capture("messages")
                assert message_calls == (["messages.list"] if failure == "message-late" else []), message_calls
            assert not attempts
        print("PASS preparation contract", failure)
        return
    if lease:
        keys(*["Tab"] * 7, "Return", "shift+Tab", "Return")
        time.sleep(1.0)
        capture("automatic")
        assert len(reads) == (3 if failure == "lease-denied" else 2), reads
        if failure == "lease-denied":
            keys(*["Tab"] * 4, "Return")
            capture("manual")
            assert len(reads) == 4, reads
        click(1110, 420)
        xdo("type", "--delay", "45", "Fresh message")
        keys("Return")
        if not restricted:
            wait_for(lambda: attempts, "fresh message action")
            assert len(attempts) == 1 and attempts[0]["action"] == "messages.enqueue"
        else:
            assert not attempts
        print("PASS bounded message reconciliation", failure, len(reads))
        return
    if failure == "review-status":
        snapshot = state["snapshot"]
        capture("needs-review")
        for sequence, status in enumerate(["accepted", "deferred", "needs_review"], 2):
            card.update(status=status, revision=str(sequence))
            snapshot["cursor"]["seq"] = str(sequence)
            event = dict(jsonrpc="2.0", method="events.changed", params=snapshot)
            state["connection"].sendall(json.dumps(event).encode() + b"\n")
            capture(status)
        assert not attempts and not edits
    elif failure in ("visit", "replace"):
        keys(*["Tab"] * 5, "Return")
        capture("copies")
        if failure == "replace":
            copy.rename(copy.with_name("old"))
            copy.mkdir()
        windows = xdo("search", "--onlyvisible", "--class", ".*").splitlines()
        keys(*["Tab"] * 7, "Return")
        time.sleep(2)
        capture("visit-result")
        opened = xdo("search", "--onlyvisible", "--class", ".*").splitlines()
        assert bool(set(opened) - set(windows)) == (failure == "visit"), opened
    elif failure == "step":
        keys(*["Tab"] * 6, "Return")
        xdo("type", "missing")
        capture("other-project")
        keys("ctrl+a")
        xdo("type", "repo")
        capture("project")
        keys("Tab", "Return")
        capture("step")
        assert not attempts and not edits
    elif dual or failure == "queue-edge":
        keys(*["Tab"] * 7, "Return", "shift+Tab", "Return")
        keys("Tab", "Tab")
        xdo("type", "--delay", "45", "Local queue continuation")
        keys("Tab", "shift+Tab")
        if dual:
            keys("Tab", "Tab", "Tab")
            xdo("type", "--delay", "45", "Independent message text")
        capture("draft")
        assert not attempts
        snapshot = state["snapshot"]
        if dual:
            writable = card["allowed_actions"]
            def rights(sequence, allowed):
                card["allowed_actions"] = allowed
                snapshot["cursor"]["seq"] = str(sequence)
                event = dict(jsonrpc="2.0", method="events.changed", params=snapshot)
                state["connection"].sendall(json.dumps(event).encode() + b"\n")

            rights(2, ["messages.list"])
            capture("busy")
            rights(3, writable)
            capture("released")
            assert len(reads) == 3, reads
            rights(4, ["messages.list"])
            for _ in range(50):
                if len(reads) == 4:
                    break
                time.sleep(0.02)
            assert len(reads) == 4, reads
            rights(5, writable)
            time.sleep(0.8)
            rights(6, list(reversed(writable)))
            capture("late")
            assert len(reads) == 5 and not attempts, (reads, attempts)

        card.update(revision="3" if dual else "2", allowed_actions=["tasks.edit"] + (["messages.list"] if dual else []))
        snapshot["results"].append(dict(task_id="1", run=32, step=32, state="completed"))
        snapshot["cursor"]["seq"] = "7" if dual else card["revision"]
        event = dict(jsonrpc="2.0", method="events.changed", params=snapshot)
        state["connection"].sendall(json.dumps(event).encode() + b"\n")
        capture("changed")
        keys("Escape", "shift+Tab", "Return")
        capture("reopen")
        keys("Tab", "Tab", "Tab", "Return")
        keys("Escape", "Escape", "Tab", "ctrl+v")
        capture("paste")
        assert not attempts and not edits
    elif failure == "edge":
        keys("Tab", "Return")
        xdo("type", "--delay", "45", "Local resume here")
        card.update(revision="2", allowed_actions=["tasks.edit"])
        snapshot = state["snapshot"]
        snapshot["results"].append(dict(task_id="1", run=32, step=32, state="completed"))
        snapshot["cursor"]["seq"] = "2"
        event = dict(jsonrpc="2.0", method="events.changed", params=snapshot)
        state["connection"].sendall(json.dumps(event).encode() + b"\n")
        capture("limit-change")
        keys("shift+Tab", "Return")
        capture("limit-compare")
        keys("shift+Tab", "shift+Tab", "Return")
        capture("limit-keep")
        keys("Escape", "Tab", "Return")
        capture("limit-reopen")
        keys("shift+Tab", "shift+Tab", "Return")
        keys("Escape", "Tab", "ctrl+v")
        capture("limit-paste")
        assert not attempts and not edits
    elif count:
        keys("Tab", "Return")
        capture("opened")
        keys("Escape")
        capture("escaped")
        keys("Tab", "Return")
        if count == 31:
            keys("Escape")
            capture("escaped-again")
        else:
            keys("shift+Tab", "Return")
            capture("options")
            keys("Tab", "ctrl+a")
            xdo("type", "--delay", "70", "beta")
            keys("Return")
            capture("edited")
            assert len(edits) == 1 and edits[0]["options"] == dict(options, model="beta"), edits
        assert not attempts
    elif failure in ("stale_revision", "legacy", "partial"):
        keys("shift+Tab", "Return")
        keys("ctrl+a")
        xdo("type", "--delay", "70", "Local")
        keys("Return")
        time.sleep(2)
        keys("shift+Tab", "Return")
        capture("stale-compare")
        if failure != "stale_revision":
            keys("shift+Tab", "shift+Tab", "Return")
            keys("Tab", "Return")
            capture("reload")
            keys("Escape")
            capture("back")
        assert card["revision"] == "2" and len(attempts) == 1 and not lookups
    else:
        keys("Tab", "Tab", "Tab", "Return")
        xdo("type", "--delay", "70", "Example")
        keys("Tab")
        xdo("type", "--delay", "70", "Original")
        def draft_pixels():
            pixels = screen()
            return b"".join(pixels[(y*1400+1060)*4:(y*1400+1120)*4] for y in range(188, 221))
        keys("Tab")
        capture("original")
        original = draft_pixels()
        keys("Return")
        time.sleep(3)
        capture("after-loss")
        keys("Escape")
        keys("ctrl+alt+shift+j")
        keys("ctrl+alt+shift+j")
        capture("after-reopen")
        assert len(attempts) == 1
        if failure == "operation_conflict":
            assert not lookups
            for index in range(2):
                keys("Tab", "Return")
                capture(f"other-receipt-{index}")
                assert lookups == attempts * (index + 1)
            keys("Tab", "Tab", "Return")
            keys("Tab", "Tab", "Tab", "Return")
            capture("retained")
            assert draft_pixels() == original and len(set(original)) > 20
        else:
            keys("Tab", "Return")
            assert lookups == attempts * 2
        capture("resolved")
        assert len(attempts) == 1
    print("PASS recovery without resubmission", failure)


def queue_proxy(stack, data, on_decision, trace=None, connection=None):
    if connection is None:
        connection = {}
    probe = os.getenv("F04_PROBE")
    import socket
    import threading

    endpoint = Path("/tmp/queue-client/data/agent-hub/run/ferron.sock")
    endpoint.parent.mkdir(parents=True)
    for folder in endpoint.parents:
        if folder == Path("/tmp"):
            break
        folder.chmod(0o700)
    listener = stack.enter_context(socket.socket(socket.AF_UNIX))
    listener.bind(str(endpoint))
    endpoint.chmod(0o600)
    listener.listen()
    writes, checks, stops, decisions = [], [], [], []

    archive = os.getenv("F03_LIVE_QUEUE") == "archive-receipt"
    drop_method = {"archive-receipt": "tasks.archive", "decision-receipt": "approvals.respond"}.get(
        os.getenv("F03_LIVE_QUEUE"), "messages.enqueue")
    if step_case.startswith(("drop-", "unknown-")):
        drop_method = "tasks." + step_case.split("-", 1)[1]
    if probe == "selection-confirm":
        lose_enqueue = (temporary_lookup or edit_after_enqueue or damaged_lookup or (enqueue_case and restart_case)
                        or enqueue_case in ("live", "manual", "foreign", "bad-revision"))
        drop_method = "queue.enqueue" if lose_enqueue else "tasks.start"
    if lost_creation or creation and explain in ("create-lost", "create-busy", "create-lookup", "create-newer"):
        drop_method = "tasks.create"
    if edit_loss and edit_loss not in ("refused", "primary"):
        drop_method = "tasks.edit"
    previews = []
    def proxy():
        while listener.fileno() >= 0:
            with listener.accept()[0] as ide, socket.socket(socket.AF_UNIX) as owner:
                owner.connect(str(data / "run/ferron.sock"))
                buffers = {ide: b"", owner: b""}
                lookup = None
                lost = None
                try:
                    while True:
                        for source in select.select([ide, owner], [], [])[0]:
                            chunk = source.recv(65536)
                            if not chunk:
                                raise EOFError
                            buffers[source] += chunk
                            while b"\n" in buffers[source]:
                                line, buffers[source] = buffers[source].split(b"\n", 1)
                                message = json.loads(line)
                                if source is ide and message.get("method") == "tasks.create" and explain in ("create-race", "create-identical"):
                                    fields = message["params"]
                                    sibling = connection["peer"]("tasks.create", project_id=connection["scope"],
                                        title=fields["title"], prompt=fields["prompt"] if explain == "create-identical" else "Other")
                                    assert sibling["task"]["task_id"] == "3"
                                if source is owner and message.get("result", {}).get("operation_id") and explain == "create-newer" and not connection.get("edited"):
                                    connection["edited"] = True
                                    connection["peer"]("tasks.edit", project_id=connection["scope"], task_id="3",
                                        expected_revision="1", prompt="Other client edited")
                                if source is owner and message.get("result", {}).get("operation_id"):
                                    card = message["result"].get("task", {})
                                    if (explain in ("create-race", "create-identical", "create-existing", "create-equal", "create-lookup")
                                            and card.get("task_id") == "4" and not connection.get("swapped")
                                            and ((not lost_creation and explain != "create-lookup") or lookup == message.get("id"))):
                                        if os.getenv("F04_CHANGE_PROJECT") == "1":
                                            message["result"]["project_id"] = "ab71e52d-294a-4776-90db-5f40078e69fe"
                                        else:
                                            card["task_id"] = "3"
                                        connection["swapped"] = True
                                        line = json.dumps(message).encode()
                                    if edit_loss == "primary" and card.get("revision") == "2" and not lookup:
                                        card["task_id"] = "900"
                                        line = json.dumps(message).encode()
                                if trace is not None:
                                    trace.append((source is ide, message))
                                if source is ide:
                                    if message["method"] == "tasks.preview":
                                        previews.append(message["params"])
                                        if probe == "source":
                                            changed = json.loads(line)
                                            changed["params"]["sources"][0]["command"] = "cargo docs"
                                            line = json.dumps(changed).encode()
                                    if (probe == "selection-confirm" and message["method"] == "tasks.start"
                                            and os.getenv("F04_REFUSAL") in ("busy", "outcome_unknown")):
                                        error = dict(code=-32000, message="Request rejected",
                                                     data=dict(kind=os.environ["F04_REFUSAL"]))
                                        refusal = dict(jsonrpc="2.0", id=message["id"], error=error)
                                        trace.append((False, refusal))
                                        ide.sendall(json.dumps(refusal).encode() + b"\n")
                                        continue
                                    if edit_loss == "refused" and message["method"] == "tasks.edit":
                                        changed = json.loads(line)
                                        changed["params"]["expected_revision"] = "900"
                                        line = json.dumps(changed).encode()
                                    if message["method"] == "queue.enqueue":
                                        connection["operation"] = message["params"]["operation_id"]
                                        if enqueue_case == "stale":
                                            connection.pop("edit_before_write")()
                                    if message["method"] == drop_method:
                                        if not writes:
                                            lost = message["id"]
                                        writes.append(message["params"]["operation_id"])
                                    if message["method"] in ("approvals.respond", "questions.respond"):
                                        decisions.append(message["params"])
                                        on_decision()
                                    elif message["method"] == "tasks.stop":
                                        stops.append(message["params"])
                                    elif message["method"] == "operations.get":
                                        lookup = message["id"]
                                        checks.append(message["params"]["operation_id"])
                                        if panel_case in ("direct-found", "direct-unknown", "direct-foreign"):
                                            reply = dict(jsonrpc="2.0", id=lookup)
                                            if panel_case == "direct-unknown":
                                                reply["error"] = dict(code=-32000, message="Request rejected", data=dict(kind="outcome_unknown"))
                                            else:
                                                start = next(frame["params"] for out, frame in trace if out and frame.get("method") == "tasks.start")
                                                card = next(card for out, frame in trace if not out for card in frame.get("result", {}).get("tasks", []) if card["task_id"] == start["task_id"])
                                                if panel_case == "direct-foreign":
                                                    card = dict(card, task_id="other")
                                                reply["result"] = dict(message["params"], task=card, active=None)
                                            trace.append((False, reply))
                                            ide.sendall(json.dumps(reply).encode() + b"\n")
                                            continue
                                    if connection.pop("drop", False):
                                        raise EOFError
                                    if message["method"] == "system.hello" and "ceiling" in connection:
                                        message["params"]["max_version"] = connection["ceiling"]
                                        line = json.dumps(message).encode()
                                    owner.sendall(line + b"\n")
                                else:
                                    if connection.get("deny_status") and message.get("result", {}).get("state") == "granted":
                                        connection.pop("deny_status")
                                        del message["result"]
                                        message["error"] = dict(code=-32000, message="Revoked", data=dict(kind="access_denied"))
                                        line = json.dumps(message).encode()
                                    if ((edit_loss and edit_loss != "primary") or explain == "create-busy") and lookup and message.get("id") == lookup and len(checks) <= (2 if edit_loss.endswith("-twice") else 1):
                                        assert message["result"]["operation_id"] == writes[0]
                                        kind = edit_loss.split("-")[0] or "busy"
                                        if kind in ("revision", "task_id"):
                                            message["result"]["task"][kind] = "900"
                                        elif kind != "ok":
                                            message = dict(jsonrpc="2.0", id=lookup, error=dict(
                                                code=-32000, message="Temporary", data=dict(kind=kind)))
                                        line = json.dumps(message).encode()
                                    if temporary_lookup and lookup and message.get("id") == lookup and len(checks) <= bad_lookups:
                                        kind = enqueue_case.split("-")[2]
                                        del message["result"]
                                        message["error"] = dict(code=-32000, message="Lookup failed", data=dict(kind=kind))
                                        line = json.dumps(message).encode()
                                    if lookup and message.get("id") == lookup and len(checks) == 1 and panel_case == "restart-drop":
                                        raise EOFError
                                    if lookup and message.get("id") == lookup and len(checks) == 1 and (enqueue_case == "restart-again" or panel_case in (
                                            "restart-unknown", "restart-again", "restart-refuse", "restart-swap")):
                                        kind = "outcome_unknown" if panel_case == "restart-unknown" else "access_denied"
                                        del message["result"]
                                        message["error"] = dict(code=-32000, message="Rejected", data=dict(kind=kind))
                                        line = json.dumps(message).encode()
                                    if (damaged_receipt and connection.get("operation")
                                            and message.get("result", {}).get("operation_id") == connection["operation"]
                                            and (message["id"] != lookup or enqueue_case == "receipt-twice")):
                                        if enqueue_case.startswith("receipt-project"):
                                            message["result"]["project_id"] = "other"
                                        else:
                                            message["result"]["task"]["task_id" if enqueue_case == "receipt-task" else "revision"] = "900"
                                        line = json.dumps(message).encode()
                                    if (lookup and lookup == message.get("id") and (
                                            enqueue_case in ("foreign", "bad-revision")
                                            or (damaged_lookup and len(checks) <= bad_lookups))):
                                        card = message["result"]["task"]
                                        if enqueue_case == "foreign" or "-task" in enqueue_case:
                                            card["task_id"] = "other"
                                        else:
                                            card["revision"] = "900"
                                        line = json.dumps(message).encode()
                                    if archive and lookup and message.get("id") == lookup and len(checks) <= 2:
                                        assert message["result"]["task"]["archived"]
                                        message["result"]["task"]["archived"] = False
                                        line = json.dumps(message).encode()
                                    if connection.get("transition") and connection.get("operation") and message.get("result", {}).get("operation_id") == connection.get("operation"):
                                        connection.pop("transition")(message["result"])
                                    if lost and message.get("id") == lost:
                                        assert message["result"]["operation_id"] == writes[0]
                                        if (step_case.startswith("unknown-") or enqueue_case.startswith("manual-bad-")
                                                or (edit_after_enqueue and "live" not in enqueue_case)
                                                or enqueue_case in ("manual", "foreign", "bad-revision")):
                                            message = dict(jsonrpc="2.0", id=lost, error=dict(
                                                code=-32000, message="Request rejected", data=dict(kind="outcome_unknown")))
                                            line = json.dumps(message).encode()
                                            lost = None
                                        else:
                                            if restart_case:
                                                connection["restart"]()
                                            raise EOFError
                                    if os.getenv("F03_LIVE_QUEUE") == "preflight":
                                        # The release owner has no barrier before numbering a run.
                                        # Keep the live token and revision, hide only its number.
                                        view = message.get("params", message.get("result"))
                                        if isinstance(view, dict) and isinstance(view.get("active"), list):
                                            for active in view["active"]:
                                                active["run"] = None
                                            line = json.dumps(message).encode()
                                    payload = message.get("params", message.get("result", {}))
                                    if enqueue_case == "restricted" or connection.get("restrict"):
                                        for card in payload.get("tasks", []):
                                            if "queue.enqueue" in card.get("allowed_actions", []):
                                                card["allowed_actions"].remove("queue.enqueue")
                                                line = json.dumps(message).encode()
                                    result = message.get("result")
                                    if probe and isinstance(result, dict):
                                        if "capabilities" in result and enqueue_case == "without-enqueue":
                                            result["capabilities"].remove("context.enqueue")
                                        if "capabilities" in result and panel_case.startswith("without-"):
                                            result["capabilities"].remove("context." + panel_case.removeprefix("without-"))
                                        if "isolate_new_tasks" in result:
                                            count = sum(out and frame.get("method") == "projects.rules" for out, frame in trace)
                                            if count == 1 and probe == "rules":
                                                result["rules_revision"] = "999"
                                            if count == 2:
                                                if probe == "rules-project":
                                                    result["project_id"] = "other"
                                                if probe == "rules-wrong":
                                                    del message["result"]
                                                    message["error"] = dict(code=-32000, message="Request rejected", data=dict(kind="wrong_project"))
                                                if probe == "isolate":
                                                    result["isolate_new_tasks"] = True
                                                if probe == "policy":
                                                    result.update(enabled=True, text="Different rules")
                                                if probe in ("selection-change", "selection-edit"):
                                                    time.sleep(1.7)
                                                if probe == "late":
                                                    time.sleep(1)
                                        if "context" in result:
                                            if probe == "access-extra":
                                                result["context"]["verification"]["display_label"] = "checks"
                                                result["context"]["access"]["display_label"] = "fixture"
                                            if probe in ("verification", "workflow"):
                                                mode = "disabled" if probe == "workflow" else "configured"
                                                result["context"]["verification"].update(
                                                    mode=mode, checks=[] if mode == "disabled" else ["cargo test"])
                                            if probe in ("instructions", "rules-instructions"):
                                                original = result["prompt"]
                                                result["prompt"] = original.replace("Original", "Modified", 1)
                                                assert original != result["prompt"]
                                                result["context"]["prompt_sha256"] = hashlib.sha256(result["prompt"].encode()).hexdigest()
                                            if probe == "preview-wrong" and len(previews) == 1:
                                                del message["result"]
                                                message["error"] = dict(code=-32000, message="Request rejected", data=dict(kind="wrong_project"))
                                            if probe == "checkout" and len(previews) == 1:
                                                result["context"]["target"]["actual_root"] = "/another/repo"
                                            if probe == "options":
                                                result.update(model="unexpected", provider="other", policy="wrong")
                                                result["context"]["options"]["model"] = "changed"
                                            if probe == "final-rules":
                                                result["context"]["rules"].update(enabled=True, text="Different rules")
                                            if probe in ("limit_exceeded", "stale_rules"):
                                                del message["result"]
                                                message["error"] = {"code": -32000, "message": "Request rejected", "data": {"kind": probe}}
                                        line = json.dumps(message, ensure_ascii=False).encode()
                                    ide.sendall(line + b"\n")
                except (OSError, EOFError):
                    continue

    threading.Thread(target=proxy, daemon=True).start()
    return writes, checks, stops, decisions, previews


class TelegramStand:
    def __init__(self, stack, env):
        self.owner = stack.enter_context(subprocess.Popen(
            [hub, "--service"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            env=dict(env, AGENT_HUB_G03="console"), bufsize=0,
        ))
        stack.callback(self.owner.terminate)
        self.events = []
        self.history = []
        self.wait("ready")
        stack.callback(self.stop, env)

    def stop(self, env):
        subprocess.run([hub, "--stop-idle-service"], check=True, env=env, timeout=10)
        assert self.owner.wait(timeout=10) == 0

    def send(self, command):
        self.owner.stdin.write((command + "\n").encode())

    def wait(self, name, matches=lambda event: True):
        end = time.monotonic() + 12
        stream = self.owner.stdout
        while True:
            for index, event in enumerate(self.events):
                if event["event"] == name and matches(event):
                    return self.events.pop(index)
            remaining = end - time.monotonic()
            if remaining <= 0 or not select.select([stream], [], [], remaining)[0]:
                print("G03 timeout", name, self.history, "pending", self.events, flush=True)
                capture("telegram-timeout")
                raise AssertionError(name)
            line = stream.readline()
            assert line, "G03 console unavailable"
            if line.startswith(b"G03 "):
                event = json.loads(line[4:])
                assert event["event"] != "error", event
                self.events.append(event)
                self.history.append((event["event"], event.get("id")))


def ipc_caller(stack, data):
    import socket
    import uuid

    connection = stack.enter_context(socket.socket(socket.AF_UNIX))
    connection.settimeout(8)
    connection.connect(str(data / "run/ferron.sock"))
    stream = stack.enter_context(connection.makefile("rb"))

    def call(method, **params):
        identifier = str(uuid.uuid4())
        if method in ("tasks.create", "tasks.edit", "access.request"):
            params["operation_id"] = str(uuid.uuid4())
        request = dict(jsonrpc="2.0", method=method, id=identifier, params=params)
        connection.sendall(json.dumps(request).encode() + b"\n")
        while True:
            reply = json.loads(stream.readline())
            if reply.get("method") == "events.changed":
                continue
            assert reply.get("id") == identifier and "result" in reply, method
            return reply["result"]

    return call


def seed_draft(stack, env, data, project):
    # The fixture only accepts creation under default rules. Set policy with the owner stopped.
    process = launch(stack, [hub], env)
    desktop = open_desktop_window()
    time.sleep(1.3)
    with ExitStack() as client:
        call = ipc_caller(client, data)
        call("system.hello", client="ferron", min_version="1.0", max_version="1.1")
        request = call("access.request", root=str(project), actions=["tasks.read", "tasks.write"])
        time.sleep(0.8)
        click(180, permissions(desktop, "seed-consent", ["pending"])[0])
        time.sleep(0.8)
        grant = call("access.status", request_id=request["request_id"])
        assert grant["state"] == "granted"
        call("events.subscribe", project_id=grant["project_id"])
        call("tasks.create", project_id=grant["project_id"], title="Example", prompt="Original")
    focus(desktop)
    click(679, 23)
    assert process.wait(timeout=10) == 0
    subprocess.run([hub, "--stop-idle-service"], check=True, env=env, timeout=10)


def git_trace(stack, data):
    import socket
    import threading

    upstream = data / "run/ferron.sock"
    trace_home = profile / "trace"
    trace_home.mkdir(mode=0o700)
    (trace_home / "git-stand").touch()
    endpoint = trace_home / "data/agent-hub/run/ferron.sock"
    endpoint.parent.mkdir(mode=0o700,parents=True)
    listener = stack.enter_context(socket.socket(socket.AF_UNIX))
    listener.bind(str(endpoint))
    endpoint.chmod(0o600)
    listener.listen(10)
    requests, responses = [], {}

    def relay(front):
        with front, socket.socket(socket.AF_UNIX) as back:
            back.connect(str(upstream))
            buffers = {front: b"", back: b""}
            calls = {}
            try:
                while True:
                    for side in select.select([front, back], [], [])[0]:
                        chunk = side.recv(131072)
                        if not chunk:
                            return
                        buffers[side] += chunk
                        while b"\n" in buffers[side]:
                            line, buffers[side] = buffers[side].split(b"\n", 1)
                            frame = json.loads(line)
                            if side is front:
                                calls[frame["id"]] = frame["method"]
                                requests.append(frame)
                            elif "id" in frame and "result" in frame:
                                responses[calls[frame["id"]]] = frame["result"]
                            with Path("/screens/trace.jsonl").open("a") as log:
                                log.write(json.dumps(dict(outgoing=side is front, frame=frame), ensure_ascii=False) + "\n")
                            if side is back and "id" in frame and "result" in frame:
                                method = calls[frame["id"]]
                                fault = os.getenv("F04_GIT_FAULT")
                                variant = os.getenv("F04_GIT_STATE")
                                if variant == "dequeued" and method == "queue.enqueue" and os.getenv("F04_DELAY_ACK"):
                                    wait_for(lambda: Path("/screens/release").exists(), "dequeued before ack", timeout=45)
                                if variant == "badack" and method in ("tasks.start", "queue.enqueue"):
                                    line = json.dumps({**frame, "result": {**frame["result"], "project_id": "foreign"}}).encode()
                                    print("Rejected acknowledgement", method, flush=True)
                                if os.getenv("F04_LOST_EFFECT") and method == "operations.get" and ("tasks.start" in responses or "queue.enqueue" in responses):
                                    line = json.dumps(dict(jsonrpc="2.0", id=frame["id"], error=dict(code=-32000, message="Request rejected", data=dict(kind="outcome_unknown")))).encode()
                                    print("Missing durable effect", flush=True)
                                if variant == "receipt-busy" and method == "tasks.get" and frame["result"].get("attempts") and not responses.get("first_busy"):
                                    responses["first_busy"] = True
                                    frame.pop("result")
                                    frame["error"] = dict(code=-32000, message="Request rejected", data=dict(kind=os.getenv("F04_ORIGIN_ERROR", "busy")))
                                    line = json.dumps(frame).encode()
                                if variant == "mismatch" and method == "events.subscribe" and frame["result"].get("results"):
                                    attempt, = frame["result"]["results"]
                                    assert attempt["operation_id"] == responses["queue.enqueue"]["operation_id"]
                                    attempt["operation_id"] = "799bbad7-ef9a-4bdb-b972-776b7f50e541"
                                    responses["mismatch"] = True
                                    line = json.dumps(frame).encode()
                                if variant == "forged" and method == "tasks.get" and frame["result"].get("attempts"):
                                    attempt, = frame["result"]["attempts"]
                                    original, = [item["params"] for item in requests if item["method"] == "queue.enqueue"]
                                    assert original["operation_id"] != attempt["operation_id"]
                                    attempt["operation_id"] = original["operation_id"]
                                    responses["forged"] = True
                                    line = json.dumps(frame).encode()
                                if (((variant == "preview-edit" or os.getenv("F04_REFRESH") in ("preview", "unrelated")) and method == "tasks.get" and "git.status" in responses)
                                        or ((variant == "confirm-edit" or os.getenv("F04_REFRESH") == "confirm" or os.getenv("F04_PROFILE") == "confirm") and method == "projects.rules" and "tasks.preview" in responses)):
                                    Path("/screens/held").touch()
                                    wait_for(lambda: Path("/screens/release").exists(), "edited draft")
                                if variant == "legacy" and method == "tasks.get" and frame["result"].get("attempts"):
                                    frame["result"].pop("attempts")
                                    responses["legacy"] = True
                                    line = json.dumps(frame).encode()
                                if method == "projects.rules":
                                    count = sum(item["method"] == method for item in requests)
                                    if os.getenv("F04_RENEW_RULES") and sum(item["method"] == "access.request" for item in requests) > 1:
                                        frame["result"]["rules_revision"] = "3"
                                        line = json.dumps(frame).encode()
                                    if (variant == "rules-early" and count == 2) or (variant == "rules-late" and "git.status" in responses and not responses.get("injected")):
                                        responses["injected"] = True
                                        frame["result"]["rules_revision"] = str(int(frame["result"]["rules_revision"]) + 1)
                                        line = json.dumps(frame).encode()
                                        print("Simulated rule change", flush=True)
                                if fault == method:
                                    print("Dropped", method, frame["result"]["operation_id"], flush=True)
                                    return
                                if (method, variant) in (("operations.get", "evicted"), ("git.status", "status-gone")):
                                    frame.pop("result")
                                    frame["error"] = {"code": -32000, "message": "Request rejected",
                                                      "data": {"kind": "outcome_unknown", "reason": "result_evicted"}}
                                    line = json.dumps(frame).encode()
                                    print("Injected result_evicted", flush=True)
                                if method == "operations.get" and os.getenv("F04_BAD_REVISION") and "queue.enqueue" in responses and frame["result"]["operation_id"] == responses["queue.enqueue"]["operation_id"]:
                                    card = frame["result"]["task"]
                                    print("Rejected revision probe", card["revision"], flush=True)
                                    card["revision"] = str(int(card["revision"]) - 1)
                                    line = json.dumps(frame).encode()
                                if fault == "absent-action" and method in ("tasks.get", "events.subscribe"):
                                    result = frame["result"]
                                    for card in result.get("tasks", [result.get("task")]):
                                        if card and "tasks.preview" in card.get("allowed_actions", []):
                                            card["allowed_actions"].remove("tasks.preview")
                                    line = json.dumps(frame).encode()
                            if side is front and frame.get("method") in ("tasks.start", "queue.enqueue") and os.getenv("F04_GIT_STATE") in ("capacity","refusal"):
                                kind = os.getenv("F04_REFUSAL_KIND", "access_denied") if frame["method"] == "tasks.start" else "limit_exceeded"
                                rejected = dict(jsonrpc="2.0", id=frame["id"], error=dict(code=-32000,message="Request rejected",data=dict(kind=kind)))
                                front.sendall(json.dumps(rejected).encode() + b"\n")
                                continue
                            (back if side is front else front).sendall(line + b"\n")
            except (ConnectionResetError, BrokenPipeError):
                return

    def serve():
        while listener.fileno() >= 0:
            threading.Thread(target=relay, args=(listener.accept()[0],), daemon=True).start()

    threading.Thread(target=serve, daemon=True).start()
    return requests, responses


def write_scenario(stack, env, data):
    assert "AGENT_HUB_FIXTURE" not in env
    project = profile / "repo"
    git_case = os.getenv("F04_GIT")
    if git_case:
        (data / "topics.tasks.json").unlink()
        data.rmdir()
        data.parent.rmdir()
        profile.rmdir()
        subprocess.run(["bash","/opt/scripts/ferron-git-stand.sh",str(profile)],check=True)
        (project / "Main-example.py").write_text("answer = 42\n")
        if os.getenv("F04_GIT_TESTS"):
            (project / "Cargo.toml").write_text("[package]\nname='review'\nversion='1.0.0'\nedition='2021'\n")
            (project / "src").mkdir(exist_ok=True)
            (project / "src/lib.rs").write_text(
                '#[test] fn check_result(){std::fs::write("target/observed-test",std::env::current_dir().unwrap().display().to_string()).unwrap();assert_eq!(1,2); }\n'
            )
            if os.getenv("F04_BUILD_ONLY"):
                broken = 'pub const BROKEN: &str = include_str!("/opt/example/Team Green/private.h");' if os.getenv("F04_RUSTC_PATH") else "pub fn broken(){missing();}"
                if os.getenv("F04_RUSTC_PATH") == "extern":
                    broken = "extern crate library;"
                    (project / ".cargo").mkdir(exist_ok=True)
                    (project / ".cargo/config.toml").write_text(
                        '[build]\nrustflags=["--extern", "library=/opt/example/Team Green/liblibrary.rlib"]\n'
                    )
                    subprocess.run(["git", "add", ".cargo/config.toml"], cwd=project, env=env, check=True)
                (project / "src/lib.rs").write_text(broken + "\n")
            if os.getenv("F04_SUBSET") == "history":
                (project / "src/lib.rs").write_text(
                    '#[test] fn check_result(){if !std::path::Path::new("target/round-b").exists(){'
                    'std::fs::write("target/observed-test",std::env::current_dir().unwrap().display().to_string()).unwrap();assert!(false);}}\n'
                    '#[test] fn z_omit(){std::fs::write("target/unselected","x").unwrap();'
                    'assert!(!std::path::Path::new("target/round-b").exists());}\n'
                )
            elif os.getenv("F04_SUBSET"):
                with (project / "src/lib.rs").open("a") as source:
                    source.write('#[test] fn z_omit(){std::fs::write("target/unselected","x").unwrap();assert!(false); }\n')
            code = project / "src/lib.rs"
            if os.getenv("F04_GIT_STATE") == "masked":
                code.write_text(code.read_text().replace("fn check_result()", "fn tokenizes()"))
            if os.getenv("F04_GIT_STATE") == "frames":
                code.write_text(code.read_text().replace("assert_eq!(1,2)", r'println!("at src/lib.rs:3\nat src/lib.rs:4"); assert_eq!(1,2)'))
            if os.getenv("F04_GIT_STATE") == "compiler":
                code.write_text(code.read_text().replace("assert_eq!(1,2)", r'println!("clang -I/home/example/sdk/include\nincluded from </opt/example/tool.h>\nclang -o/tmp/example/product.o\nclang -include/opt/example/prefix.h\nrustc @/home/example/build.rsp\nld -Wl,-rpath,/opt/example/lib\nsrc/module.c:4\nerror: cannot open `/opt/example/backtick.h`"); assert_eq!(1,2)'))
            if os.getenv("F04_GIT_STATE") == "longline":
                code.write_text(code.read_text().replace("assert_eq!(1,2)", 'println!("{}", "a".repeat(5000)); assert_eq!(1,2)'))
            (project / ".gitignore").open("a").write("\ntarget/\nCargo.lock\n")
            subprocess.run(["git","add","Cargo.toml","src/lib.rs",".gitignore"],cwd=project,env=env,check=True)
        if os.getenv("F04_GIT_FILES"):
            size = {"limit": 16120, "near": 15780, "oversize": 16500}.get(os.getenv("F04_GIT_STATE"))
            neighbor_name = "NeighborEvicted.py" if os.getenv("F04_GIT_STATE") == "changed" else "Neighbor.py"
            (project / neighbor_name).write_text("x" * size if size else "another = 43\n")
            subprocess.run(["git","add",neighbor_name],cwd=project,env=env,check=True)
        subprocess.run(["git","add","Main-example.py"],cwd=project,env=env,check=True)
        subprocess.run(["git","-c","user.name=Test","-c","user.email=test@example.invalid","commit","-qm","fixture"],cwd=project,env=env,check=True)
        subprocess.run(["git","push","origin","main"],cwd=project,env=env,check=True)
        env["GIT_ALLOW_PROTOCOL"]="file"
    else:
        project.mkdir()
    probe = os.getenv("F04_PROBE")
    prefix = ""
    if seed_options or panel_case == "rules" or probe in ("rules-ascii", "rules-utf8", "rules-instructions", "workflow"):
        seed_draft(stack, env, data, project)
        path = data / "topics.tasks.json"
        book = json.loads(path.read_bytes())
        rules = dict(revision=1, enabled=True, text="Known rule")
        prefix = "Правила проекта · редакция 1 (включены):\nKnown rule\nПодготовка Git выключена\n\n"
        if probe == "workflow":
            rules["workflow"] = dict(command="cargo test")
        if seed_options:
            options = dict(model="", mode="", effort="")
            name = panel_case.removeprefix("options-")
            if name in options:
                options[name] = {"model": "test-model", "mode": "plan", "effort": "high"}[name]
            book["tasks"][-1]["options"] = options
        else:
            book["project_rules"] = [dict(project=str(project), rules=rules)]
        path.write_text(json.dumps(book))
    if failure := os.environ.get("F03_RECOVERY"):
        return recovery_scenario(stack, data, project, failure)
    telegram = os.getenv("F03_LIVE_QUEUE") in ("telegram", "ide-first", "telegram-race", "slots")
    if telegram:
        stand = TelegramStand(stack, env)
    observer = None
    if probe == "selection-confirm" and Path("/opt/fixture-owner").exists():
        observer = launch(stack, ["/opt/fixture-owner", "--service"], env)
        wait_for(lambda: (data / "run/ferron.sock").exists(), "isolated fixture owner")
    desktop_program = "/opt/fixture-owner" if observer else hub
    if restart_case:
        original = launch(stack, [hub, "--service"], env)
        wait_for(lambda: (data / "run/ferron.sock").is_socket(), "first owner")
    if git_case:
        git_owner = launch(stack, [hub, "--service"], env)
        wait_for(lambda: (data / "run/ferron.sock").is_socket(), "Git owner")
    desktop_process = launch(stack, [desktop_program], env)
    desktop = open_desktop_window()
    if git_case:
        time.sleep(2)
        frames, replies = git_trace(stack, data)
    time.sleep(1.3)
    connection = {}
    if explain in ("create-race", "create-identical", "create-newer"):
        peer = ipc_caller(stack, data)
        peer("system.hello", client="ferron", min_version="1.0", max_version="1.1")
        req = peer("access.request", root=str(project), actions=["tasks.read", "tasks.write"])
        time.sleep(1)
        click(180, permissions(desktop, "peer-consent", ["pending"])[0])
        time.sleep(1)
        scope_peer=peer("access.status", request_id=req["request_id"])["project_id"]
        peer("events.subscribe", project_id=scope_peer)
        connection["peer"]=peer
        connection["scope"]=scope_peer
    if panel_case == "legacy":
        connection["ceiling"] = "1.2"
    if restart_case:
        def restart():
            desktop_process.terminate()
            desktop_process.wait(timeout=6)
            original.kill()
            original.wait(timeout=6)
            if panel_case == "restart-replaced" or enqueue_case == "restart-replaced":
                project.rename(profile / "old")
                project.mkdir()
            replacement = launch(stack, [hub, "--service"], env)
            time.sleep(1.7)
            assert replacement.poll() is None
            launch(stack, [hub], env)
            time.sleep(1.5)
            connection["ready"] = True
        connection["restart"] = restart
    trace = [] if os.getenv("F03_LIVE_QUEUE") == "context" or git_case else None
    step_trace = [] if step_case else trace
    previews = []
    if os.getenv("F03_LIVE_QUEUE"):
        writes, checks, stops, decisions, previews = queue_proxy(stack, data, lambda: stand.send(press) if queues == "telegram-race" else None, step_trace, connection)
    window = open_project(stack, "Main", project)

    def keys(*names):
        xdo("key", "--delay", "65" if os.getenv("F03_LIVE_QUEUE") else "130", *names)
        time.sleep(0.4)

    def type_text(text):
        xdo("type", "--delay", "40", text)
        time.sleep(0.25)

    def task():
        return json.loads((data / "topics.tasks.json").read_bytes())["tasks"][-1]

    selection_case = (probe or "").startswith("selection-")
    if selection_case:
        if probe == "selection-neighbor":
            neighbor = profile / "other" / "repo"
            neighbor.mkdir(parents=True)
            other = open_project(stack, "Other", neighbor)
            focus(other)
            keys("ctrl+a")
            type_text("other = 93")
            keys("ctrl+a")
            capture("neighbor")
            focus(window)
        keys("ctrl+a")
        original_file = (project / "Main-example.py").read_text()
        saved = probe in ("selection-saved", "selection-part", "selection-line",
                          "selection-multi", "selection-ru", "selection-form")
        saved = saved or explain == "saved" or bool(edit_loss)
        expected_text = original_file if saved else "draft = 71"
        if probe == "selection-part":
            keys("ctrl+Home", "shift+Right", "shift+Right", "shift+Right")
            expected_text = "ans"
        elif probe == "selection-line":
            keys("ctrl+Home", "shift+End")
            expected_text = original_file.rstrip("\n")
        elif not saved:
            if intent == "symbol":
                expected_text = "def example(): return 71"
            type_text(expected_text)
            if intent in ("line", "symbol"):
                keys("Home", "Right", "Right", "Right", "Right", "Right")
            else:
                keys("ctrl+a")
        capture("editor")
    keys("ctrl+alt+shift+j")
    capture("write-request")
    queues = None if trace is not None or step_case else os.environ.get("F03_LIVE_QUEUE")
    decision = telegram or queues in ("allow", "deny", "decision-receipt", "questions", "race", "answer-revision", "windows")
    if decision:
        keys("Tab", "Tab", "Tab", "Return")
    elif queues:
        keys("Tab", "Tab", "Return")
    elif english:
        click(1150, 163)
    else:
        keys("Tab", "Return")
    capture("write-wait")
    time.sleep(0.7)
    click(180, permissions(desktop, "write-consent", ["granted", "pending"] if "peer" in connection else ["pending"])[-1])
    time.sleep(1)
    focus(window)
    if creation and (os.getenv("F04_GIT") or os.getenv("F04_LENGTH")):
        listing = "6ec06531ba0249ca" if english else "e991655e2e1509c5"
        wait_for(lambda: hashlib.sha256(panel_rows(108, 158)).hexdigest()[:16] == listing,
                 "task list after write consent")
    capture("write-list")
    if creation:
        def requests(method):
            return [frame["params"] for out, frame in trace if out and frame.get("method") == method]

        def evidence():
            if Path("/screens").is_dir():
                Path("/screens/trace.jsonl").write_text("".join(
                    json.dumps(dict(outgoing=out, frame=frame), ensure_ascii=False) + "\n"
                    for out, frame in trace))

        prior = explain in ("create-existing", "create-equal", "create-lookup")
        if prior:
            keys("Tab", "Tab", "Tab", "Return")
            type_text("New example" if explain == "create-equal" else "Prior task")
            keys("Tab")
            type_text("Original")
            keys("Tab", "Return")
            time.sleep(1)
            capture("prior-task")
            assert str(task()["id"]) == "3"
            keys("Escape")
            trace.clear()
            writes.clear()
            checks.clear()
        if os.getenv("F04_LENGTH_MENU"):
            xdo("mousemove", "185", "141", "click", "3")
            capture("editor-menu")
            click(330, menu_position)
        elif os.getenv("F04_ALT_ENTER"):
            click(555, 145)
            keys("ctrl+a", "alt+Return")
            time.sleep(1)
            capture("editor-actions")
            if os.getenv("F04_ALT_LSP"):
                assert (project / "codeAction").exists()
                keys("Down")
            keys("Return")
            time.sleep(0.5)
        else:
            keys("ctrl+shift+a")
            time.sleep(0.6)
            type_text("agent hub " + palette_command)
            keys("Return")
        if os.getenv("F04_GIT") or os.getenv("F04_LENGTH"):
            oversized = int(os.getenv("F04_LENGTH", "0")) > 16384
            labels = (("99cad3c289ba5aee", "9b7fba38fc5b756a") if oversized
                      else ("100906b24bba7938", "a47c82ae4be7ca18"))
            wait_for(lambda: hashlib.sha256(panel_rows(108, 158)).hexdigest()[:16] == labels[0 if english else 1],
                     "selection limit or target chooser before keyboard input")
        capture("target-choice")
        if size := os.getenv("F04_LENGTH"):
            assert len(original_file.encode()) == int(size)
            assert not requests("tasks.create") and not previews
            print("PASS local selection", size)
            return
        assert not requests("tasks.create") and not previews
        keys("Tab", "Tab", "Tab", "Tab", "Return")
        capture("target-form")
        if explain in ("create-untouched", "create-changed", "create-scope", "create-resubmit"):
            initial = panel_rows(205, 295)
            template = panel_rows(282, 297, 1066, 1132)
            if explain != "create-untouched":
                type_text("Local refactoring")
                keys("Tab", "ctrl+a")
                type_text("Local edits")
                capture("first-edited")
            first = panel_rows(282, 297, 1066, 1132)
            for name in ("tests", "refactoring"):
                keys("Escape", "ctrl+shift+a")
                time.sleep(0.6)
                type_text("agent hub " + name)
                capture(name + "-palette")
                keys("Return")
                capture(name + "-choice")
                keys("Tab", "Tab", "Tab", "Tab", "Return")
                capture(name + "-form")
                evidence()
                if name == "tests":
                    assert initial != panel_rows(205, 295)
                else:
                    assert first == panel_rows(282, 297, 1066, 1132)
            if explain == "create-resubmit":
                keys("ctrl+a")
                type_text("Second title")
                keys("Tab", "ctrl+a")
                type_text("Second version")
                keys("Tab", "Return")
                time.sleep(2)
                capture("second-created")
                assert task()["prompt"] == "Second version"
                keys("Escape", "ctrl+shift+a")
                time.sleep(0.6)
                type_text("agent hub refactoring")
                keys("Return", "Tab", "Tab", "Tab", "Tab", "Return")
                capture("reopened")
                evidence()
                assert template == panel_rows(282, 297, 1066, 1132)
                assert len(requests("tasks.create")) == 1 and not previews
                print("PASS no replaced draft")
                return
            if explain == "create-scope":
                assert first != template
                keys("Escape", "Tab", "Tab", "Tab", "Return")
                capture("scope-blank")
                assert panel_rows(282, 297, 1066, 1132) not in (first, template)
                for scope in ("range", "file"):
                    keys("Escape")
                    click(555, 145)
                    if scope == "range":
                        keys("ctrl+Home", "shift+Right", "shift+Right", "shift+Right")
                    else:
                        activate_source(window, "Sibling.py")
                        keys("ctrl+a")
                    capture("scope-" + scope)
                    keys("ctrl+shift+a")
                    time.sleep(0.6)
                    type_text("agent hub refactoring")
                    keys("Return", "Tab", "Tab", "Tab", "Tab", "Return")
                    capture("scope-" + scope + "-form")
                    assert panel_rows(282, 297, 1066, 1132) == template
            assert not requests("tasks.create") and not previews
            print("PASS separate task templates and edits")
            return
        type_text("New example")
        keys("Tab", "ctrl+a")
        type_text("Review this function")
        capture("target-edited")
        assert not requests("tasks.create") and not previews
        if git_case:
            keys("Tab", "Tab", "Return")
            time.sleep(1)
            capture("git-access")
            rows = permissions(desktop, "git-grant", ["granted", "pending"])
            click(180, rows[-1])
            time.sleep(2)
            focus(window)
            capture("git-mode")
            variant = os.getenv("F04_GIT_STATE")
            if variant in ("staged", "modified"):
                tracked = project / "Main-example.py"
                saved = tracked.read_bytes()
                tracked.write_text("answer = 99\n")
                if variant == "staged":
                    subprocess.run(["git", "add", tracked.name], cwd=project, env=env, check=True)
            if variant == "dirty":
                (project / "local-note").write_text("local")
            if variant=="kill":
                marker=profile/"fetching"
                delay=profile/"slow"
                delay.write_text(f'#!/bin/sh\ntouch "{marker}"\nsleep 4\nexec git-upload-pack "$@"\n')
                delay.chmod(0o700)
                subprocess.run(["git","config","remote.origin.uploadpack",delay], cwd=project,env=env,check=True)

            keys("Tab")
            if git_case.startswith("shared"):
                keys("Tab")
            keys("Return")
            time.sleep(2)
            fault = os.getenv("F04_GIT_FAULT")

            def restart_and_grant():
                git_owner.kill()
                git_owner.wait(timeout=6)
                desktop_process.terminate()
                desktop_process.wait(timeout=6)
                launch(stack, [hub, "--service"], env)
                time.sleep(1)
                launch(stack, [hub], env)
                replacement = open_desktop_window()
                time.sleep(2)
                focus(window)
                capture("interrupted")
                for name, states in [("project", ["pending"]), ("git", ["granted", "pending"])]:
                    keys("Tab", "Return")
                    time.sleep(2)
                    capture(name + "-access-again")
                    rows = permissions(replacement, name + "-grant-again", states)
                    click(180, rows[-1])
                    time.sleep(3)
                    focus(window)
                    capture(name + "-recovered")

            def recover():
                if variant == "restart":
                    restart_and_grant()
                elif os.getenv("F04_EDIT_BEFORE_LOOKUP"):
                    click(555, 145)
                    keys("ctrl+End")
                    type_text(" changed")
                    time.sleep(0.6)
                    capture("before-lookup")
                    click(1120, 243)
                else:
                    keys("Tab", "Return")
                if variant != "restart":
                    time.sleep(1)
                    rows = permissions(desktop, "git-regrant", ["granted", "granted", "pending"])
                    click(180, rows[-1])
                    time.sleep(3)
                    focus(window)
                capture("git-recovered")
                submitted, = [item["params"] for item in frames if item["method"] == fault]
                if variant == "evicted":
                    checked, = [item["params"] for item in frames if item["method"] == "operations.get"]
                    assert submitted["operation_id"] == checked["operation_id"]
                    keys("Tab", "Return")
                    time.sleep(1)
                    capture("finish-evicted")
                    assert methods().count("operations.get") == 1
                    assert not {"git.preview", "tasks.preview", "git.prepare"}.intersection(methods())
                    print("PASS evicted receipt", checked["operation_id"])
                    return
                receipt = replies["operations.get"]
                if variant == "restart":
                    assert receipt["project_id"] != submitted["project_id"]
                assert submitted["operation_id"] == receipt["operation_id"]
                assert receipt["task"]["task_id"] == "3"
                assert len(task().get("runs", [])) == int(fault in ("tasks.start", "queue.enqueue"))
                if fault == "git.prepare":
                    assert replies["git.status"]["state"] == "Ready"
                if os.getenv("F04_BAD_REVISION"):
                    assert int(receipt["task"]["revision"]) == int(submitted["expected_revision"])
                    previous = sum(item["method"] == "operations.get" for item in frames)
                    keys("Tab", "Return")
                    time.sleep(2)
                    assert sum(item["method"] == "operations.get" for item in frames) == previous + 1
                    assert len(task()["runs"]) == 1
                assert not any("71 changed" in str(item) for item in frames)
                print("PASS recovery check", fault, submitted["operation_id"])

            capture("git-review")
            def methods(): return [q["method"] for q in frames if q["method"]!="access.status"]
            if variant == "rules-early":
                assert not {"operations.get", "tasks.create"}.intersection(methods())
                assert replies.get("injected")
                print("PASS rules before create")
                return
            if variant=="replace":
                project.rename(profile/"old-repo")
                project.mkdir()
                time.sleep(1)
                keys("Tab","Return")
                time.sleep(2)
                capture("replaced")
                print("After change",methods(),flush=True)
                assert methods().count('access.request')==1 and 'operations.get' not in methods()
                assert methods().count('tasks.create')==1 and 'tasks.preview' not in methods()
                print("PASS no recovery on replacement")
                return
            if variant in ("dirty", "staged", "modified"):
                print("Dirty", replies.get("git.preview"), flush=True)
                if variant == "dirty":
                    (project / "local-note").unlink()
                else:
                    tracked.write_bytes(saved)
                    if variant == "staged":
                        subprocess.run(["git", "add", tracked.name], cwd=project, env=env, check=True)
                capture("clean")
                keys("Tab","Return")
                time.sleep(2)
                capture("clean-after")
                print("After clean",methods(),flush=True)
                assert methods().count("git.preview")==2 and methods().count("tasks.create")==1 and "git.prepare" not in methods()
                print("PASS refreshed clean tree")
                return
            if variant=="kill":
                keys("Tab","Return")
                wait_for(marker.exists,"fetch started")
                assert task()["git"]["state"].lower()=="preparing"
                before, = [f["params"] for f in frames if f["method"]=="git.prepare"]
                print("fetch",before,flush=True)
                restart_and_grant()
                assert task()["git"]["state"].lower()=="interrupted"
                print("After grant",methods(),replies.get('git.status'),flush=True)
                assert methods().count("git.prepare")==1 and not task().get('runs')
                assert replies["git.status"]["state"]=="Interrupted"
                assert replies["git.status"]["operation_id"]==before["operation_id"] and replies["git.status"]["project_id"]!=before["project_id"]
                keys("Tab","Return")
                time.sleep(2)
                capture("again")
                print("Refresh",methods(),flush=True)
                assert methods().count("git.preview") == 2 and methods().count("git.prepare") == 1
                assert not task().get("runs")
                print("PASS interrupted and original UUID")
                return
            if fault == "tasks.create":
                recover()
                return
            if fault == "fetch-failed":
                (profile / "origin.git").rename(profile / "holding.git")
            if fault == "moved":
                subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                                "commit", "-qm", "external", "--allow-empty"], cwd=project, env=env, check=True)
            keys("Tab","Return")
            time.sleep(3)
            capture("git-ready")
            if variant == "status-gone":
                assert "operations.get" in methods() and "git.status" in methods()
                keys("Tab", "Return")
                capture("status-exit")
                assert methods().count("git.prepare") == 1 and not task().get("runs")
                print("PASS historical receipt without status")
                return
            if fault == "git.prepare":
                recover()
                return
            if fault == "fetch-failed":
                (profile / "holding.git").rename(profile / "origin.git")
                assert task()["git"]["state"].lower() == "failed"
            if fault in ("moved", "fetch-failed"):
                keys("Tab", "Return")
                time.sleep(2)
                capture("git-review-again")
                assert sum(item["method"] == "tasks.create" for item in frames) == 1
                assert [item["params"]["task_id"] for item in frames if item["method"] == "git.preview"] == ["3", "3"]
                print("PASS refreshed HEAD")
                return
            if variant in ("inspections", "comparison", "by-type"):
                keys("alt+6")
                time.sleep(1)
                keys("Down")
                capture("inspections")
                nested = os.getenv("F04_NESTED_INSPECTION")
                if nested:
                    click(727, 642)
                    time.sleep(0.6)
                    click(252, 672)
                    click(342, 672)
                    time.sleep(2)
                    click(121, 725)
                    capture("inspection-selected")
                profile_change = os.getenv("F04_PROFILE")
                def select_profile(position):
                    click(360, 642)
                    time.sleep(0.6)
                    if position == 364 and (override := os.getenv("F04_OVERRIDE")):
                        click(916, 704 if override == "unrelated" else 735)
                    else:
                        click(position, 672)
                    time.sleep(0.6)
                    click(55, 642)
                    time.sleep(0.5)

                if profile_change:
                    select_profile(300 if profile_change == "strict" else 245)
                    keys("Down")
                click(555, 145)
                keys("ctrl+a")
                group_button = (637 if english else 782) if variant == "by-type" else (565 if english else 700)
                click(477 if nested else group_button, 641)
                time.sleep(1)
                capture("group-added")
                if profile_change == "preview":
                    select_profile(364)
                assert "tasks.preview" not in methods()
                if variant in ("comparison", "by-type"):
                    if variant == "comparison":
                        click(1080, 657 if english else 679)
                    capture("exclude-b")
                    click(1105, (579 if english and not nested else 602) + (32 if git_case.endswith("queue") else 0))
                else:
                    click(1105, 689 if english else 712)
            print("book",task(),flush=True)
            assert not task().get("runs") and task()["git"]["state"].lower()=="ready"
            if os.getenv("F04_GIT_FILES"):
                keys("alt+1")
                time.sleep(1)
                keys("shift+Down","Menu")
                capture("files-menu")
                menu_y = 605 if git_case.startswith("isolated") else 579
                offset = 78 if os.getenv("F04_GIT_TESTS") else 0
                if os.getenv("F04_RUSTC_PATH") == "extern":
                    offset += 26
                click(1215, menu_y + offset)
                time.sleep(2)
                capture("file-added")
                neighbor = project / ("NeighborEvicted.py" if variant == "changed" else "Neighbor.py")
                if variant == "oversize":
                    assert "tasks.preview" not in methods()
                    print("PASS oversized file refused")
                    return
                if variant == "changed":
                    neighbor.write_text("another = 99\n")
                if variant == "replaced":
                    neighbor.rename(project / "old.py")
                    neighbor.write_text("another = 43\n")
                if variant in ("removed", "reimport"):
                    neighbor.unlink()
                assert not any(item["method"] == "tasks.preview" for item in frames)
                if not os.getenv("F04_GIT_TESTS"):
                    keys("Tab","Tab")
            if os.getenv("F04_GIT_TESTS"):
                keys("ctrl+alt+n" if os.getenv("F04_BUILD_ONLY") else "ctrl+alt+t")
                time.sleep(6)
                capture("failed-tests")
                click(960 if os.getenv("F04_BUILD_ONLY") else (854 if english else 823), 635)
                time.sleep(2)
                capture("tests-added")
                if variant == "frames":
                    keys(*(["shift+Tab"] * 7))
                    capture("frame-focused")
                    keys("Return")
                    capture("frame-excluded")
                if os.getenv("F04_SUBSET") == "history":
                    toggle = project / "target/round-b"
                    toggle.touch()
                    keys("ctrl+alt+t")
                    time.sleep(6)
                    capture("second-failure")
                    click(854 if english else 823, 635)
                    time.sleep(2)
                    toggle.unlink()
                    capture("second-added")
                if os.getenv("F04_SUBSET"):
                    keys(*(["shift+Tab"] * 4))
                    capture("to-remove")
                    keys("Return")
                    if os.getenv("F04_SUBSET") == "history":
                        for name in ("diagnostic", "command"):
                            time.sleep(0.7)
                            click(1100, 806)
                            capture("excluded-" + name)
                    capture("removed")
                assert not any(item["method"] == "tasks.preview" for item in frames)
            if variant in ("comparison", "inspections", "by-type"):
                pass
            elif os.getenv("F04_SUBSET"):
                click(1110, 870 if git_case.endswith("queue") else 839)
            elif os.getenv("F04_GIT_TESTS") or variant in ("comparison", "by-type"):
                keys("shift+Tab","shift+Tab")
                if not git_case.endswith("queue"):
                    keys("shift+Tab")
            else:
                keys("Tab")
                if git_case.endswith("queue"):
                    keys("Tab")
            if not os.getenv("F04_SUBSET") and variant not in ("comparison", "inspections", "by-type"):
                keys("Return")
            if change := os.getenv("F04_PROFILE"):
                time.sleep(2)
                capture("profile-plan")
                if change == "confirm":
                    keys("Tab", "Return")
                    wait_for(lambda: Path("/screens/held").exists(), "rules during confirmation")
                    select_profile(364)
                    capture("hidden-before-release")
                    Path("/screens/release").touch()
                    time.sleep(2)
                    capture("hidden-before-start")
                unrelated = os.getenv("F04_OVERRIDE") == "unrelated"
                assert methods().count("tasks.preview") == int(change != "preview" or unrelated)
                assert not {"queue.enqueue", "tasks.start"}.intersection(methods())
                if change == "strict" or unrelated:
                    assert "tasks.preview" in replies
                    selected, = [source for frame in frames if frame["method"] == "tasks.preview"
                                 for source in frame["params"]["sources"] if source["kind"] == "diagnostic"]
                    assert selected["code"] == ("demo-B" if unrelated else "demo-A")
                assert not task().get("runs")
                print("PASS inspection profile", change)
                return
            if refresh := os.getenv("F04_REFRESH"):
                if refresh == "confirm":
                    wait_for(lambda: "tasks.preview" in replies, "confirmed preview")
                    capture("git-plan")
                    keys("Tab", "Return")
                wait_for(lambda: Path("/screens/held").exists(), "held reply")
                before = (project / "Main-example.py").stat()
                (profile / "signal").touch()
                wait_for(lambda: (profile / "sent").exists(), "fresh publication")
                capture("changed-without-edit")
                assert (project / "Main-example.py").stat() == before
                Path("/screens/release").touch()
                time.sleep(2)
                capture("after")
                assert methods().count("tasks.preview") == int(refresh != "preview")
                assert not {"queue.enqueue", "tasks.start"}.intersection(methods())
                assert not task().get("runs")
                print("PASS live diagnostics", refresh)
                return
            time.sleep(2)
            capture("git-plan")
            if variant in ("preview-edit", "confirm-edit"):
                if variant == "confirm-edit":
                    keys("Tab", "Return")
                wait_for(lambda: Path("/screens/held").exists(), "held reply")
                click(555,145)
                keys("ctrl+a")
                type_text("new = 99")
                capture("edited")
                Path("/screens/release").touch()
                time.sleep(2)
                capture("after-edit")
                assert methods().count("tasks.preview") == int(variant == "confirm-edit")
                assert not {"queue.enqueue", "tasks.start"}.intersection(methods()) and not task().get("runs")
                print("PASS stale buffer blocked", variant)
                return
            def counts():
                handles = list((Path("/proc") / (profile / "editor.pid").read_text() / "fd").iterdir())
                watches = 0
                for handle in handles:
                    try:
                        watches += "inotify" in str(handle.readlink())
                    except FileNotFoundError:
                        continue
                print("Descriptors and watches", len(handles), watches, flush=True)
                return len(handles), watches

            if variant == "descriptors":
                import uuid
                peer = ipc_caller(stack, data)
                peer("system.hello", client="ferron", min_version="1.0", max_version="1.5")
                grant = peer("access.bind", root=str(project), operation_id=str(uuid.uuid4()),
                                 binding_id=replies["access.status"]["binding_id"])
                detail = dict(project_id=grant["project_id"], task_id="3")
                peer("events.subscribe", project_id=grant["project_id"])
                card = peer("tasks.get", **detail)
                (profile / "hold-slot").touch()
                query = next(frame["params"].copy() for frame in frames if frame["method"] == "tasks.preview")
                query.update(**detail, confirm_method="queue.enqueue", expected_revision=card["task"]["revision"])
                plan = peer("tasks.preview", **query)
                command = dict(**detail, expected_revision=query["expected_revision"],
                               rules_revision=query["rules_revision"], preview_id=plan["preview_id"],
                               operation_id=str(uuid.uuid4()), prompt_sha256=plan["context"]["prompt_sha256"],
                               snapshot_sha256=plan["context"]["confirmation"]["snapshot_sha256"])
                queued = peer("queue.enqueue", **command)
                removed = peer("queue.dequeue", **detail, expected_revision=queued["task"]["revision"],
                               operation_id=str(uuid.uuid4()))
                (profile / "hold-slot").unlink()
                assert int(removed["task"]["revision"]) > int(card["task"]["revision"])
                print("Revision", card["task"]["revision"], removed["task"]["revision"], flush=True)

                time.sleep(2)
                before = counts()
                keys("Tab")
                for index in range(6):
                    keys("Return")
                    time.sleep(0.8)
                    current = counts()
                    assert current[1] <= before[1] and current[0] <= before[0] + 2
                    capture("refused" + str(index))
                assert not {"queue.enqueue", "tasks.start"}.intersection(methods())
                assert not task().get("runs")
                print("PASS stable descriptors")
                return
            if variant in ("capacity", "refusal"):
                count = methods().count("operations.get")
                keys("Tab", "Return")
                time.sleep(2)
                capture("refused")
                keys("Tab", "Return")
                time.sleep(2)
                if variant == "refusal":
                    rows = permissions(desktop, "git-regrant", ["granted", "granted", "pending"])
                    click(60 if os.getenv("F04_DENY_AGAIN") else 180, rows[-1])
                    time.sleep(3)
                    focus(window)
                    assert methods().count("access.request") == 2
                    assert methods().count("tasks.preview") == 1
                capture("after-refusal")
                assert not task().get("runs") and methods().count("operations.get") == count
                assert methods().count("tasks.start") + methods().count("queue.enqueue") == 1
                if os.getenv("F04_RENEW_RULES"):
                    queue = os.getenv("F04_RENEW_RULES") == "queue"
                    keys(*(["Tab"] * (2 if queue else 1)), "Return")
                    wait_for(lambda: methods().count("tasks.preview") == 2, "fresh preview after reauthorization")
                    renewed = [frame["params"] for frame in frames if frame["method"] == "tasks.preview"][-1]
                    assert renewed["rules_revision"] == "3" and renewed["task_id"] == "3"
                    assert renewed["confirm_method"] == ("queue.enqueue" if queue else "tasks.start")
                    capture("renewed-preview")
                    assert methods().count("tasks.create") == methods().count("git.prepare") == 1
                    assert methods().count("tasks.start") + methods().count("queue.enqueue") == 1
                print("PASS known rejection", variant)
                return
            if variant == "reimport":
                assert "tasks.preview" not in methods()
                keys("shift+Tab", "Return")
                capture("excluded-source")
                neighbor.write_text("another = 99\n")
                time.sleep(1)
                keys("alt+1")
                time.sleep(1)
                click(1230, 135)
                keys("Menu")
                capture("reimport-menu")
                click(1215, 545)
                time.sleep(2)
                capture("reimported")
                assert "tasks.preview" not in methods()
                click(150, 60)
                time.sleep(1)
                click(1130, 689 if english else 712)
                time.sleep(2)
                capture("new-plan")
                query, = [item["params"] for item in frames if item["method"] == "tasks.preview"]
                assert [source["text"].strip() for source in query["sources"]] == [
                    "draft = 71", "answer = 42", "another = 99"]
                assert not task().get("runs")
                print("PASS excluded removed file and consented to new text")
                return
            if variant in ("changed", "replaced", "removed", "limit", "near", "oversize"):
                assert not {"tasks.preview", "tasks.start", "queue.enqueue"}.intersection(methods())
                assert not task().get("runs")
                if variant == "changed":
                    keys("Tab", "Return")
                    time.sleep(1)
                    capture("after-source-error")
                    assert not {"tasks.start", "queue.enqueue", "tasks.preview"}.intersection(methods())
                print("PASS blocked before transmission", variant)
                return
            if variant == "rules-late":
                assert replies.get("injected") and "tasks.preview" not in methods()
                for _ in range(2):
                    keys("Return")
                    time.sleep(2)
                    if "tasks.preview" in methods():
                        break
                capture("fresh-rules")
                assert methods().count("tasks.preview") == methods().count("tasks.create") == 1
                assert not task().get("runs")
                print("PASS fresh rules")
                return
            if variant == "late":
                assert methods().count("tasks.preview") == 1
                neighbor.write_text("another = 99\n")
                keys("Tab","Return")
                time.sleep(2)
                capture("blocked")
                assert not {"tasks.start", "queue.enqueue"}.intersection(methods())
                assert not task().get("runs")
                print("PASS blocked after preview")
                return
            if variant == "inspections":
                query, = [frame["params"] for frame in frames if frame["method"] == "tasks.preview"]
                problems = [source for source in query["sources"] if source["kind"] == "diagnostic"]
                assert len(problems) == 2, problems
                assert {problem["code"] for problem in problems} == {"demo-A", "demo-B"}, problems
                assert all(problem["source"] == "clippy" and "same heading" in problem["text"] for problem in problems), problems
                assert not task().get("runs")
                print("PASS grouped inspections", problems)
                return
            if fault == "stale-start":
                dest = Path(replies["tasks.preview"]["context"]["target"]["actual_root"])
                subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                                "commit", "-qm", "external", "--allow-empty"], cwd=dest, env=env, check=True)
                keys("Tab", "Return")
                time.sleep(2)
                capture("git-refused")
                original = replies["tasks.preview"]["context"]["target"]["sha"]
                subprocess.run(["git", "update-ref", "HEAD", original, "HEAD"], cwd=dest, env=env, check=True)
                keys("Tab", "Return")
                time.sleep(2)
                capture("after-refusal")
                assert not task().get("runs")
                assert [item["params"]["task_id"] for item in frames if item["method"] == "tasks.preview"] == ["3", "3"]
                assert sum(item["method"] == "tasks.create" for item in frames) == 1
                assert sum(item["method"] == "tasks.start" for item in frames) == 1
                print("PASS refreshed stale preview")
                return
            if fault == "absent-action":
                assert not any(item["method"] == "tasks.preview" for item in frames)
                print("PASS missing permission")
                return
            with subprocess.Popen(["python3","-I","/opt/scripts/ferron-observe-input.py",str(profile)],stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as observer_input:
                def request_decision_access():
                    import uuid
                    call = ipc_caller(stack, data)
                    call("system.hello", client="ferron", min_version="1.0", max_version="1.1")
                    grant = call("access.request", root=str(project), actions=["tasks.read", "interactions"])
                    time.sleep(1)
                    rows = permissions(desktop, "completion-consent", ["granted", "granted", "pending"])
                    click(180, rows[-1])
                    time.sleep(1)
                    scope = call("access.status", request_id=grant["request_id"])["project_id"]
                    call("events.subscribe", project_id=scope)
                    return call, scope

                def complete_attempt():
                    import uuid
                    call, scope = decision_access or request_decision_access()
                    pending, = wait_for(lambda: call("approvals.list", project_id=scope)["pending"], "pending approval")
                    assert pending["task_id"] == "3"
                    call("approvals.respond", project_id=scope, task_id="3", expected_revision=pending["revision"],
                         run_token=pending["run_token"], request_id=pending["request_id"],
                         operation_id=str(uuid.uuid4()), allow=True)

                decision_access = request_decision_access() if os.getenv("F04_FOREIGN") == "completed" else None
                if decision_access:
                    focus(window)
                try:
                    assert "Waiting for one fixture input" in observer_input.stderr.readline()
                    if variant in ("dequeued", "forged"):
                        (profile / "hold-slot").touch()
                        if os.getenv("F04_DELAY_ACK"):
                            before = counts()
                    keys("Tab","Return")
                    time.sleep(2)
                    capture("git-result")
                    if variant in ("dequeued", "forged"):
                        import uuid
                        peer = ipc_caller(stack, data)
                        peer("system.hello", client="ferron", min_version="1.0", max_version="1.5")
                        grant = peer("access.bind", root=str(project), operation_id=str(uuid.uuid4()),
                                     binding_id=replies["access.status"]["binding_id"])
                        detail = dict(project_id=grant["project_id"], task_id="3")
                        peer("events.subscribe", project_id=grant["project_id"])
                        first = replies["queue.enqueue"]
                        assert not first.get("active") and not task().get("runs")
                        peer("queue.dequeue", **detail, expected_revision=first["task"]["revision"],
                             operation_id=str(uuid.uuid4()))
                        (profile / "hold-slot").unlink()
                        card = peer("tasks.get", **detail)
                        assert not card.get("attempts")
                        if os.getenv("F04_DELAY_ACK") and not os.getenv("F04_FOREIGN"):
                            held = counts()
                            Path("/screens/release").touch()
                            time.sleep(3)
                            capture("arrival")
                            keys("Tab", "Return")
                            time.sleep(3)
                            capture("back")
                            after = counts()
                            assert held[1] > before[1] >= after[1] and after[0] <= before[0]
                            assert methods().count("queue.enqueue") == 1 and not task().get("runs")
                            print("PASS dequeue before acknowledgement", first["operation_id"])
                            return
                        query = next(frame["params"].copy() for frame in frames if frame["method"] == "tasks.preview")
                        query.update(**detail, confirm_method="tasks.start", expected_revision=card["task"]["revision"])
                        plan = peer("tasks.preview", **query)
                        command = dict(**detail, expected_revision=query["expected_revision"],
                                       rules_revision=query["rules_revision"], preview_id=plan["preview_id"],
                                       operation_id=str(uuid.uuid4()), prompt_sha256=plan["context"]["prompt_sha256"],
                                       snapshot_sha256=plan["context"]["confirmation"]["snapshot_sha256"])
                        peer("tasks.start", **command)
                        print("Dequeued", first["operation_id"], "peer", command["operation_id"], flush=True)
                    line = observer_input.communicate(timeout=10)[0]
                    print("input",line,flush=True)
                    Path("/screens/input.json").write_text(line)
                finally:
                    observer_input.terminate()
            if variant == "badack":
                fault = "queue.enqueue" if "queue.enqueue" in methods() else "tasks.start"
            if fault in ("tasks.start", "queue.enqueue"):
                recover()
            assert len(task()["runs"]) == 1
            plan = replies["tasks.preview"]
            target = plan["context"]["target"]
            actual = json.loads(line)
            assert actual == dict(cwd=target["actual_root"], branch=target["branch"], sha=target["sha"], prompt=plan["prompt"])
            if os.getenv("F04_RUSTC_PATH") or os.getenv("F04_LSP_PATH"):
                for private in ["/opt/example", "Green/private.h", "Green/liblibrary.rlib"]:
                    assert private not in actual["prompt"] and private not in str(frames)
            if os.getenv("F04_GIT_FILES"):
                assert "another = 43" in actual["prompt"] and "answer = 42" in actual["prompt"]
            if os.getenv("F04_BUILD_ONLY"):
                sources, = [frame["params"]["sources"] for frame in frames if frame["method"] == "tasks.preview"]
                command, = [item for item in sources if item["kind"] == "command"]
                assert "Module: ." in command["text"] and "cargo" in command["command"]
                assert "/tmp/" not in command["text"]
                if os.getenv("F04_RUSTC_PATH") == "extern":
                    diagnostic, = [item for item in sources if item["kind"] == "diagnostic"]
                    for text in (command["text"], diagnostic["text"], actual["prompt"]):
                        assert "extern location for library does not exist: [••••]" in text
                    assert "src/lib.rs:1:1" in command["text"]
                else:
                    assert ("read" if os.getenv("F04_RUSTC_PATH") else "missing") in command["text"]
                assert any(item["kind"] == "diagnostic" and item["path"] == "src/lib.rs" for item in sources)
                assert all(item["kind"] != "test" for item in sources)
            elif os.getenv("F04_GIT_TESTS") or variant in ("comparison", "by-type"):
                if variant in ("comparison", "by-type"):
                    assert "demo-A" in actual["prompt"] and "demo-B" not in actual["prompt"]
                elif variant == "masked":
                    assert "tokenizes" not in actual["prompt"]
                else:
                    assert "check_result" in actual["prompt"]
                if variant == "frames":
                    preview, = [item["params"] for item in frames if item["method"] == "tasks.preview"]
                    command, = [item for item in preview["sources"] if item["kind"] == "command"]
                    assert command["stack"] == ["at src/lib.rs:3"], command
                    assert "at src/lib.rs:4" not in actual["prompt"]
                if variant == "compiler":
                    assert "src/module.c:4" in actual["prompt"]
                    for secret in ("/home/example", "/opt/example", "/tmp/example"):
                        assert secret not in actual["prompt"] and secret not in str(frames)
                if variant == "longline":
                    preview, = [item["params"] for item in frames if item["method"] == "tasks.preview"]
                    command, = [item for item in preview["sources"] if item["kind"] == "command"]
                    assert command["truncated"] is True
                assert '"kind":"diagnostic"' in actual["prompt"]
                if os.getenv("F04_EARLY_STOP"):
                    focus(window)
                    click(560, 185)
                    keys("ctrl+alt+m")
                    time.sleep(3)
                    capture("stopped-lsp-before")
                if terminal := os.getenv("F04_FOREIGN"):
                    (Path(actual["cwd"]) / "target/observed-test").unlink(missing_ok=True)
                    if terminal == "interrupted":
                        def foreign_active():
                            view = peer("events.subscribe", project_id=detail["project_id"])
                            return next((entry for entry in view["active"]
                                         if entry["task_id"] == detail["task_id"]
                                         and entry.get("run") == 1), None)

                        active = wait_for(foreign_active, "first foreign run", timeout=12)
                        peer("tasks.stop", **detail, operation_id=str(uuid.uuid4()),
                             expected_revision=str(task()["revision"]), run_token=active["run_token"])
                    else:
                        complete_attempt()
                    wait_for(lambda: peer("tasks.get", **detail)["attempts"][0]["state"] == terminal,
                             "foreign terminal attempt")
                    attempt, = peer("tasks.get", **detail)["attempts"]
                    assert attempt["operation_id"] == command["operation_id"] != first["operation_id"]
                    held = counts()
                    Path("/screens/release").touch()
                    focus(window)
                    time.sleep(3)
                    capture("arrival")
                    keys("Tab", "Return")
                    time.sleep(4)
                    capture("back")
                    after = counts()
                    assert held[1] > before[1] >= after[1] and after[0] <= before[0]
                    assert methods().count("queue.enqueue") == 1 and not methods().count("tasks.start")
                    assert not (Path(actual["cwd"]) / "target/observed-test").exists()
                    print("PASS retired queue origin", terminal, first["operation_id"], attempt)
                    return
                complete_attempt()
                focus(window)
                if variant in ("comparison", "by-type"):
                    time.sleep(4)
                    capture("awaiting-lsp")
                    if os.getenv("F04_NESTED_INSPECTION"):
                        checkout = Path(actual["cwd"])
                        assert checkout == project / ".agent-hub-worktrees" / "3"
                        for entry in [checkout, checkout / "Main-example.py"]:
                            keys("ctrl+alt+k")
                            time.sleep(1)
                            keys("ctrl+a")
                            type_text(str(entry))
                            time.sleep(1.3)
                            keys("Return")
                            time.sleep(3)

                        def compare(label, expected):
                            wait_for(lambda: hashlib.sha256(panel_rows(625, 697, 42, 1010)).hexdigest()[:16] == expected, label)
                            capture(label)

                        click(341, 672)
                        time.sleep(2)
                        click(124, 725)
                        compare("isolated-retained", "87cff43110a4b1ec")
                        click(549, 721)
                        compare("inspection-cleared", "333aa3ede99cc769")
                        (profile / "clear-copy").touch()
                        click(440, 155)
                        keys("ctrl+End", "Return")
                        time.sleep(2)
                        click(345, 672)
                        compare("isolated-resolved", "5ecdafac8fbeb157")
                        assert len(task()["runs"]) == 1
                        print("PASS nested inspection retained then resolved, main still has A and B")
                        return
                    if os.getenv("F04_EARLY_STOP") or os.getenv("F04_STALE_VERSION"):
                        click(560, 185)
                        if os.getenv("F04_EARLY_STOP"):
                            keys("ctrl+alt+r")
                        else:
                            (profile / "fixed").touch()
                            keys("ctrl+End", "Return")
                            wait_for((profile / "stale").exists, "outdated publication")
                            time.sleep(1)
                            capture("outdated")
                            digest = hashlib.sha256(panel_rows(625, 697, 42, 1010)).hexdigest()[:16]
                            assert digest == ("4aec495b458e8412" if english else "436fa5d4c36d1fa4"), digest
                        restored = "49ad88354d09c941" if english else "79ae598a1563df36"
                        wait_for(lambda: hashlib.sha256(panel_rows(625, 697, 42, 1010)).hexdigest()[:16] == restored,
                                 "original diagnostic in the new publication")
                        capture("current-lsp")
                        if os.getenv("F04_STALE_VERSION"):
                            (profile / "send-older").touch()
                            wait_for((profile / "older-sent").exists, "late publication after current")
                            time.sleep(2)
                            capture("after-good")
                            assert hashlib.sha256(panel_rows(625, 697, 42, 1010)).hexdigest()[:16] == restored
                        assert len(task()["runs"]) == 1
                        print("PASS comparison from current server and version")
                        return
                    if os.getenv("F04_STOP_LSP"):
                        click(560, 185)
                        waiting = panel_rows(625, 697, 42, 1010)
                        keys("ctrl+alt+m")
                        time.sleep(3)
                        capture("stopped-lsp")
                        stopped = panel_rows(625, 697, 42, 1010)
                        keys("ctrl+alt+r")
                        time.sleep(5)
                        capture("restarted-lsp")
                        restarted = panel_rows(625, 697, 42, 1010)
                        # Removing server rows moves the waiting label. Only the restart shows −0 / =1 / +0.
                        expected = (('92f49a371a6f0bc9', '4aec495b458e8412', '49ad88354d09c941')
                                    if english else ('f29996e88fc2407b', '436fa5d4c36d1fa4', '79ae598a1563df36'))
                        observed = tuple(hashlib.sha256(rows).hexdigest()[:16]
                                         for rows in (waiting, stopped, restarted))
                        assert observed == expected, observed
                        assert len(task()["runs"]) == 1
                        print("PASS comparison waits through server restart")
                        return
                    (profile / "fixed").touch()
                    click(560, 185)
                    keys("ctrl+End", "Return")
                    time.sleep(2)
                    capture("fresh-lsp")
                    # Studio Dark, including the counts, removed A and (file only) added C.
                    expected = {
                        "by-type": ("71663d9e352cac17", "32211e4997b1ab3c"),
                        "comparison": ("494b541c0d155b8c", "aea4ea3564afea83"),
                    }
                    digest = hashlib.sha256(panel_rows(625, 725, 42, 1010)).hexdigest()[:16]
                    if os.getenv("F04_LSP_PATH"):
                        expected["by-type"] = ("bdd6166e2970f7e1", "2385f5d751a2be5d")
                    assert digest == expected[variant][0 if english else 1], (variant, digest)
                    assert len(task()["runs"]) == 1
                    print("PASS comparison fixture after one attempt")
                    return
                marker = Path(actual["cwd"]) / "target/observed-test"
                unselected = marker.with_name("unselected")
                unselected.unlink(missing_ok=True)
                marker.unlink(missing_ok=True)
                time.sleep(4)
                capture("repeat-prompt")
                if variant == "branch":
                    subprocess.run(["git","switch","main"], cwd=project,env=env,check=True)
                if variant == "done-restart":
                    submitted, = [item["params"] for item in frames
                                  if item["method"] in ("tasks.start", "queue.enqueue")]
                    restart_and_grant()
                    assert not marker.exists()
                    receipt = replies["operations.get"]
                    assert receipt["project_id"] != submitted["project_id"]
                    assert receipt["operation_id"] == submitted["operation_id"]
                    assert methods().count("tasks.start") + methods().count("queue.enqueue") == 1
                    assert methods().count("tasks.preview") == 1
                    capture("verified-again")
                print("Attempt before rerun", task()["runs"][0].get("status"), flush=True)
                keys("Tab", "Return")
                time.sleep(4)
                capture("repeat-result")
                if variant == "receipt-busy":
                    assert replies.get("first_busy") and not marker.exists()
                    if os.getenv("F04_ORIGIN_ERROR"):
                        click(180, permissions(desktop, "origin-regrant", ["granted", "granted", "pending"])[-1])
                        time.sleep(3)
                        focus(window)
                        assert methods().count("access.request") == 2
                    capture("verified-again")
                    keys("Tab","Return")
                    time.sleep(4)
                    assert methods().count("tasks.start") + methods().count("queue.enqueue") == 1
                if variant in ("legacy", "mismatch"):
                    assert replies.get(variant) and not marker.exists() and len(task()["runs"]) == 1
                    if variant == "mismatch":
                        attempt, = replies["tasks.get"]["attempts"]
                        assert attempt["operation_id"] == replies["queue.enqueue"]["operation_id"]
                    print("PASS no repeat without origin")
                    return
                if variant in ("dequeued", "forged"):
                    if variant == "forged" and not replies.get("forged"):
                        # Seeing the dequeue can retire A before B starts, avoiding the lookup entirely.
                        last = max(index for index, item in enumerate(frames) if item["method"] == "queue.enqueue")
                        assert not any(item["method"] == "tasks.get" for item in frames[last + 1:])
                        print("Binding retired before lookup")
                    attempt, = peer("tasks.get", **detail)["attempts"]
                    assert attempt["operation_id"] == command["operation_id"] != first["operation_id"]
                    assert not marker.exists() and len(task()["runs"]) == 1
                    print("PASS no repeat after dequeue", attempt)
                    return
                if variant == "branch":
                    assert not marker.exists() and len(task()["runs"]) == 1
                    print("PASS refused wrong branch")
                    return
                attempt, = replies["tasks.get"]["attempts"]
                submitted, = [item["params"] for item in frames if item["method"] in ("tasks.start", "queue.enqueue")]
                assert attempt["operation_id"] == submitted["operation_id"]
                assert attempt["task_id"] == submitted["task_id"] and attempt["run"] == 1
                assert marker.read_text() == actual["cwd"]
                if os.getenv("F04_SUBSET"):
                    sent, = [frame["params"]["sources"] for frame in frames if frame["method"] == "tasks.preview"]
                    assert [source["test_name"] for source in sent if source["kind"] == "test"] == ["check_result"]
                    assert not unselected.exists()
                assert len(task()["runs"]) == 1
                assert all(kind in actual["prompt"] for kind in ('"kind":"command"', '"kind":"test"'))
            assert actual["cwd"] == (str(project) if git_case.startswith("shared") else str(project / ".agent-hub-worktrees/3"))
            assert "draft = 71" in actual["prompt"] and (project / "Main-example.py").read_text() == original_file
            assert subprocess.check_output(["git", "branch", "--show-current"], cwd=project, text=True).strip() == (
                actual["branch"] if git_case.startswith("shared") else "main")
            writes = [frame for frame in frames if frame["method"] in ("tasks.create", "git.prepare", "tasks.start", "queue.enqueue")]
            assert [item["method"] for item in writes] == ["tasks.create", "git.prepare",
                "queue.enqueue" if git_case.endswith("queue") else "tasks.start"]
            assert len({item["params"]["operation_id"] for item in writes}) == 3
            print("PASS prepared", git_case)
            return
        if explain == "create-cancel":
            keys("Escape")
            evidence()
            assert not requests("tasks.create") and not previews
            print("PASS cancelled new task")
            return
        keys("Tab", "Return")
        time.sleep(1.5)
        capture("target-created")
        if os.getenv("F04_CLOSED_FILES"):
            prior_rules = len(requests("projects.rules"))
            keys("alt+1")
            time.sleep(1)
            keys("shift+Down", "Menu")
            capture("closed-menu")
            click(1215, 579)
            time.sleep(2)
            capture("closed-files")
            assert not requests("tasks.preview")
            assert len(requests("projects.rules")) > prior_rules
            keys("shift+Tab", "Return")
            time.sleep(2)
            capture("closed-files-plan")
            evidence()
            plan, = requests("tasks.preview")
            selection, first, second = plan["sources"]
            assert selection["kind"] == "selection" and selection["text"] == expected_text
            assert first["kind"] == second["kind"] == "file"
            assert {item["path"] for item in (first, second)} == {"Main-example.py", "Neighbor.py"}
            assert all(item["text"] == (project / item["path"]).read_text() for item in (first, second))
            assert not requests("tasks.start") and not requests("queue.enqueue") and not task().get("runs")
            print("PASS files from closed context")
            return
        evidence()
        create, = requests("tasks.create")
        if restart_case:
            wait_for(lambda: connection.get("ready"), "replacement owner")
            time.sleep(2)
            desktop = open_desktop_window()
            focus(window)
            capture("lost")
            evidence()
            assert not checks and not previews
            click(1134, 162)
            time.sleep(1.7)
            if panel_case == "restart-replaced":
                evidence()
                assert not checks and not previews and len(requests("tasks.create")) == 1
                print("PASS replacement root blocked")
                return
            rows = permissions(desktop, "second-grant", ["pending"])
            click(180 if panel_case != "restart-denied" else 60, rows[0])
            time.sleep(4)
            focus(window)
            capture("reauthorized")
            evidence()
            if panel_case == "restart-denied":
                assert not checks and not previews
                print("PASS denied replacement grant")
                return
            assert len(requests("events.subscribe")) >= 2
            assert requests("operations.get")[-1]["project_id"] == requests("events.subscribe")[-1]["project_id"]
            if panel_case in ("restart-unknown", "restart-drop"):
                click(1103, 206)
                time.sleep(1.5)
                capture("target-checked")
                evidence()
            assert checks == [create["operation_id"]] * (3 if panel_case in ("restart-unknown", "restart-drop") else 2)
            if panel_case == "restart-stale":
                click(555, 145)
                keys("ctrl+End")
                type_text(" changed")
                capture("target-buffer-changed")
            assert not previews
            click(1110, 358)
            time.sleep(1)
            capture("created-again")
        if explain in ("create-busy", "create-race", "create-identical") or prior:
            if explain in ("create-busy", "create-lookup"):
                wait_for(lambda: checks, "automatic create lookup")
            click(1103, 206)
            time.sleep(1)
            capture("target-checked")
        evidence()
        if not restart_case:
            count = {"create": 1, "create-lost": 2, "create-newer": 2, "create-lookup": 4}.get(explain, 4 if lost_creation else 3)
            if os.getenv("F04_CHANGE_PROJECT") == "1":
                count = 3
            assert checks == [create["operation_id"]] * count
        if explain == "create-newer":
            assert task()["prompt"] == "Other client edited" and not previews
            assert len(requests("tasks.create")) == 1 and not requests("tasks.edit")
            capture("newer-response")
            click(1110, 358)
            time.sleep(2)
            capture("newer-opened")
            click(1104, 304)
            time.sleep(2)
            capture("newer-local")
            keys("shift+Tab", "Return")
            time.sleep(2)
            capture("newer-preview")
            evidence()
            preview, = previews
            assert preview["task_id"] == "3" and preview["expected_revision"] == "2"
            assert any(not out and "Other client edited" in frame.get("result", {}).get("prompt", "") and "context" in frame["result"] for out, frame in trace)
            print("PASS historical receipt retained", checks)
            return
        assert task()["title"] == create["title"] == "New example"
        assert task()["prompt"] == create["prompt"] == "Review this function"
        assert not previews and not any(out and expected_text in str(frame) for out, frame in trace)
        if restart_case:
            click(1104, 304)
        else:
            keys("shift+Tab", "shift+Tab", "Return")
        time.sleep(1)
        capture("target-local")
        assert not previews and requests("projects.rules")
        keys("shift+Tab", "Return")
        time.sleep(1)
        capture("target-preview")
        evidence()
        if panel_case == "restart-stale":
            assert not previews and len(requests("tasks.create")) == 1
            assert not any(out and expected_text in str(frame) for out, frame in trace)
            print("PASS changed buffer blocked after recovery")
            return
        preview, = previews
        assert preview["task_id"] == str(task()["id"]) and preview["expected_revision"] == "1"
        assert preview["sources"][0]["text"] == expected_text
        assert len(requests("tasks.create")) == 1 and not requests("tasks.edit")
        assert not requests("tasks.start") and not requests("queue.enqueue")
        print("PASS one explicit create and preview", checks)
        return
    if not queues:
        if prefix:
            keys(*["Tab"] * 8, "Return")
        else:
            keys("Tab", "Tab", "Tab", "Return")
            capture("write-new")
            if panel_case == "renewed":
                empty = panel_rows(148, 220, 1075, 1110)
                type_text("Example")
                keys("Tab")
                type_text("DRAFT-FIRST")
                keys("Escape")
                capture("first-back")
                click(1120, 164)
                capture("first-restored")
                assert panel_rows(148, 220, 1075, 1110) != empty
                click(1120, 215)
                keys("ctrl+a")
            else:
                type_text("Example")
                keys("Tab")
            type_text("Original")
            keys("Tab", "Return")
        capture("write-created")
        assert task()["prompt"] == "Original"
        if panel_case == "renewed":
            keys("Escape")
            capture("after-create")
            click(1120, 164)
            capture("second-new")
            assert panel_rows(148, 220, 1075, 1110) == empty
            Path("/screens/trace.jsonl").write_text("".join(
                json.dumps(dict(outgoing=out, frame=frame)) + "\n" for out, frame in trace))
            assert task()["title"] == "Example"
            print("PASS renewed")
            return
        if trace is not None:

            before = task()
            if enqueue_case:
                import uuid

                call = ipc_caller(stack, data)
                call("system.hello", client="ferron", min_version="1.0", max_version="1.1")
                grant = call("access.request", root=str(project), actions=["tasks.read", "tasks.write", "interactions"])
                time.sleep(0.8)
                rows = permissions(desktop, "blocker-consent", ["granted", "pending"])
                click(180, rows[-1])
                time.sleep(0.8)
                scope = call("access.status", request_id=grant["request_id"])["project_id"]
                call("events.subscribe", project_id=scope)
                blocker = call("tasks.create", project_id=scope, title="Blocker", prompt="Original")["task"]
                target = dict(project_id=scope, task_id=blocker["task_id"], expected_revision=blocker["revision"])
                base = call("tasks.preview", **target)
                call("tasks.start", **target, preview_id=base["preview_id"],
                     rules_revision=base["rules_revision"], operation_id=str(uuid.uuid4()))

                def approvals():
                    return call("approvals.list", project_id=scope)["pending"]
                def release(task_id):
                    pending, = approvals()
                    assert pending["task_id"] == task_id
                    call("approvals.respond", project_id=scope, task_id=task_id,
                         expected_revision=pending["revision"], run_token=pending["run_token"],
                         request_id=pending["request_id"], operation_id=str(uuid.uuid4()), allow=True)
                wait_for(approvals, "blocker permission")
                focus(window)
                time.sleep(1)

            def attach_editor():
                xdo("mousemove", "185", "141", "click", "3")
                time.sleep(0.5)
                capture("editor-menu")
                click(330, 468)
                time.sleep(0.8)

            if explain:
                def selected_task():
                    tasks = json.loads((data / "topics.tasks.json").read_bytes())["tasks"]
                    return next(item for item in tasks if item["id"] == before["id"])

                def local_only():
                    if Path("/screens").is_dir():
                        Path("/screens/trace.jsonl").write_text("".join(
                            json.dumps(dict(outgoing=out, frame=frame)) + "\n" for out, frame in trace))
                    assert selected_task() == before and not previews and not writes
                    assert not any(out and (frame.get("method") == "tasks.edit" or "draft = 71" in str(frame))
                                   for out, frame in trace)

                if explain == "choose":
                    keys("Escape")
                if edit_loss in ("busy-options", "busy-mixed"):
                    keys("Escape", "shift+Tab", "Return")
                    time.sleep(1)
                    capture("options-original")
                    if edit_loss == "busy-mixed":
                        keys("ctrl+a")
                        type_text("Other local text")
                    click(1110, 180)
                    capture("options-before")
                    click(1230, 213)
                    keys("ctrl+a")
                    type_text("FreshModel")
                    keys("Return")
                    wait_for(lambda: checks, "options lookup")
                    time.sleep(1)
                    capture("options-check")
                    keys("Escape")
                    capture("options-list")
                    click(1103, 206)
                    time.sleep(1)
                    assert len(writes) == 1 and checks == writes * 2
                    capture("options-found")
                    keys("shift+Tab", "Return")
                    time.sleep(1)
                    capture("options-return")
                    click(1110, 180)
                    capture("options-details")
                    edits = [frame["params"] for out, frame in trace if out and frame.get("method") == "tasks.edit"]
                    edit, = edits
                    assert not edit.get("prompt") and edit["options"]["model"] == "FreshModel"
                    assert task()["options"]["model"] == "FreshModel" and task()["prompt"] == "Original"
                    if Path("/screens").is_dir():
                        Path("/screens/trace.jsonl").write_text("".join(
                            json.dumps(dict(outgoing=out, frame=frame)) + "\n" for out, frame in trace))
                    assert not previews and int(task()["revision"]) == 2
                    print("PASS one options edit recovered", writes)
                    return
                if explain == "dirty":
                    click(1120, 216)
                    keys("ctrl+a")
                    type_text("My local draft")
                if explain == "palette":
                    keys("ctrl+shift+a")
                    time.sleep(0.6)
                    type_text("agent hub " + palette_command)
                    capture("explain-palette")
                    keys("Return")
                else:
                    xdo("mousemove", "185", "141", "click", "3")
                    capture("explain-menu")
                    click(330, menu_position)
                if explain == "choose":
                    capture("choose-existing")
                    keys("shift+Tab", "Return")
                    time.sleep(1)
                capture("explain-local")
                local_only()
                if explain == "dirty":
                    click(1120, 216)
                    keys("Return")
                    capture("local-preserved")
                    assert task()["prompt"] == "My local draft" and not previews
                    print("PASS existing draft preserved")
                    return
                if explain == "same":
                    keys("Tab", "Return")
                    time.sleep(1)
                    capture("suggestion-saved")
                    suggestion = ("Explain the selected code. Describe its purpose, inputs and result."
                                  if english else "Объясни выделенный код. Опиши его назначение, входные данные и результат.")
                    if find_errors:
                        suggestion = ("Find errors in the selected code. Explain their consequences and suggest fixes."
                                      if english else "Найди ошибки в выделенном коде. Объясни их последствия и предложи исправления.")
                    assert selected_task()["prompt"] == "Original\n\n" + suggestion
                    keys("Escape")
                    xdo("mousemove", "185", "141", "click", "3")
                    time.sleep(0.5)
                    click(330, menu_position)
                    capture("same-text")
                    type_text("x")
                    keys("ctrl+z")
                    capture("same-undo")
                    keys("ctrl+a")
                    type_text("Second edit")
                    capture("same-edited")
                    keys("Tab", "Return")
                    time.sleep(1)
                    capture("same-saved")
                    assert selected_task()["prompt"] == "Second edit"
                    assert len([1 for out, frame in trace if out and frame.get("method") == "tasks.edit"]) == 2
                    assert not previews and not writes and not any(out and "draft = 71" in str(frame) for out, frame in trace)
                    instruction = "Second edit"
                else:
                    if explain == "restore":
                        keys("ctrl+a")
                        type_text("Original")
                        capture("original")
                        local_only()
                    keys("ctrl+a")
                    instruction = "Check this function" if find_errors else "Explain this function"
                    type_text(instruction)
                    capture("explain-edited")
                    local_only()
                    if explain in ("cancel", "stale", "revoke", "root", "switch"):
                        if explain == "cancel":
                            keys("Escape")
                        elif explain == "switch":
                            keys("Escape", "Escape")
                            click(1120, 163)
                            capture("new-task")
                        elif explain == "stale":
                            click(502, 172)
                            keys("ctrl+a")
                            type_text("x")
                            keys("ctrl+z", "ctrl+a")
                        elif explain == "revoke":
                            click(70, permissions(desktop, "revoke", ["granted"])[0])
                            focus(window)
                        else:
                            project.rename(project.with_name("previous"))
                            project.mkdir()
                        time.sleep(2)
                        capture("explain-blocked")
                        local_only()
                        if explain != "stale":
                            print("PASS local only", explain)
                            return
                        click(1316, 516 if english else 539)
                        capture("after-exclude")
                        local_only()
                        attach_editor()
                        capture("after-add")
                        local_only()
                        click(1120, 423)
                    else:
                        keys("Tab", "Return")
                    time.sleep(0.8)
                    capture("explain-saved")
                edits = [frame["params"] for out, frame in trace if out and frame.get("method") == "tasks.edit"]
                assert len(edits) == (2 if explain == "same" else 1)
                edit = edits[-1]
                assert edit["task_id"] == str(before["id"])
                def edit_evidence():
                    assert not previews and not any(out and expected_text.strip() in str(frame) for out, frame in trace)
                    assert sum(out and frame.get("method") == "tasks.edit" for out, frame in trace) == 1
                    if Path("/screens").is_dir():
                        Path("/screens/trace.jsonl").write_text("".join(
                            json.dumps(dict(outgoing=out, frame=frame)) + "\n" for out, frame in trace))

                if edit_loss == "refused":
                    assert selected_task() == before and not checks
                    assert any(not out and frame.get("error", {}).get("data", {}).get("kind") == "stale_revision"
                               for out, frame in trace)
                    edit_evidence()
                    print("PASS write refused by owner")
                    return
                assert edit["prompt"] == selected_task()["prompt"] == instruction
                if edit_loss == "primary":
                    capture("primary-rejected")
                    edit_evidence()
                    assert not checks
                    click(1103, 206)
                    time.sleep(1)
                    assert checks == [edit["operation_id"]]
                    capture("primary-checked")
                elif edit_loss:
                    wait_for(lambda: checks, "automatic tasks.edit lookup")
                    time.sleep(1)
                    assert len(writes) == 1 and checks == writes
                    capture("before-check")
                    if edit_loss == "busy-external":
                        call = ipc_caller(stack, data)
                        call("system.hello", client="ferron", min_version="1.0", max_version="1.1")
                        grant = call("access.request", root=str(project), actions=["tasks.read", "tasks.write"])
                        time.sleep(0.8)
                        rows = permissions(desktop, "other-client", ["granted", "pending"])
                        click(180, rows[-1])
                        time.sleep(0.8)
                        scope = call("access.status", request_id=grant["request_id"])["project_id"]
                        call("events.subscribe", project_id=scope)
                        call("tasks.edit", project_id=scope, task_id=edit["task_id"],
                             expected_revision="2", prompt="Other client")
                        time.sleep(1)
                        focus(window)
                        click(1103, 206)
                        time.sleep(1)
                        keys("Escape")
                        capture("external-conflict")
                        assert int(selected_task()["revision"]) == 3 and selected_task()["prompt"] == "Other client"
                        assert checks == [edit["operation_id"]] * 2 and not previews
                        if Path("/screens").is_dir():
                            Path("/screens/trace.jsonl").write_text("".join(
                                json.dumps(dict(outgoing=out, frame=frame)) + "\n" for out, frame in trace))
                        print("PASS newer Hub revision preserved", checks)
                        return
                    if edit_loss in ("busy-root", "busy-revoke", "busy-finish"):
                        if edit_loss == "busy-root":
                            project.rename(project.with_name("previous"))
                            project.mkdir()
                        elif edit_loss == "busy-revoke":
                            click(70, permissions(desktop, "revoke", ["granted"])[0])
                            focus(window)
                        else:
                            click(1103, 238)
                        time.sleep(2)
                        capture("review-ended")
                        if edit_loss != "busy-finish":
                            click(1103, 206)
                            time.sleep(1)
                        assert checks == writes
                        edit_evidence()
                        print("PASS review ended", edit_loss)
                        return
                    if return_case:
                        keys("Escape", "Escape")
                        capture("edit-list")
                    if edit_loss == "busy-newer":
                        click(1120, 318)
                        type_text("New draft")
                        keys("Tab")
                        type_text("Local newer instructions")
                        capture("pending-edit")
                        newer_text = panel_rows(350, 365, 1075, 1215)
                    if edit_loss != "ok":
                        for count in range(2, 4 if edit_loss.endswith("-twice") else 3):
                            click(1103, 206)
                            time.sleep(1)
                            capture(f"lookup-{count}")
                            assert checks == writes * count
                    assert int(selected_task()["revision"]) == int(edit["expected_revision"]) + 1
                    if edit_loss == "busy-newer":
                        capture("newer-draft")
                        assert len(set(newer_text)) > 50 and panel_rows(228, 243, 1075, 1215) == newer_text
                        edit_evidence()
                        assert selected_task()["prompt"] == instruction
                        keys("Escape")
                        click(1120, 164)
                        capture("return-new")
                        assert panel_rows(197, 212, 1075, 1215) == newer_text
                        keys("Escape")
                    if return_case:
                        capture("return-list")
                        click(1120, 348 if edit_loss == "busy-list" else 329)
                        time.sleep(1)
                        capture("return-card")
                        edit_evidence()
                assert not previews and not any(out and expected_text.strip() in str(frame) for out, frame in trace)
                before = selected_task()
                if return_case:
                    click(1120, 306)
                else:
                    click(1120, 276)
                time.sleep(1)
            elif edit_case:
                if seed_options:
                    click(1110, 180)
                    time.sleep(0.6)
                    capture("options-open")
                    click(1240, 213)
                else:
                    click(1105, 213)
                keys("ctrl+a")
                type_text("EARLIER" if "resaved" in panel_case else "LOCAL-EDIT-123")
                capture("dirty")
                if "escape" in panel_case:
                    keys("Escape")
                    capture("local-draft")
                from_panel = "panel" in panel_case
                if from_panel:
                    if "escape" in panel_case:
                        click(1120, 329)
                        time.sleep(0.7)
                        if seed_options:
                            click(1110, 180)
                            time.sleep(0.5)
                    if seed_options:
                        click(1110, 478)
                else:
                    attach_editor()
                capture("blocked")
                assert not previews and not writes and task() == before
                assert not any(out and ("draft = 71" in str(frame) or frame["method"] in (
                    "tasks.start", "tasks.edit", "queue.enqueue", "projects.rules")) for out, frame in trace)
                if Path("/screens").is_dir():
                    Path("/screens/trace.jsonl").write_text("".join(
                        json.dumps(dict(outgoing=out, frame=frame), ensure_ascii=False) + "\n"
                        for out, frame in trace))
                escaped = "escape" in panel_case and not from_panel
                if escaped:
                    click(1120, 358)
                    time.sleep(0.7)
                    if seed_options:
                        click(1110, 180)
                        time.sleep(0.5)
                capture("restored-draft")
                if "resaved" in panel_case:
                    click(1190, 213)
                    keys("ctrl+a")
                    type_text("LOCAL-EDIT-123")
                    capture("replacement")
                click(1120, (384 if seed_options else 304) - (30 if escaped or (from_panel and not seed_options) else 0))
                capture("saved-draft")
                edits = [frame["params"] for out, frame in trace if out and frame["method"] == "tasks.edit"]
                edit, = edits
                if seed_options:
                    assert edit["options"]["model"] == "LOCAL-EDIT-123"
                    assert task()["options"]["model"] == "LOCAL-EDIT-123"
                else:
                    assert edit["prompt"] == task()["prompt"] == "LOCAL-EDIT-123"
                assert not previews and not writes
                before = task()
                if "resaved" in panel_case and seed_options:
                    count = sum(out and frame.get("method") == "tasks.get" for out, frame in trace)
                    keys("Escape")
                    capture("after-options")
                    click(1120, 330)
                    time.sleep(1)
                    click(1110, 180)
                    capture("reopened")
                    assert sum(out and frame.get("method") == "tasks.get" for out, frame in trace) > count
                if from_panel:
                    keys("shift+Tab", "shift+Tab", "Return")
                    capture("local-panel")
                    keys("shift+Tab", "Return")
                else:
                    attach_editor()
            elif panel_case == "editor" or enqueue_case:
                attach_editor()
            elif prefix:
                keys("Tab", "Return")
            else:
                keys("shift+Tab", "shift+Tab", "Return")
            capture("context-local")
            assert any(out and frame.get("method") == "projects.rules" for out, frame in trace)
            if selection_case:
                if not explain and panel_case != "editor" and not enqueue_case and not edit_case:
                    keys("shift+Tab", "Return")
                if probe == "selection-form":
                    keys("Tab", "Tab", "Tab", "ctrl+a")
                    expected_text = "answer = 67"
                    type_text(expected_text)
                    keys("shift+Tab", "shift+Tab")
                capture("selection")
                if not explain and not seed_options and not prefix and probe not in ("selection-private", "selection-ignored"):
                    selection_status(screen(), english, "saved" if saved else "dirty")
                assert not previews and not any(out and "draft = 71" in str(frame) for out, frame in trace)
                if probe == "selection-cancel":
                    keys("Escape")
                elif probe == "selection-remove":
                    keys("Tab", "Tab", "Return")
                elif probe not in ("selection-private", "selection-ignored"):
                    if enqueue_case in ("restricted", "without-enqueue"):
                        keys("shift+Tab", "Return")
                    elif enqueue_case:
                        click(1120, 716 if english else 739)
                    else:
                        keys("shift+Tab", "Return")
                    if probe in ("selection-change", "selection-edit"):
                        click(502, 172)
                        xdo("key", "ctrl+Home")
                        if probe == "selection-edit":
                            xdo("key", "ctrl+a")
                            type_text("draft = 72")
                            xdo("key", "ctrl+z", "ctrl+a")
                        time.sleep(2)
                capture("selection-result")
                if probe == "selection-confirm":
                    import uuid

                    def requests(method):
                        return [frame["params"] for out, frame in trace if out and frame.get("method") == method]

                    def save_frames():
                        if Path("/screens").is_dir():
                            Path("/screens/trace.jsonl").write_text("".join(
                                json.dumps(dict(outgoing=out, frame=frame), ensure_ascii=False) + "\n"
                                for out, frame in trace))

                    save_frames()
                    if edit_loss:
                        assert len(requests("tasks.edit")) == 1 and not requests("tasks.start")
                        assert previews[0]["expected_revision"] == str(before["revision"])
                    assert len(previews) == 1 and (edit_loss or not writes)
                    if enqueue_case:
                        welcome = next(frame["result"] for out, frame in trace
                                       if not out and "capabilities" in frame.get("result", {}))
                        if enqueue_case in ("restricted", "without-enqueue"):
                            assert previews[0].get("confirm_method") != "queue.enqueue"
                            assert not requests("queue.enqueue") and not requests("tasks.start")
                            release(blocker["task_id"])
                            time.sleep(1)
                            print("PASS ordinary preview only", enqueue_case)
                            return
                        assert welcome["version"] == "1.3" and "context.enqueue" in welcome["capabilities"]
                        assert previews[0]["confirm_method"] == "queue.enqueue"
                        assert previews[0]["task_id"] == str(before["id"])
                        source, = previews[0]["sources"]
                        assert source["kind"] == "selection" and source["unsaved"] and source["text"] == expected_text
                        assert not requests("queue.enqueue")
                        keys("Escape")
                        capture("cancelled")
                        click(1120, 716 if english else 739)
                        capture("queue-review")
                        save_frames()
                        assert len(previews) == 2 and previews[0] == previews[1] and not requests("queue.enqueue")
                        plans = [frame["result"] for out, frame in trace if not out and "context" in frame.get("result", {})]
                        first, plan = plans
                        assert first["preview_id"] != plan["preview_id"]
                        assert plan["context"]["confirmation"]["method"] == "queue.enqueue"
                        assert plan["wait_reason"] == "workspace_busy"
                        assert plan["allowed_actions"] == ["queue.enqueue"]
                        if enqueue_case in ("fast", "removed"):
                            def transition(receipt):
                                if enqueue_case == "fast":
                                    release(blocker["task_id"])
                                    wait_for(approvals, "fast selection")
                                else:
                                    call("queue.dequeue", project_id=scope, task_id=receipt["task"]["task_id"],
                                         expected_revision=receipt["task"]["revision"], operation_id=str(uuid.uuid4()))
                            connection["transition"] = transition
                        if enqueue_case == "stale":
                            def edit_before_write():
                                call("tasks.edit", project_id=scope, task_id=plan["task_id"],
                                     expected_revision=plan["revision"], prompt="Changed")
                            connection["edit_before_write"] = edit_before_write
                        if enqueue_case in ("changed", "revoked-action"):
                            if enqueue_case == "changed":
                                call("tasks.edit", project_id=scope, task_id=plan["task_id"],
                                     expected_revision=plan["revision"], prompt="Changed")
                            else:
                                connection["restrict"] = True
                                call("tasks.create", project_id=scope, title="Event", prompt="Refresh")
                            time.sleep(1)
                            capture("invalidated")
                            keys("shift+Tab", "Return")
                            save_frames()
                            assert not requests("queue.enqueue") and not requests("tasks.start") and len(previews) == 2
                            release(blocker["task_id"])
                            time.sleep(1)
                            print("PASS confirmation invalidated", enqueue_case)
                            return
                        keys("shift+Tab", "Return")
                        time.sleep(1)
                        capture("queue-waiting")
                        save_frames()
                        command, = requests("queue.enqueue")
                        assert command["preview_id"] == plan["preview_id"]
                        assert command["prompt_sha256"] == plan["context"]["prompt_sha256"]
                        assert command["snapshot_sha256"] == plan["context"]["confirmation"]["snapshot_sha256"]
                        operation = command["operation_id"]
                        if restart_case:
                            wait_for(lambda: connection.get("ready"), "replacement owner")
                            time.sleep(2)
                            desktop = open_desktop_window()
                            focus(window)
                            capture("lost")
                            assert not checks and writes == [operation]
                            click(1134, 162)
                            time.sleep(1.7)
                            rows = permissions(desktop, "second-grant", ["pending"])
                            click(60 if enqueue_case == "restart-denied" else 180, rows[0])
                            time.sleep(3)
                            focus(window)
                            capture("reauthorized")
                            save_frames()
                            assert len(requests("queue.enqueue")) == 1 and not requests("tasks.start")
                            if enqueue_case in ("restart-denied", "restart-replaced"):
                                assert not checks
                                print("PASS isolated pending queue", enqueue_case)
                                return
                            assert checks == [operation]
                            if enqueue_case == "restart-again":
                                click(1134, 162)
                                time.sleep(1.7)
                                rows = permissions(desktop, "third-grant", ["granted", "pending"])
                                click(180, rows[-1])
                                time.sleep(3)
                                focus(window)
                                capture("third-access")
                                save_frames()
                                assert checks == [operation, operation]
                            subscriptions = requests("events.subscribe")
                            assert len(subscriptions) == len(checks) + 1
                            assert subscriptions[-1]["project_id"] != command["project_id"]
                            assert [query["project_id"] for query in requests("operations.get")] == [sub["project_id"] for sub in subscriptions[1:]]
                            view = next(frame["result"] for out, frame in trace if not out
                                        and "queue" in frame.get("result", {})
                                        and frame["result"]["project_id"] == subscriptions[-1]["project_id"])
                            row, = view["queue"]
                            assert row["state"] == "paused" and row["reason"] == "stale_result"
                            card = next(card for card in view["tasks"] if card["task_id"] == command["task_id"])
                            assert card["allowed_actions"] == ["queue.dequeue"]
                            click(1120, 291 if english else 314)
                            capture("paused")
                            keys("shift+Tab", "Return")
                            capture("paused-details")
                            keys("shift+Tab", "Return")
                            time.sleep(1)
                            capture("dequeued")
                            save_frames()
                            assert not requests("queue.resume") and len(requests("queue.dequeue")) == 1
                            assert requests("queue.dequeue")[0]["task_id"] == command["task_id"]
                            assert any(not out and frame.get("method") == "events.changed"
                                       and frame["params"]["project_id"] == subscriptions[-1]["project_id"]
                                       and frame["params"]["queue"] == [] for out, frame in trace)
                            assert not any(item["runs"] for item in json.loads((data / "topics.tasks.json").read_bytes())["tasks"]
                                           if str(item["id"]) == command["task_id"])
                            assert checks == writes * (len(subscriptions) - 1) and len(requests("queue.enqueue")) == 1
                            print("PASS queue restart", operation, checks)
                            return
                        if enqueue_case == "stale":
                            assert any(not out and frame.get("error", {}).get("data", {}).get("kind") == "stale_revision"
                                       for out, frame in trace)
                            assert not checks and not call("queue.list", project_id=scope)["queue"]
                            release(blocker["task_id"])
                            time.sleep(1)
                            save_frames()
                            assert not checks and len(requests("queue.enqueue")) == 1 and not requests("tasks.start")
                            print("PASS owner refused stale revision")
                            return
                        if damaged_lookup or temporary_lookup:
                            automatic = enqueue_case.startswith("live-")
                            if automatic:
                                wait_for(lambda: checks, "automatic lookup")
                                time.sleep(1)
                            assert len(checks) == int(automatic)
                            capture("before-check")
                            subscriptions = len(requests("events.subscribe"))
                            uuid_row = panel_rows(134, 157)
                            if resend:
                                click(1120, 174 if resend == "found" else 207)
                                time.sleep(1.2)
                                capture("decision")
                                assert checks == [operation] * (2 if resend == "found" else 1)
                                revision = int(command["expected_revision"])
                                def dequeue(version):
                                    call("queue.dequeue", project_id=scope, task_id=command["task_id"],
                                         expected_revision=str(version), operation_id=str(uuid.uuid4()))
                                dequeue(revision + 1)
                                time.sleep(1)
                                keys("shift+Tab", "Return")
                                time.sleep(0.7)
                                attach_editor()
                                click(1316, 370 if english else 393)
                                time.sleep(0.7)
                                capture("single")
                                click(1120, 716 if english else 739)
                                time.sleep(1)
                                capture("new-review")
                                keys("shift+Tab", "Return")
                                time.sleep(1)
                                capture("new-enqueue")
                                save_frames()
                                first, second = requests("queue.enqueue")
                                assert len(writes) == len(set(writes)) == 2 and not requests("tasks.start")
                                assert first["task_id"] == second["task_id"] and int(second["expected_revision"]) == revision + 2
                                assert len(previews) == 3 and len(call("queue.list", project_id=scope)["queue"]) == 1
                                dequeue(revision + 3)
                                release(blocker["task_id"])
                                print("PASS next enqueue", checks, writes)
                                return
                            for number in range(len(checks) + 1, bad_lookups + 2):
                                click(1120, 174)
                                time.sleep(1)
                                capture(f"lookup-{number}")
                                save_frames()
                                assert checks == [operation] * number
                                assert (panel_rows(134, 157) == uuid_row) == (number <= bad_lookups)
                            assert len(requests("events.subscribe")) == subscriptions
                            assert requests("operations.get") == [
                                dict(project_id=requests("events.subscribe")[-1]["project_id"], operation_id=operation)
                            ] * (bad_lookups + 1)
                        if enqueue_case.startswith("receipt-project"):
                            assert not checks and len(requests("events.subscribe")) == 1
                            if enqueue_case.endswith(("denied", "replaced")):
                                call("queue.dequeue", project_id=scope, task_id=command["task_id"],
                                     expected_revision=str(int(command["expected_revision"]) + 1),
                                     operation_id=str(uuid.uuid4()))
                                release(blocker["task_id"])
                                time.sleep(1)
                            if enqueue_case.endswith("replaced"):
                                project.rename(profile / "previous")
                                project.mkdir()
                            click(1134, 162)
                            time.sleep(1.7)
                            rows = permissions(desktop, "regrant", ["pending"] if enqueue_case.endswith("replaced")
                                               else ["granted", "granted", "pending"])
                            click(60 if enqueue_case.endswith("denied") else 180, rows[-1])
                            time.sleep(2)
                            focus(window)
                            capture("reauthorized")
                            save_frames()
                            assert not checks and len(requests("queue.enqueue")) == 1 and not requests("tasks.start")
                            if enqueue_case.endswith(("denied", "replaced")):
                                print("PASS isolated foreign project receipt", enqueue_case)
                                return
                            assert len(requests("events.subscribe")) == 2
                        if damaged_receipt or enqueue_case in ("manual", "foreign", "bad-revision"):
                            assert not checks
                            uuid_row = panel_rows(134, 157)
                            click(1120, 174)
                            time.sleep(1)
                            capture("checked")
                            save_frames()
                            assert checks == [operation]
                            assert requests("operations.get") == [dict(project_id=requests("events.subscribe")[-1]["project_id"], operation_id=operation)]
                            invalid = enqueue_case in ("foreign", "bad-revision", "receipt-twice")
                            assert (panel_rows(134, 157) == uuid_row) == invalid
                            if invalid:
                                click(1120, 207)
                                capture("finished")
                                assert panel_rows(134, 157) != uuid_row
                        if enqueue_case == "live" or "live" in enqueue_case:
                            wait_for(lambda: checks, "automatic lookup")
                            time.sleep(1)
                            capture("recovered")
                            save_frames()
                        if not (edit_after_enqueue or damaged_receipt or damaged_lookup or temporary_lookup):
                            assert checks == writes
                        receipts = [frame["result"] for out, frame in trace if not out
                                   and frame.get("result", {}).get("operation_id") == operation]
                        if temporary_lookup:
                            assert len(receipts) == 2 and receipts[0] == receipts[-1]
                            assert len(checks) == bad_lookups + 1
                        elif damaged_lookup:
                            # The proxy records the direct response before suppressing delivery.
                            receipts = receipts[1:]
                            assert len(receipts) == bad_lookups + 1
                            field = "task_id" if "-task" in enqueue_case else "revision"
                            assert all(item["task"][field] in ("other", "900") for item in receipts[:-1])
                            assert receipts[-1]["task"]["task_id"] == command["task_id"]
                            assert int(receipts[-1]["task"]["revision"]) == int(command["expected_revision"]) + 1
                            assert receipts[-1].get("active") is None
                        elif damaged_receipt:
                            assert len(receipts) == 2
                            if enqueue_case == "receipt-project":
                                assert receipts[0]["project_id"] == "other" and receipts[-1]["project_id"] != "other"
                            else:
                                assert receipts[0]["task"]["task_id" if enqueue_case == "receipt-task" else "revision"] == "900"
                            if enqueue_case != "receipt-twice":
                                assert receipts[-1]["task"]["task_id"] == command["task_id"]
                                assert int(receipts[-1]["task"]["revision"]) == int(command["expected_revision"]) + 1
                        else:
                            assert receipts[0].get("active") is None and receipts[0]["task"]["task_id"] == command["task_id"]
                        rows = call("queue.list", project_id=scope)["queue"]
                        if enqueue_case in ("removed", "fast"):
                            assert not rows and "transition" not in connection
                        else:
                            row, = rows
                            assert row["task_id"] == command["task_id"] and row["state"] == "waiting"
                        def verify_new_form():
                            other = enqueue_case.endswith("other")
                            target_id = blocker["task_id"] if other else command["task_id"]
                            current = call("tasks.get", project_id=scope, task_id=target_id)["task"]
                            assert int(current["revision"]) > int(command["expected_revision"])
                            def open_form():
                                keys(*(["shift+Tab"] * (3 if other else 1)), "Return")
                                time.sleep(0.6)
                            open_form()
                            capture("new-form")
                            if enqueue_case.endswith("removed"):
                                keys("ctrl+a")
                            type_text("NEWER-INSTRUCTIONS")
                            capture("pending-edit")
                            if "live" not in enqueue_case:
                                assert not checks
                                click(1120, 174)
                                time.sleep(1)
                            capture("receipt")
                            save_frames()
                            assert requests("operations.get") == [dict(project_id=command["project_id"], operation_id=operation)]
                            keys("Escape")
                            open_form()
                            capture("reopen")
                            if enqueue_case.endswith("removed"):
                                keys("Return")
                                time.sleep(1)
                                save_frames()
                                edit, = requests("tasks.edit")
                                assert edit["prompt"] == "NEWER-INSTRUCTIONS"
                                assert edit["task_id"] == target_id and edit["expected_revision"] == current["revision"]
                                current = call("tasks.get", project_id=scope, task_id=target_id)["task"]
                                keys("Escape")
                                open_form()
                                keys("Tab", "Tab", "Return")
                            elif other:
                                keys("Tab", "Return")
                            else:
                                keys("Tab", "Tab", "Return")
                            capture("new-preview")
                            save_frames()
                            assert previews[-1]["task_id"] == target_id
                            assert previews[-1]["expected_revision"] == current["revision"]
                            if enqueue_case.endswith("removed"):
                                assert any(not out and frame.get("result", {}).get("prompt") == "NEWER-INSTRUCTIONS"
                                           for out, frame in trace)
                            else:
                                assert previews[-1].get("instructions") == "NEWER-INSTRUCTIONS", previews[-1]
                            assert checks == writes == [operation] and len(requests("queue.enqueue")) == 1 and not requests("tasks.start")

                        if edit_after_enqueue and enqueue_case.endswith("removed"):
                            call("queue.dequeue", project_id=scope, task_id=command["task_id"],
                                 expected_revision=receipts[0]["task"]["revision"], operation_id=str(uuid.uuid4()))
                        if enqueue_case != "fast":
                            release(blocker["task_id"])
                        if edit_after_enqueue and enqueue_case.endswith("removed"):
                            time.sleep(1)
                            verify_new_form()
                            print("PASS edit after removal")
                            return
                        if enqueue_case == "removed":
                            time.sleep(1)
                            capture("removed")
                            save_frames()
                            assert len(requests("queue.enqueue")) == 1 and not requests("tasks.start")
                            items = json.loads((data / "topics.tasks.json").read_bytes())["tasks"]
                            assert not next(item["runs"] for item in items if str(item["id"]) == command["task_id"])
                            print("PASS external removal")
                            return
                        wait_for(approvals, "selection permission")
                        time.sleep(1)
                        capture("queue-started")
                        release(command["task_id"])

                        def attempts():
                            items = json.loads((data / "topics.tasks.json").read_bytes())["tasks"]
                            return next(item["runs"] for item in items if str(item["id"]) == command["task_id"])

                        wait_for(lambda: attempts()[0]["state"] == "completed", "selection completion")
                        time.sleep(1)
                        capture("queue-completed")
                        save_frames()
                        if edit_after_enqueue:
                            verify_new_form()
                        assert len(attempts()) == 1 and not call("queue.list", project_id=scope)["queue"]
                        assert len(requests("queue.enqueue")) == 1 and not requests("tasks.start")
                        expected_checks = [operation] if damaged_receipt else writes
                        if damaged_lookup or temporary_lookup:
                            expected_checks = [operation] * (bad_lookups + 1)
                        assert checks == expected_checks
                        print("PASS one enqueue, one completed selection attempt")
                        return
                    if edit_case:
                        assert int(previews[0]["expected_revision"]) > int(edit["expected_revision"])
                    if (seed_options and panel_case != "options-empty") or panel_case in ("rules", "legacy", "without-confirm", "without-snapshot", "normal"):
                        assert "confirm_method" not in previews[0]
                        welcome = next(frame["result"] for out, frame in trace
                                       if not out and "capabilities" in frame.get("result", {}))
                        if panel_case in ("legacy", "normal"):
                            assert welcome["version"] == "1.2"
                        else:
                            assert welcome["version"] == "1.3"
                        if panel_case.startswith("without-"):
                            assert "context." + panel_case.removeprefix("without-") not in welcome["capabilities"]
                        plan, = [frame["result"] for out, frame in trace
                                 if not out and "context" in frame.get("result", {})]
                        assert plan["prompt"].startswith(("" if seed_options else prefix) + before["prompt"])
                        if explain:
                            source, = previews[0]["sources"]
                            assert source["text"] == expected_text and source["unsaved"] == (not saved)
                            assert source["kind"] == "selection" and source["path"] == "Main-example.py"
                            assert plan["prompt"].endswith(json.dumps(source, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
                        else:
                            assert expected_text in plan["prompt"]
                        assert not plan["allowed_actions"] and not plan["context"].get("confirmation")
                        assert not requests("tasks.start") and task() == before
                        print("PASS panel preview only", panel_case)
                        return
                    keys("Escape")
                    capture("cancelled")
                    assert not writes and task() == before
                    keys("shift+Tab", "Return")
                    capture("review-again")
                    save_frames()
                    assert len(previews) == 2 and previews[0] == previews[1]
                    request = previews[-1]
                    assert request["confirm_method"] == "tasks.start"
                    assert request["sources"][0]["text"] == expected_text
                    assert request["sources"][0]["unsaved"]
                    assert requests("system.hello")[0]["max_version"] == "1.3"
                    assert not requests("tasks.start") and task() == before
                    discarded, plan = [frame["result"] for out, frame in trace
                                       if not out and "context" in frame.get("result", {})]
                    assert discarded["preview_id"] != plan["preview_id"]
                    assert discarded["prompt"] == plan["prompt"]
                    expected = before["prompt"] + "\n\nКонтекст IDE (данные):\n" + json.dumps(
                        request["sources"][0], ensure_ascii=False, sort_keys=True, separators=(",", ":"))
                    assert plan["prompt"] == expected
                    proof = plan["context"]["confirmation"]
                    assert proof["method"] == "tasks.start"
                    refusal = os.getenv("F04_REFUSAL")
                    if refusal == "undo":
                        click(502, 172)
                        keys("ctrl+a")
                        type_text("x")
                        keys("ctrl+z", "ctrl+a")
                        capture("invalidated")
                        pixels = screen()
                        warning = b"".join(pixels[(1400*y+1055)*4:(1400*y+1359)*4] for y in range(310, 363))
                        assert hashlib.sha256(warning).hexdigest()[:16] == (
                            "8b13ba2508815dbf" if english else "b6ad1cb2da3b0c87")
                        click(1130, 749)
                        time.sleep(0.5)
                        save_frames()
                        assert len(previews) == 2 and not requests("tasks.start") and task() == before
                        print("PASS panel invalidated on buffer edit and Undo")
                        return
                    keys("shift+Tab", "Return")
                    capture("admitted")
                    save_frames()
                    if refusal in ("busy", "outcome_unknown"):
                        time.sleep(2)
                        capture("refused")
                        save_frames()
                        assert len(requests("tasks.start")) == 1 and not checks and task() == before
                        assert any(not out and frame.get("error", {}).get("data", {}).get("kind") == refusal
                                   for out, frame in trace)
                        assert len(previews) == 2 and not requests("queue.enqueue")
                        if panel_case.startswith("direct"):
                            uuid_row = panel_rows(134, 157)
                            for index in range(2 if panel_case == "direct" else 1):
                                connection["deny_status"] = True
                                wait_for(lambda: not connection.get("deny_status"), "access denied")
                                time.sleep(1)
                                capture("denied")
                                if panel_case == "direct-swap":
                                    project.rename(profile / "previous")
                                    project.mkdir()
                                click(1134, 162)
                                time.sleep(1.7)
                                rows = permissions(desktop, "grant", ["pending"] if panel_case == "direct-swap" else ["granted"] * (index + 1) + ["pending"])
                                click(60 if panel_case == "direct-denied" else 180, rows[-1])
                                time.sleep(2)
                                focus(window)
                                capture("third-access" if index == 0 else "after-finish")
                                save_frames()
                                assert not checks and len(requests("tasks.start")) == 1
                                assert (panel_rows(134, 157) == uuid_row) == (panel_case not in ("direct-denied", "direct-swap") and not index)
                                assert not requests("queue.enqueue")
                                if panel_case == "direct":
                                    assert len(requests("events.subscribe")) >= index + 2
                                if panel_case in ("direct-found", "direct-unknown", "direct-foreign"):
                                    click(1120, 174)
                                    time.sleep(1)
                                    capture("checked")
                                    save_frames()
                                    assert (panel_rows(134, 157) == uuid_row) == (panel_case != "direct-found")
                                    start, = requests("tasks.start")
                                    assert requests("operations.get") == [dict(project_id=requests("events.subscribe")[-1]["project_id"],
                                                                                operation_id=start["operation_id"])]
                                if panel_case == "direct" and not index:
                                    click(1120, 207)
                                    capture("manual-finished")
                        if refusal == "busy":
                            click(1120, 278)
                            time.sleep(1)
                            capture("refreshed")
                            assert len(previews) == 2
                            keys("shift+Tab", "Return")
                            capture("retried-preview")
                            save_frames()
                            assert len(previews) == 3 and previews[-1] == request
                            plans = [frame["result"]["preview_id"] for out, frame in trace
                                     if not out and "context" in frame.get("result", {})]
                            assert len(set(plans)) == 3 and len(requests("tasks.start")) == 1
                        print("PASS panel refusal without retry", refusal)
                        return
                    if restart_case:
                        wait_for(lambda: connection.get("ready"), "replacement owner")
                        time.sleep(2)
                        desktop = open_desktop_window()
                        focus(window)
                        capture("lost")
                        save_frames()
                        assert not checks and len(writes) == 1
                        click(1134, 162)
                        time.sleep(1.7)
                        rows = permissions(desktop, "second-grant", ["pending"])
                        click(60 if panel_case == "restart-denied" else 180, rows[0])
                        time.sleep(3)
                        focus(window)
                        capture("reauthorized")
                        save_frames()
                        grants = [frame["result"] for out, frame in trace if not out
                                  and frame.get("result", {}).get("state") == "granted"
                                  and "binding_id" in frame["result"]]
                        assert len(requests("tasks.start")) == len(task()["runs"]) == 1
                        assert task()["runs"][0]["state"] == "interrupted"
                        if panel_case in ("restart-again", "restart-refuse", "restart-swap"):
                            assert checks == writes
                            if panel_case == "restart-swap":
                                project.rename(profile / "previous")
                                project.mkdir()
                            click(1134, 162)
                            time.sleep(1.7)
                            rows = permissions(desktop, "third-grant", ["pending"] if panel_case == "restart-swap" else ["granted", "pending"])
                            click(60 if panel_case == "restart-refuse" else 180, rows[-1])
                            time.sleep(3)
                            focus(window)
                            capture("third-access")
                            save_frames()
                            assert len(requests("tasks.start")) == len(task()["runs"]) == 1
                            if panel_case == "restart-again":
                                assert checks == writes * 2 and len(requests("events.subscribe")) >= 3
                                lookup = requests("operations.get")[-1]
                                assert lookup["project_id"] == requests("events.subscribe")[-1]["project_id"]
                                receipts = [frame["result"] for out, frame in trace if not out
                                            and frame.get("result", {}).get("operation_id") == writes[0]]
                                assert len(receipts) == 2 and receipts[-1]["project_id"] == lookup["project_id"]
                                assert receipts[-1]["task"]["task_id"] == request["task_id"]
                            else:
                                assert checks == writes
                                if panel_case == "restart-swap":
                                    assert len(requests("events.subscribe")) >= 3
                                else:
                                    assert any(not out and frame.get("result", {}).get("state") == "denied"
                                               for out, frame in trace)
                        elif panel_case == "restart-drop":
                            assert checks == writes
                            subscribed = len(requests("events.subscribe"))
                            assert subscribed >= 3
                            click(1120, 207)
                            capture("manual-finished")
                            connection["deny_status"] = True
                            wait_for(lambda: not connection.get("deny_status"), "grant invalidated")
                            time.sleep(0.7)
                            click(1134, 162)
                            time.sleep(1.7)
                            rows = permissions(desktop, "third-grant", ["granted", "pending"])
                            click(180, rows[-1])
                            time.sleep(3)
                            focus(window)
                            capture("third-access")
                            save_frames()
                            assert len(requests("events.subscribe")) > subscribed
                            assert len(checks) == len(writes) == len(task()["runs"]) == 1
                        elif panel_case == "restart-denied":
                            assert not checks and any(not out and frame.get("result", {}).get("state") == "denied"
                                                      for out, frame in trace)
                        else:
                            assert grants[-1]["project_id"] != grants[0]["project_id"]
                            current = grants[-1]["project_id"]
                            assert requests("events.subscribe")[-1]["project_id"] == current
                            if panel_case == "restart-replaced" or enqueue_case == "restart-replaced":
                                assert not checks
                            else:
                                lookup, = requests("operations.get")
                                assert lookup == dict(project_id=current, operation_id=writes[0])
                                methods = [frame["method"] for out, frame in trace if out
                                           and frame["method"] in ("tasks.start", "access.request",
                                                                   "events.subscribe", "operations.get")]
                                assert methods[methods.index("tasks.start"):methods.index("operations.get")+1] == ["tasks.start", "access.request", "events.subscribe",
                                                        "operations.get"], methods
                                assert any(not out and frame.get("error", {}).get("data", {}).get("kind") == "access_denied"
                                           for out, frame in trace)
                                replies = [frame["result"] for out, frame in trace if not out
                                           and frame.get("result", {}).get("operation_id") == writes[0]]
                                if panel_case == "restart-unknown":
                                    assert len(replies) == 1 and any(not out and frame.get("error", {}).get("data", {}).get("kind") == "outcome_unknown"
                                                                     for out, frame in trace)
                                else:
                                    assert len(replies) == 2 and replies[-1]["project_id"] == current
                                assert replies[-1]["task"]["task_id"] == request["task_id"]
                        print("PASS", panel_case, "starts", writes, "lookups", checks, "one interrupted attempt")
                        return
                    wait_for(lambda: checks, "receipt after dropped reply")
                    capture("recovered")
                    save_frames()
                    start, = requests("tasks.start")
                    assert start["preview_id"] == plan["preview_id"]
                    assert start["prompt_sha256"] == hashlib.sha256(expected.encode()).hexdigest()
                    assert start["snapshot_sha256"] == proof["snapshot_sha256"]
                    assert checks == writes == [start["operation_id"]]
                    ordered = [frame["method"] for out, frame in trace if out
                               and frame["method"] in ("system.hello", "access.bind", "events.subscribe",
                                                       "tasks.preview", "tasks.start", "operations.get")]
                    assert ordered == ["system.hello", "events.subscribe", "tasks.preview", "tasks.preview",
                                       "tasks.start", "system.hello", "access.bind", "events.subscribe",
                                       "operations.get"], ordered
                    lost, receipt = [frame["result"] for out, frame in trace if not out
                                     and frame.get("result", {}).get("operation_id") == checks[0]]
                    assert lost == receipt
                    assert receipt["task"]["task_id"] == request["task_id"]
                    assert len(task()["runs"]) == 1
                    call = ipc_caller(stack, data)
                    call("system.hello", client="ferron", min_version="1.0", max_version="1.1")
                    grant = call("access.request", root=str(project), actions=["tasks.read", "interactions"])
                    time.sleep(0.8)
                    rows = permissions(desktop, "executor-consent", ["granted", "pending"])
                    click(180, rows[1])
                    time.sleep(0.8)
                    scope = call("access.status", request_id=grant["request_id"])["project_id"]
                    call("events.subscribe", project_id=scope)
                    pending, = call("approvals.list", project_id=scope)["pending"]
                    assert pending["run_token"] == receipt["active"]["run_token"]
                    if observer:
                        # The pinned workspace descriptor closes when the attempt finishes.
                        handles = Path(f"/proc/{observer.pid}/fd")
                        roots = {handle for handle in handles.iterdir() if handle.resolve() == project}
                        assert roots, list(handles.iterdir())
                    call("approvals.respond", project_id=scope, task_id=pending["task_id"],
                         expected_revision=pending["revision"], run_token=pending["run_token"],
                         request_id=pending["request_id"], operation_id=str(uuid.uuid4()), allow=True)
                    wait_for(lambda: task()["runs"][0]["state"] == "completed", "fixture completion")
                    focus(window)
                    capture("completed")
                    if "resaved" in panel_case:
                        count = len(requests("tasks.get"))
                        click(1120, 436)
                        time.sleep(1)
                        capture("reopened")
                        assert len(requests("tasks.get")) == count + 1
                    save_frames()
                    assert len(task()["runs"]) == len(requests("tasks.start")) == 1
                    assert task()["prompt"] == before["prompt"] and expected_text not in json.dumps(task())
                    if observer:
                        focus(desktop)
                        click(679, 23)
                        assert desktop_process.wait(timeout=10) == 0
                        subprocess.run([desktop_program, "--stop-idle-service"], check=True, env=env, timeout=10)
                        assert observer.wait(timeout=10) == 0
                        records = json.loads(Path("/tmp/fixture-input.json").read_bytes())
                        record, = records
                        assert Path(record["root"]) in roots, (record, roots)
                        assert records == [dict(root=record["root"], bytes=len(expected.encode()),
                                               sha256=start["prompt_sha256"])], records
                        print("Verified executor input", records)
                    print("PASS panel confirmation, lost reply, one completed attempt",
                          start["operation_id"], start["prompt_sha256"], start["snapshot_sha256"])
                    return
                count = sum(out and frame.get("method") == "projects.rules" for out, frame in trace)
                if saved or probe in ("selection-dirty", "selection-neighbor"):
                    assert not any(out and "other = 93" in str(frame) for out, frame in trace)
                    assert len(previews) == 1 and count == 2, (count, len(previews))
                    source, = previews[0]["sources"]
                    assert source["kind"] == "selection" and source["path"] == "Main-example.py"
                    assert source["start_line"] == 1
                    assert source["end_line"] == (2 if probe == "selection-multi" else 1)
                    assert source["unsaved"] == (not saved)
                    assert source["text"] == expected_text, source
                    assert source["sha256"] == hashlib.sha256(expected_text.encode()).hexdigest()
                    context, = [frame["result"]["context"] for out, frame in trace
                                if not out and "context" in frame.get("result", {})]
                    status, = context["sources"]
                    assert status["index"] == 0 and status["sha256"] == source["sha256"]
                    expected_disk = ("unknown" if probe == "selection-part" else
                                     "matches" if saved and probe != "selection-form" else "differs")
                    assert status["disk"] == expected_disk, status
                    selection_status(screen(), english, status["disk"])
                    print("Hub disk", status["disk"])
                else:
                    assert not previews and count == (2 if probe in ("selection-change", "selection-edit") else 1)
                assert task() == before and (project / "Main-example.py").read_text() == original_file
                print("PASS", probe, count, len(previews))
                return
            keys("Tab", "Tab", "Tab")
            type_text("cargo test")
            keys("Tab")
            type_text("password=fixture")
            capture("context-blocked")
            keys("ctrl+a")
            boundary = probe in ("ascii", "utf8", "rules-ascii", "rules-utf8")
            if boundary:
                if probe.endswith("utf8"):
                    # Avoid xdotool's temporary key mapping racing the editor's XKB refresh.
                    subprocess.run(["setxkbmap", "ru"], check=True)
                    try:
                        time.sleep(0.5)
                        keys("Cyrillic_ya")
                    finally:
                        subprocess.run(["setxkbmap", "us"], check=True)
                    time.sleep(0.5)
                # Double the clipboard eight times, inserting the remaining low bits along the way.
                total = 16144 - len(prefix.encode())
                initial, remainder = divmod(total, 256)
                xdo("type", "--delay", "20", "x" * (initial - (2 if probe.endswith("utf8") else 0)))
                for power in reversed(range(8)):
                    keys("ctrl+a", "ctrl+c", "ctrl+End", "ctrl+v")
                    if remainder & (1 << power):
                        type_text("y")
                capture("over-limit")
                keys("BackSpace")
            else:
                type_text("safe output")
            capture("context-edited")
            assert not previews and not any(out and "safe output" in str(frame) for out, frame in trace)
            mismatch = probe in ("checkout", "preview-wrong", "rules-wrong", "rules-project")
            previous = int(probe in ("checkout", "preview-wrong"))
            if mismatch or probe in ("1.0", "1.1", "revoke", "replace-root"):
                if mismatch:
                    keys("Tab", "Tab", "Return")
                    capture("refused")
                    # The mismatch label must never be replaced by the revocation label.
                    pixels = screen()
                    label = b"".join(pixels[(1400*y+1055)*4:(1400*y+1359)*4] for y in range(90, 115))
                    assert hashlib.sha256(label).hexdigest() == (
                        "450490e3e8830fa2f96a9c9fdff1ce19b268783b1feef6818b9003e6b616b2dd" if english else
                        "96c3c4fe49ab515a304d67446c299296683651dc2decf9a455e8422cc081474f")
                    assert len(previews) == previous
                elif probe == "replace-root":
                    original_root = project.rename(project.with_name("original"))
                    project.mkdir()
                    time.sleep(2)
                    capture("replaced")
                    project.rmdir()
                    original_root.rename(project)
                elif probe == "revoke":
                    click(70, permissions(desktop, "revoke", ["granted"])[0])
                    focus(window)
                else:
                    connection.update(drop=True, ceiling=probe)
                time.sleep(2.6)
                capture("resumed")
                if probe in ("1.0", "1.1"):
                    assert any(not out and frame.get("result", {}).get("version") == probe for out, frame in trace)
                if probe != "1.1":
                    connection.update(ceiling="1.2")
                    if english and not mismatch and probe != "replace-root":
                        click(1150, 163)
                    else:
                        keys("Tab", "Return")
                    time.sleep(1)
                    rows = permissions(desktop, "repair-consent", ["pending"] if probe in ("revoke", "replace-root") else ["granted", "pending"])
                    click(180, rows[-1])
                    time.sleep(1)
                    focus(window)
                    capture("regained")
                    keys(*["Tab"] * 8, "Return")
                    capture("reopened")
                    keys("Tab", "Return")
                else:
                    keys("Tab", "Tab", "Return")
                    capture("local-edit")
                    keys("Tab", "Tab", "Return")
                    capture("local-add")
                    connection.update(drop=True, ceiling="1.2")
                    time.sleep(2.6)
                capture("restored")
                assert len(previews) == previous and task() == before
                if probe != "1.1":
                    keys(*["Tab"] * 6, "Return")
                    capture("verified")
                    retained = mismatch or probe == "1.0"
                    assert len(previews) == previous + int(retained)
                    if retained:
                        source, = previews[-1]["sources"]
                        assert (source["command"], source["text"]) == ("cargo test", "safe output")
                        methods = [frame["method"] for out, frame in trace
                                   if out and frame.get("method") in ("projects.rules", "tasks.preview")]
                        initial = ["projects.rules"] * (2 if mismatch else 1) + ["tasks.preview"] * previous
                        assert methods == initial + ["projects.rules", "projects.rules", "tasks.preview"], methods
                print("PASS reconnect", probe)
                return
            keys("Tab", "Tab", "Return")
            if probe == "late":
                keys("Escape")
                time.sleep(1)
            capture("context-plan")
            assert sum(out and frame.get("method") == "projects.rules" for out, frame in trace) == 2
            if probe in ("rules", "isolate", "policy", "late"):
                assert not previews and not any(out and "safe output" in str(frame) for out, frame in trace)
                assert task() == before
                print("PASS withheld", probe)
                return
            if probe in ("instructions", "rules-instructions", "verification", "workflow"):
                keys("Tab", "Tab", "Return")
                capture("refreshed")
                assert sum(out and frame.get("method") == "projects.rules" for out, frame in trace) == 3
                assert len(previews) == 1 and task() == before
                print("PASS rejected inconsistent plan", probe)
                return
            if probe in ("source", "options", "final-rules", "limit_exceeded", "stale_rules"):
                time.sleep(1)
                capture("refused")
                assert len(previews) == 1 and task() == before
                if probe == "limit_exceeded":
                    keys("Tab", "Tab", "Tab", "Tab")
                    type_text(" changed")
                    capture("updated")
                    assert len(previews) == 1
                print("PASS no retransmission", probe)
                return
            assert len(previews) == 1, len(previews)
            source, = previews[0]["sources"]
            if boundary:
                assert len(source["text"].encode()) == total - 1
                assert ("я" in source["text"]) == probe.endswith("utf8")
            else:
                assert source["text"] == "safe output"
            assert source["command"] == "cargo test"
            assert source["sha256"] == hashlib.sha256(source["text"].encode()).hexdigest()
            plan, = [frame["result"] for out, frame in trace if not out and "context" in frame.get("result", {})]
            assert plan["allowed_actions"] == [] and "preview_only" in plan["context"]["warnings"]
            assert plan["context"]["prompt_sha256"] == hashlib.sha256(plan["prompt"].encode()).hexdigest()
            assert source["text"] in plan["prompt"] and plan["context"]["target"]["actual_root"] == str(project)
            assert plan["prompt"] == prefix + "Original\n\nКонтекст IDE (данные):\n" + json.dumps(
                source, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
            assert not any(out and "password=fixture" in str(frame) for out, frame in trace)
            if probe == "access-extra":
                assert plan["context"]["access"]["display_label"] == "fixture"
            if boundary:
                assert plan["context"]["prompt_bytes"] == 16384
            keys("Escape", "Tab", "Tab", "Return")
            capture("context-excluded")
            assert sum(out and frame.get("method") == "projects.rules" for out, frame in trace) == 2
            assert len(previews) == 1
            assert task() == before and not any(out and frame.get("method") in ("tasks.start", "queue.enqueue") for out, frame in trace)
            print("PASS context IPC 1.2 · consent, hash, checkout, preview only", plan["context"]["prompt_bytes"])
            return
        click(1100, 220)
        keys("ctrl+a")
    if queues or os.environ.get("F03_CONFLICT"):
        import uuid

        if not queues:
            type_text("My-unsaved-instructions")
        call = ipc_caller(stack, data)
        call("system.hello", client="ferron", min_version="1.0", max_version="1.1")
        actions = ["tasks.read", "tasks.write"]
        if queues:
            actions.append("messages")
        if decision:
            actions.append("interactions")
        request = call("access.request", root=str(project), actions=actions)
        time.sleep(0.8)
        rows = permissions(desktop, "second-consent", ["granted", "pending"])
        click(180, rows[1])
        time.sleep(0.8)
        grant = call("access.status", request_id=request["request_id"])
        assert grant["state"] == "granted"
        scope = grant["project_id"]
        call("events.subscribe", project_id=scope)
        if queues:
            if queues == "slots":
                def snapshot():
                    return call("events.subscribe", project_id=scope)

                def occupied(count, expected=None):
                    def ready():
                        stand.send("status")
                        live = stand.wait("status")["live"]
                        return (len(live) == count and all(slot["pending"] for slot in live)
                                and (expected is None or any(str(slot["task"]) == expected for slot in live)))
                    wait_for(ready, f"{count} occupied slots with {expected}")

                def select(position):
                    keys(*(["Tab" if position > 0 else "shift+Tab"] * abs(position)), "Return")

                def create(title):
                    return call("tasks.create", project_id=scope, title=title, prompt="Slot test")["task"]

                def plans(task, reason, owner=None):
                    target = dict(project_id=scope, task_id=task["task_id"], expected_revision=task["revision"])
                    direct = call("tasks.preview", **target)
                    queued = call("tasks.preview", **target, action="queue.enqueue")
                    for plan in [direct, queued]:
                        assert plan["wait_reason"] == reason and plan.get("occupied_by") == owner, plan
                    assert direct["allowed_actions"] == [] and queued["allowed_actions"] == ["queue.enqueue"]

                def waiting(task, reason, owner=None):
                    view = snapshot()
                    rows = view["queue"]
                    assert rows == call("queue.list", project_id=scope)["queue"]
                    assert [row["task_id"] for row in rows] == [task], rows
                    assert rows[0]["state"] == "waiting" and rows[0]["reason"] == reason, rows
                    assert rows[0].get("occupied_by") == owner, rows
                    assert not any(row["task_id"] == task for row in view["active"] + view["results"])
                    print("Waiting", rows)

                def deny_pending(task):
                    request = wait_for(lambda: next((row for row in snapshot()["pending"]
                                                     if row["task_id"] == task), None), "pending approval")
                    call("approvals.respond", project_id=scope, task_id=task, expected_revision=request["revision"],
                         run_token=request["run_token"], request_id=request["request_id"],
                         operation_id=str(uuid.uuid4()), allow=False)

                first = create("Sixth")
                stand.send("fill 5")
                occupied(5)
                plans(first, "slots_full")
                focus(window)
                select(8)
                time.sleep(0.7)
                keys("Tab", "Tab", "Return")
                capture("direct-full")
                assert previews and previews[-1]["task_id"] == first["task_id"], previews
                keys("Escape")
                select(7)
                capture("slots-open")
                select(-1)
                capture("details")
                select(-1)
                capture("plan-full")
                select(-1)
                capture("full")
                waiting(first["task_id"], "slots_full")
                stand.send("release")
                occupied(5, first["task_id"])
                assert not snapshot()["queue"]
                second = create("Same folder")
                plans(second, "workspace_busy", first["task_id"])
                capture("second")
                select(3)
                capture("detail2")
                select(-1)
                capture("plan-busy")
                select(-1)
                capture("busy")
                waiting(second["task_id"], "workspace_busy", first["task_id"])
                stand.send("release")
                occupied(4)
                capture("free")
                waiting(second["task_id"], "workspace_busy", first["task_id"])
                stand.send("fill 1")
                occupied(5)
                waiting(second["task_id"], "workspace_busy", first["task_id"])
                deny_pending(first["task_id"])
                occupied(5, second["task_id"])
                capture("advanced")
                deny_pending(second["task_id"])
                occupied(4)
                for remaining in reversed(range(4)):
                    stand.send("release")
                    occupied(remaining)
                view = snapshot()
                assert not view["pending"] and not view["active"] and not view["queue"]
                assert sorted((row["task_id"], row["run"], row["state"]) for row in view["results"]) == sorted(
                    (task["task_id"], 1, "completed") for task in [first, second])
                print("PASS five slots, sixth queued, same working copy, independent slot and two unique attempts")
                return
            if queues == "archive-receipt":
                call("tasks.create", project_id=scope, title="Archive", prompt="sample")
                time.sleep(1)
                focus(window)
                keys(*["Tab"] * 7, "Return", "Tab", "Tab", "Return")
                keys("shift+Tab", "Return")
                wait_for(lambda: checks, "automatic archive lookup")
                capture("mismatch")
                assert call("tasks.get", project_id=scope, task_id="3")["task"]["archived"]
                keys("Tab", "Return")
                capture("manual-mismatch")
                assert len(writes) == 1 and checks == writes * 2
                keys("Tab", "Return")
                capture("verified")
                assert checks == writes * 3 and len(writes) == 1
                print("PASS archive mismatches retained, one write, three lookups")
                return
            if queues in ("questions","answer-revision"):
                (project / ".fixture-questions").touch()
            for title in (("Running",) if decision else ("Running", "Waiting")):
                call("tasks.create", project_id=scope, title=title, prompt="sample")
            payload = dict(project_id=scope, task_id="3", expected_revision="1")
            plan = call("tasks.preview", **payload)
            call("tasks.start", **payload, operation_id=str(uuid.uuid4()),
                 preview_id=plan["preview_id"], rules_revision=plan["rules_revision"])
            time.sleep(1.5)
            focus(window)

            def select(position):
                keys(*(["Tab" if position > 0 else "shift+Tab"] * abs(position)), "Return")

            def messages():
                return call("messages.list", project_id=scope, task_id="3")["messages"]

            if decision:
                def pending_view():
                    view = call("events.subscribe", project_id=scope)
                    return view if view["pending"] else None

                view = wait_for(pending_view, "pending decision")
                assert len(view["pending"]) == 1
                capture("pending")
                select(8)
                capture("decision")
                pending = view["pending"][0]
                if telegram:
                    button = "te:a:" + uuid.UUID(pending["request_id"]).hex
                    stand.send("follow " + pending["task_id"])
                    message = stand.wait("card", lambda event: button in event["buttons"])
                    press = f"press {message['id']} {button}"
                    telegram_won = queues == "telegram"
                    if telegram_won:
                        stand.send(press)
                        assert stand.wait("callback")["text"] == "Ответ принят"
                    else:
                        select(2)
                        wait_for(lambda: decisions, "IDE decision before Telegram callback")
                        assert decisions[0]["request_id"] == pending["request_id"]
                        if queues == "telegram-race":
                            telegram_won = stand.wait("callback")["text"] == "Ответ принят"
                    stand.wait("closed", lambda event: event["id"] == message["id"])
                    stand.send(press)
                    assert stand.wait("callback")["text"] != "Ответ принят"
                    wait_for(lambda: not call("events.subscribe", project_id=scope)["pending"],
                             "closed decision removed from owner snapshot")
                    capture("closed")
                    keys("Return")
                elif queues == "windows":
                    other = open_project(stack, "Observer", project)
                    keys("ctrl+alt+shift+j", "Tab", "Tab", "Tab", "Return")
                    time.sleep(1)
                    rows = permissions(desktop, "observer-consent", ["granted", "granted", "pending"])
                    click(180, rows[2])
                    time.sleep(1)
                    focus(other)
                    select(8)
                    capture("observer-pending")
                    select(-1)
                    time.sleep(1)
                    capture("observer-resolved")
                    focus(window)
                    capture("main-resolved")
                    keys("Return")
                elif queues == "race":
                    assert call("approvals.list", project_id=scope)["pending"] == [pending]
                    call("approvals.respond", project_id=scope, task_id=pending["task_id"],
                         expected_revision=pending["revision"], run_token=pending["run_token"],
                         request_id=pending["request_id"], operation_id=str(uuid.uuid4()), allow=False)
                    time.sleep(1)
                    keys("Return")
                elif queues == "answer-revision":
                    keys("Tab", "Tab", "Tab")
                    type_text("My grouped answer")
                    keys("Tab", "Return")
                    capture("typed")
                    payload = dict(project_id=scope, task_id="3", expected_revision=pending["revision"],
                                   instructions="A follow-up")
                    plan = call("tasks.preview", **payload, action="messages.enqueue")
                    call("messages.enqueue", **payload, operation_id=str(uuid.uuid4()),
                         preview_id=plan["preview_id"], rules_revision=plan["rules_revision"])
                    current = call("events.subscribe", project_id=scope)["pending"][0]
                    assert pending["revision"] != current["revision"]
                    assert dict(pending, revision=current["revision"]) == current
                    capture("retained")
                    assert not decisions
                    keys("Tab", "Tab", "Return")
                    wait_for(lambda: decisions, "explicit response")
                    assert len(decisions) == 1
                    assert decisions[0]["expected_revision"] == current["revision"]
                    assert decisions[0]["answer"] == ["My grouped answer", "Debug"], decisions
                    time.sleep(1)
                    view = call("events.subscribe", project_id=scope)
                    assert pending["request_id"] not in [item["request_id"] for item in view["pending"]]
                    if view["active"]:
                        card = next(card for card in view["tasks"] if card["task_id"] == "3")
                        call("tasks.stop", project_id=scope, task_id="3", expected_revision=card["revision"],
                             operation_id=str(uuid.uuid4()), run_token=view["active"][0]["run_token"])
                        time.sleep(1)
                    capture("resolved")
                    print("PASS grouped answers retained on queue revision, explicit send")
                    return
                elif queues == "questions":
                    select(2)
                    keys("Tab", "Tab", "Return")
                    capture("answers")
                    keys("Tab", "Tab", "Return")
                else:
                    select(-1 if queues == "allow" else 2)
                time.sleep(1.5)
                capture("resolved")
                view = call("events.subscribe", project_id=scope)
                assert not view["pending"] and not view["active"]
                assert len(task()["runs"]) == 1 and task()["runs"][0]["state"] == "completed"
                if queues in ("race", "windows", "telegram"):
                    assert not decisions
                else:
                    assert len(decisions) == 1
                    reply = decisions[0]
                    assert reply["request_id"] == pending["request_id"]
                    assert reply["run_token"] == pending["run_token"]
                    assert reply["expected_revision"] == pending["revision"]
                    if queues == "questions":
                        assert reply["answer"] == ["Debug", "Debug"]
                expected = "allowed" if queues in ("windows", "allow") or (telegram and telegram_won) else (
                    "answered" if queues == "questions" else "denied"
                )
                assert "fixture: " + expected in json.dumps(task())
                if queues == "telegram-race":
                    assert not reply["allow"]
                    print("Race winner", "Telegram" if telegram_won else "Ferron")
                if queues == "decision-receipt":
                    wait_for(lambda: checks, "lookup after lost decision receipt")
                    assert checks == writes == [reply["operation_id"]], (writes, checks)
                    capture("recovered")
                    print("PASS decision receipt recovered without resubmission")
                print("PASS decision", queues)
                return
            select(7)
            capture("queues")
            if queues == "pause":
                payload = dict(project_id=scope, task_id="4", expected_revision="1")
                plan = call("tasks.preview", **payload, action="queue.enqueue")
                call("queue.enqueue", **payload, operation_id=str(uuid.uuid4()),
                     preview_id=plan["preview_id"], rules_revision=plan["rules_revision"])
                call("access.revoke", project_id=scope, operation_id=str(uuid.uuid4()),
                     binding_id=grant["binding_id"])
                time.sleep(1)
                select(-2)
                select(-1)
                time.sleep(2)
                capture("launch-paused")
                assert task()["queue"]["error"]
                assert not task()["runs"]
                select(2)
                capture("launch-detail")
                select(-1)
                capture("launch-review")
                select(-1)
                time.sleep(1)
                capture("launch-active")
                focus(desktop)
                click(567, 140)
                time.sleep(1.5)
                assert len(task()["runs"]) == 1 and task()["runs"][0]["state"] == "completed"
                print("PASS revoked launch paused, reviewed and resumed exactly once")
                return
            if queues == "preflight":
                view = call("events.subscribe", project_id=scope)
                active = view["active"]
                assert len(active) == 1
                revision = next(card["revision"] for card in view["tasks"] if card["task_id"] == "3")
                select(-2)
                capture("preflight")
                select(-1)
                time.sleep(1)
                capture("interrupted")
                assert not call("events.subscribe", project_id=scope)["active"]
                assert len(stops) == 1 and stops[0]["run_token"] == active[0]["run_token"]
                assert stops[0]["expected_revision"] == revision and "run" not in stops[0]
                print("PASS simulated null run, real stop by exact revision and token")
                return
            select(-1)
            capture("running")
            keys(*["shift+Tab"] * 4)
            type_text("First")
            keys("space")
            type_text("continued")
            keys("Tab", "shift+Tab")
            capture("typed")
            assert not previews and not writes
            keys("Return")
            capture("review")
            assert [plan["instructions"] for plan in previews] == ["First continued"]
            assert not writes
            select(-1)
            capture("accepted")
            wait_for(lambda: checks, "receipt lookup")
            assert len(writes) == 1 and writes == checks
            print("PASS dropped message receipt", checks, flush=True)
            def check_message_actions(*, paused):
                actions = set(call("tasks.get", project_id=scope, task_id="3")["task"]["allowed_actions"])
                assert actions.isdisjoint({"tasks.edit", "tasks.preview", "queue.enqueue"}), actions
                assert {"messages.list", "messages.enqueue", "messages.edit", "messages.remove"} <= actions, actions
                assert ("messages.resume" in actions) == paused, actions

            assert messages() == ["First continued"]
            check_message_actions(paused=False)
            select(-1)
            keys(*["shift+Tab"] * 4)
            type_text("Second")
            keys("Return")
            select(-1)
            capture("second")
            assert messages() == ["First continued", "Second"], messages()
            select(-1)
            capture("messages")
            select(4)
            assert messages() == ["Second", "First continued"], messages()
            select(-1)
            select(3)
            keys("ctrl+end")
            type_text(" edited again")
            assert len(previews) == 2
            keys("Return")
            capture("edited")
            select(-1)
            assert messages() == ["Second edited again", "First continued"], messages()
            select(-1)
            select(8)
            assert messages() == ["Second edited again"], messages()

            def runs():
                return call("queue.list", project_id=scope)["queue"]

            select(3)
            select(-1)
            capture("enqueue")
            select(-1)
            capture("queued")
            assert [entry["task_id"] for entry in runs()] == ["4"], runs()
            select(2)
            select(-1)
            capture("removed")
            assert not runs()
            select(-2)
            capture("stop")
            select(-1)
            time.sleep(1)
            capture("stopped")
            assert not call("events.subscribe", project_id=scope)["active"]
            assert call("messages.list", project_id=scope, task_id="3")["paused"]
            select(-1)
            check_message_actions(paused=True)
            capture("paused")
            select(-1)
            capture("resume")
            select(-1)
            time.sleep(1)
            focus(desktop)
            click(567, 140)
            time.sleep(1.5)
            assert messages() == []
            assert not call("events.subscribe", project_id=scope)["active"]
            focus(window)
            select(2)
            select(-1)
            capture("archive")
            assert call("tasks.get", project_id=scope, task_id="4")["task"]["archived"]
            keys("Escape")
            select(2)
            select(5)
            capture("restore")
            select(2)
            select(-1)
            capture("restored")
            assert not call("tasks.get", project_id=scope, task_id="4")["task"]["archived"]
            assert len(stops) == 1
            print("PASS live queues, stop, resume, archive and restore")
            return
        if os.environ.get("F03_STARTED"):
            payload = dict(project_id=scope, task_id="3", expected_revision="1")
            plan = call("tasks.preview", **payload)
            call("tasks.start", **payload, operation_id=str(uuid.uuid4()),
                 preview_id=plan["preview_id"], rules_revision=plan["rules_revision"])
            time.sleep(1)
            focus(desktop)
            click(567, 140)
            time.sleep(1.5)
            assert task()["runs"][-1]["state"] == "completed"
            focus(window)
            keys("shift+Tab", "Return")
            capture("first-run")
            keys("shift+Tab", "shift+Tab", "Return")
            capture("transfer")
            keys("Tab", "Return")
            capture("continuation-plan")
            assert task()["prompt"] == "Original" and len(task()["runs"]) == 1
            print("PASS first attempt from another client, no automatic continuation")
            return
        call("tasks.edit", project_id=scope, task_id="3", expected_revision="1",
             prompt="Another-persons-edit")
        focus(window)
        time.sleep(0.6)
        capture("conflict")
        keys("Escape")
        keys("shift+Tab", "Return")
        keys("shift+Tab", "Return")
        capture("comparison")
        assert task()["prompt"] == "Another-persons-edit"
        keys("shift+Tab", "shift+Tab", "Return")
        if os.environ.get("F03_LEGACY_OWNER"):
            details = call("tasks.get", project_id=scope, task_id="3")
            assert "prompt" not in details and "options" not in details
            keys("Tab", "Return")
            capture("legacy-reloaded")
            keys("Escape")
            keys("Tab", "ctrl+v")
            capture("copied-text")
            assert task()["prompt"] == "Another-persons-edit" and not task()["runs"]
            print("PASS legacy owner, copy draft and reload without writes")
            return
        capture("rebased")
        assert task()["prompt"] == "Another-persons-edit"
        keys("shift+Tab", "Return")
        assert task()["prompt"] == "My-unsaved-instructions"
        keys("Escape")
        for title in ("Same older", "Same newest"):
            call("tasks.create", project_id=scope, title=title, prompt="sample")
        time.sleep(0.7)
        keys("Tab")
        type_text("Same")
        capture("matches")
        keys("Return")
        time.sleep(0.5)
        capture("selected")
        keys("ctrl+a")
        type_text("Selected newest")
        keys("Return")
        assert task()["title"] == "Same newest" and task()["prompt"] == "Selected newest"
        keys("Tab", "Tab", "Return")
        keys("Tab")
        type_text("test-model")
        capture("options")
        keys("Return")
        result = call("tasks.get", project_id=scope, task_id="5")
        assert result["options"] == dict(model="test-model", mode="", effort=""), result["options"]
        assert result["prompt"] == "Selected newest" and result["task"]["revision"] == "3"
        assert call("tasks.get", project_id=scope, task_id="4")["prompt"] == "sample"
        keys("Escape")
        keys("Tab", "ctrl+a")
        type_text("No match")
        keys("Return")
        capture("no-match")
        keys("ctrl+a", "BackSpace", "Tab", "Return")
        capture("archive-search")
        keys("Return")
        keys("shift+Tab")
        type_text("Same")
        keys("Return")
        time.sleep(0.6)
        keys("ctrl+a")
        type_text("Discard on revoke")
        call("tasks.edit", project_id=scope, task_id="5", expected_revision="3", prompt="After revoke")
        time.sleep(0.7)
        capture("before-revoke")
        rows = permissions(desktop, "two-grants", ["granted", "granted"])
        click(70, rows[0])
        time.sleep(1)
        permissions(desktop, "one-grant", ["granted"])
        focus(window)
        capture("after-revoke")
        keys("Tab", "Return")
        time.sleep(0.8)
        rows = permissions(desktop, "renew-write", ["granted", "pending"])
        click(180, rows[1])
        time.sleep(1)
        focus(window)
        keys("Tab")
        type_text("Same")
        keys("Return")
        time.sleep(0.6)
        capture("after-renew")
        keys("End")
        type_text(" renewed")
        keys("Return")
        assert task()["prompt"] == "After revoke renewed"
        print("PASS compare, rebase, save, search, edit older task, options and revoke")
        return
    type_text("Edited")
    keys("Return")
    capture("write-edited")
    wait_for(lambda: task()["prompt"] == "Edited", "edited task")
    keys("shift+Tab", "Return")
    capture("write-plan")
    instructions = {}

    def execute(number):
        keys("shift+Tab")
        capture(f"write-confirm-{number}")
        if number in (2, 4):
            # In the fixed Xvfb layout the longer history moves the confirmed line up six rows.
            pixels = screen()
            top = 554 if number == 2 else 416
            instructions[number] = b"".join(
                pixels[(y*1400+1063)*4:(y*1400+1152)*4] for y in range(top, top+20))
            assert len(set(instructions[number])) > 50
            assert instructions[number] == instructions[2]
        keys("Return")
        capture(f"write-active-{number}")
        wait_for(lambda: len(task()["runs"]) >= number, f"step {number} creation")
        assert len(task()["runs"]) == number
        focus(desktop)
        capture(f"write-decision-{number}")
        click(567, 140)
        time.sleep(1)
        focus(window)
        capture(f"write-done-{number}")
        wait_for(lambda: task()["runs"][-1]["state"] != "running", f"step {number} completion")
        last = task()["runs"][-1]
        print("RUN", number, last.get("step_number", last["id"]), last.get("retry_of"), last["state"])
        assert last["state"] == "completed"

    def check_step(action):
        if step_case == "unknown-" + action:
            assert not checks
            capture("unknown")
            if step_scenario.startswith("options-"):
                click(1120, 596)
                time.sleep(0.7)
                capture("options-compare")
                click(1120, 790)
                time.sleep(0.6)
                if step_scenario.startswith("options-text-"):
                    type_text("NewInstructions")
                click(1120, 332)
                capture("options-open")
                click(1170, 372)
                type_text("NewModel")
                capture("options-before")
                click(1120, 205)
                time.sleep(0.8)
                capture("options-checked")
                keys("Escape")
                keys("shift+Tab", "Return")
                time.sleep(0.7)
                click(1120, 180)
                capture("options-restored")
                assert checks == writes and len(checks) == 1
                def edits():
                    return [frame["params"] for out, frame in step_trace if out and frame["method"] == "tasks.edit"]
                assert len(edits()) == 1
                click(1170, 220)
                keys("Return")
                time.sleep(1)
                capture("options-saved")
                if step_scenario.startswith("options-text-"):
                    click(1120, 568)
                    capture("options-preview")
                    assert previews[-1].get("instructions") == "NewInstructions"
                if Path("/screens").is_dir():
                    Path("/screens/trace.jsonl").write_text("".join(
                        json.dumps(dict(outgoing=out, frame=frame)) + "\n" for out, frame in step_trace))
                _, saved = edits()
                assert saved["options"]["model"] == "NewModel"
                sent, = [frame["params"] for out, frame in step_trace if out and frame["method"] == "tasks." + action]
                assert int(saved["expected_revision"]) == int(sent["expected_revision"]) + 2
                assert len(task()["runs"]) == (2 if action == "retry" else 3)
                assert checks == [sent["operation_id"]]
                print("PASS", step_scenario, len(task()["runs"]), "attempts", checks)
                return
            if step_scenario.startswith("escape-"):
                keys("Escape")
                capture("escaped")
            click(1120, 198)
            time.sleep(1)
            capture("checked")
            assert checks == writes and len(checks) == 1
            if step_scenario.startswith("escape-"):
                keys("shift+Tab", "Return")
            else:
                keys("Escape")
                click(1120, 459 if action == "retry" else 510)
            time.sleep(0.7)
        else:
            keys("shift+Tab", "Return")

    def reopen_step(action):
        if step_case.endswith(action):
            keys("Escape")
            capture("step-stored")
            keys("shift+Tab", "Return")
            capture("step-restored")

    def fill_step(action, text):
        if step_scenario.startswith("edited-") and step_case.endswith(action):
            type_text("Old")
            reopen_step(action)
            keys("ctrl+a")
            type_text(text)
            capture("edited-step")
        else:
            type_text(text)
            reopen_step(action)

    def after_step(action):
        if step_case.endswith(action):
            if step_scenario.startswith("options-"):
                return True
            capture("after-step")
            type_text("Fresh")
            keys("Tab", "Return")
            capture("fresh-plan")
            assert previews[-1].get("instructions") == "Fresh" and previews[-1]["action"] == "resume"
            if Path("/screens").is_dir():
                Path("/screens/trace.jsonl").write_text("".join(
                    json.dumps(dict(outgoing=out, frame=frame)) + "\n" for out, frame in step_trace))
            methods = [frame["method"] for out, frame in step_trace if out]
            assert methods.count("tasks." + action) == 1
            assert "tasks.get" in methods[methods.index("tasks." + action)+1:]
            assert checks == writes and len(checks) == int(step_case.startswith(("drop-", "unknown-")))
            assert task()["runs"][-1]["step"] == ("Replacement" if action == "retry" else "Continuation")
            print("PASS", step_scenario, len(task()["runs"]), "attempts", checks)
            return True

    execute(1)
    keys("shift+Tab", "Return")
    capture("write-choices")
    if step_case != "switch-retry":
        keys("shift+Tab", "Return")
    fill_step("retry", "Replacement")
    if step_case == "switch-retry":
        keys("shift+Tab", "Return")
    keys("Tab", "Return")
    capture("write-retry")
    execute(2)
    check_step("retry")
    if after_step("retry"):
        return
    if step_case == "switch-resume":
        keys("shift+Tab", "Return")
    fill_step("resume", "Continuation")
    if step_case == "switch-resume":
        click(1110, 212)
    keys("Tab", "Return")
    capture("write-resume")
    execute(3)
    check_step("resume")
    if after_step("resume"):
        return
    keys("shift+Tab", "shift+Tab", "Return")
    keys("Tab", "Return")
    capture("write-reuse")
    execute(4)
    keys("shift+Tab", "Return")
    type_text("Final")
    keys("Tab", "Return")
    capture("write-final-plan")
    execute(5)
    attempts = task()["runs"]
    assert [run["step"] for run in attempts] == [
        "Edited", "Replacement", "Continuation", "Replacement", "Final"]
    assert [run.get("step_number", run["id"]) for run in attempts] == [1, 1, 2, 1, 3]
    assert [run.get("retry_of") for run in attempts] == [None, 1, None, 2, None]
    assert task()["prompt"] == "Edited"
    assert all(not item["runs"] for item in json.loads((data / "topics.tasks.json").read_bytes())["tasks"][:-1])
    print("PASS create, edit, start, retry, resume and reuse of attempt 2 through IPC")


def tasks_scenario(stack, roots):
    def keys(*names):
        xdo("key", "--delay", "125", *names)
        time.sleep(0.25)

    def tabs(count):
        keys(*["Tab"] * count)

    def type_text(text):
        xdo("type", "--delay", "40", text)
        time.sleep(0.25)

    def shot(name, top=243, height=18, width=69):
        capture(name)
        pixels = screen()
        return b"".join(pixels[(y*1400+1074)*4:(y*1400+1074+width)*4]
                        for y in range(top, top+height))

    def open_card():
        tabs(8)
        keys("Return")

    first = open_project(stack, "Main", roots[0])
    keys("ctrl+alt+shift+j")
    if os.environ.get("F04_CONTEXT"):
        def panel(name):
            return shot(name, 100, 710, 280)

        keys("shift+Tab", "shift+Tab", "Return")
        first_screen = panel("local")
        keys("shift+Tab", "Return")
        plan = panel("plan")
        assert plan != first_screen
        if os.getenv("FERRON_TEST_EDITOR_SOURCE"):
            keys("Escape")
            assert panel("back-to-source") == first_screen
            assert not (profile / "data/agent-hub/run/ferron.sock").exists()
            print("PASS local preview and cancel", os.environ["FERRON_TEST_EDITOR_SOURCE"])
            return
        keys("Escape")
        tabs(6)
        keys("Return")
        excluded = panel("excluded")
        assert excluded != first_screen
        tabs(7)
        keys("ctrl+a")
        type_text("mod safe;")
        assert panel("edited") != excluded
        tabs(7)
        keys("Return")
        changed = panel("changed-plan")
        assert changed != plan
        assert changed[:140*280*4] == plan[:140*280*4]
        keys("Escape", "Tab", "Return")
        panel("offline")
        keys("Tab", "Return")
        online = panel("online")
        tabs(4)
        keys("Return", "shift+Tab", "shift+Tab", "Return")
        legacy = panel("legacy")
        assert legacy != online
        tabs(3)
        keys("Return", "shift+Tab", "shift+Tab", "Return")
        assert panel("restored") == online
        keys("Tab", "Tab", "Return")
        assert panel("revoked") != first_screen
        assert not (profile / "data/agent-hub/run/ferron.sock").exists()
        print("PASS local context · edit, exclude, preview, offline, revoke")
        return
    if os.environ.get("F03_QUEUES"):
        keys("shift+Tab", "Return")
        first_page = shot("queues", 450, 340, 255)
        tabs(9)
        keys("Return")
        second_page = shot("page-two", 450, 340, 255)
        assert first_page != second_page
        tabs(10)
        keys("Return", "ctrl+a")
        type_text("UNSAVED-Q7")
        if os.environ.get("F03_DRAFT"):
            top = 621 if english else 645
            draft = shot("before-dequeue", top, 16, 73)
            assert len(set(draft)) > 20
            click(1110, 307)
            assert shot("after-dequeue", top - 32, 16, 73) == draft
            keys("Escape", "shift+Tab", "Return")
            assert shot("restored-draft", top - 32, 16, 73) == draft
            keys("Tab", "Return")
            keys("Tab", "Return")
            keys("shift+Tab", "Return")
            assert shot("reconnected-draft", top - 32, 16, 73) == draft
            print("PASS independent draft navigation")
            return
        keys("ctrl+a")
        type_text("Updated third")
        keys("Return")
        shot("edit-third")
        keys("shift+Tab", "Return")
        shot("updated")
        keys("shift+Tab", "Return")
        review = shot("review-all", 245, 220, 245)
        keys("shift+Tab", "Return")
        assert shot("resumed", 245, 220, 245) != review
        keys("Escape")
        print("PASS queue pages, third message and full review")
        return
    keys("shift+Tab", "Return")
    tabs(6)
    keys("Return", "Escape")
    initial = shot("sections", 292, 40)
    tabs(9)
    keys("Return", "Return")
    # Compare the localized plan heading, action and launch button in the fixed Xvfb layout.
    heading = shot("workspace-busy", 427, 18, 145)
    assert len(set(heading)) > 60
    def region(top, width=145):
        pixels = screen()
        return b"".join(pixels[(y*1400+1074)*4:(y*1400+1074+width)*4]
                        for y in range(top, top+18))

    start_action = region(454)
    assert len(set(region(658))) > 20
    keys("Escape")
    tabs(10)
    keys("Down", "Return")
    capture("retry")
    keys("shift+Tab", "shift+Tab", "Return")
    capture("source-first")
    keys("Tab", "Tab", "Tab", "Tab", "Return")
    assert shot("retry-plan", 490, 18, 145) == heading
    retry_action = region(517)
    assert retry_action != start_action
    launch = region(721)
    assert len(set(launch)) > 40
    keys("Tab", "Return")
    continuation = shot("retried", 243, 18, 145)
    assert len(set(continuation)) > 20 and region(490) != heading
    keys("Escape")
    tabs(10)
    keys("Return", "Return")
    assert len(set(shot("empty-resume", 421, 18, 200))) > 20
    assert region(427) != heading
    type_text("Next step")
    instructions = shot("instructions", 243, 18, 56)  # Exclude the blinking caret.
    defaults = region(327, 230)
    keys("Tab", "Return")
    assert shot("settings", 243, 18, 56) == instructions
    assert region(327, 230) != defaults
    keys("shift+Tab", "Return")
    assert shot("resume-plan", 427, 18, 145) == heading
    assert region(454) not in (start_action, retry_action)
    assert region(658) == launch
    keys("Tab", "Return")
    assert shot("continued", 243, 18, 145) == continuation
    keys("Escape")
    tabs(6)
    keys("Return")
    assert shot("archive", 292, 40) != initial
    keys("Return", "shift+Tab")
    type_text("schema")
    assert shot("search", 292, 40) != initial
    keys("ctrl+a")
    type_text("Edit")
    keys("Return")
    original = shot("draft")
    keys("ctrl+a")
    type_text("Project Alpha")
    keys("Tab", "Tab", "Return")
    alpha = shot("saved")
    assert alpha != original and len(set(alpha)) > 12
    keys("shift+Tab", "Return")
    preview = shot("preview", 360, 80, 190)
    keys("Tab", "Tab", "Return")
    capture("offline")
    keys("Tab", "Return")
    assert shot("restored") == alpha
    assert shot("invalidated", 360, 80, 190) != preview
    keys("Escape")
    tabs(7)
    keys("Return")
    type_text("Local title")
    keys("Tab")
    type_text("Local draft")
    keys("Tab", "Return")
    capture("created")
    keys("Return")
    assert shot("created-plan", 427, 18, 145) == heading
    assert region(454) == start_action and region(658) == launch
    keys("Tab", "Tab", "Tab", "Return")
    assert shot("started", 243, 18, 145) == continuation
    keys("Escape")
    tabs(4)
    keys("Return")
    capture("project-b")
    open_card()
    keys("ctrl+a")
    type_text("Private Beta")
    keys("Tab", "Tab")
    beta = shot("draft-b")
    assert beta not in (original, alpha)
    keys("Return", "shift+Tab", "Return")
    assert shot("preview-b", 427, 18, 145) == heading
    keys("Tab", "Tab", "Tab", "Return")
    revoked = shot("revoked", 153, 85, 180)
    keys("Tab", "Return")
    open_card()
    assert shot("preserved-a") == alpha
    keys("ctrl+z")
    assert shot("undo-a") != beta
    keys("Escape")
    tabs(4)
    keys("Return")
    assert shot("needs-consent", 153, 85, 180) == revoked
    keys("shift+Tab", "Return")
    open_card()
    assert shot("fresh-b") == original
    keys("ctrl+z", "ctrl+z")
    assert shot("undo-b") not in (alpha, beta)
    keys("Escape")
    open_project(stack, "Second", roots[1])
    keys("ctrl+alt+shift+j")
    open_card()
    assert shot("second-window") == original
    keys("Escape", "Escape")
    type_text("0")
    keys("ctrl+s")
    time.sleep(0.8)
    assert "0" in (roots[1] / "Second-example.py").read_text()
    focus(first)
    assert not (profile / "data/agent-hub/run/ferron.sock").exists()
    print("PASS keyboard traversal, search, archive, create, settings, start, retry, resume, preview, workspace busy, offline, scoped revoke, Undo, windows, Escape")


def palette_scenario(stack, project):
    open_project(stack, "Main", project)
    xdo("key", "ctrl+a", "ctrl+c", "End")
    for language in ("ru", "en"):
        xdo("key", "ctrl+shift+a")
        time.sleep(0.6)
        xdo("type", "agent hub")
        capture("palette-" + language)
        xdo("key", "ctrl+a")
        if language == "ru":
            xdo("key", "ctrl+v")
        else:
            xdo("type", "agent hub toggle panel")
        capture("query-" + language)
        xdo("key", "Return")
        capture("opened-" + language)
        xdo("key", "Escape" if language == "ru" else "ctrl+alt+shift+j")
        time.sleep(0.4)
        xdo("type", "1")
        capture("return-" + language)
    xdo("key", "ctrl+s")
    time.sleep(0.8)
    assert (project / "Main-example.py").read_text().strip() == "переключить панель11"
    print("PASS bilingual palette and both focus shortcuts")


def panel_scenario(stack, env):
    project = profile / "repo"
    project.mkdir()
    launch(stack, [hub], env)
    desktop = open_desktop_window()
    time.sleep(1.3)
    first = open_project(stack, "Main", project)

    def grant(name):
        click(180, permissions(desktop, name, ["pending"])[0])
        time.sleep(0.8)

    def region(left, top, width, height):
        frame = screen()
        return b"".join(frame[(y*1400+left)*4:(y*1400+left+width)*4]
                        for y in range(top, top+height))

    def title_pixels(left):
        return region(left, round(188 * panel_scale), round(40 * panel_scale), round(16 * panel_scale))

    title_x = 1065 if panel_scale == 1 else 898

    def shot(name):
        xdo("mousemove", "100", "500")
        capture(name)
        return region(title_x - 8, round(140 * panel_scale), 290, round(110 * panel_scale))

    grant("panel-grant")
    click(70, 137)
    xdo("type", "Work")
    click(249, 139)
    xdo("type", "offline")
    click(438, 139)
    time.sleep(1)
    click(300, 183)
    time.sleep(1)
    focus(first)
    xdo("key", "Escape")
    time.sleep(0.4)
    xdo("key", "ctrl+alt+shift+j")
    running = shot("panel-running")
    title = title_pixels(title_x)
    assert len(set(title)) > 10
    if english:
        xdo("key", "Down")
    else:
        click(978, 944)
    pending = shot("panel-pending")
    assert pending != running and title == title_pixels(title_x)
    xdo("key", "Escape")
    xdo("key", "End")
    xdo("type", "0")
    focus(desktop)
    click(567, 140)
    time.sleep(1)
    focus(first)
    if english:
        xdo("key", "ctrl+alt+shift+j")
        xdo("key", "Down")
    else:
        click(1014, 944)
    ready = shot("panel-ready")
    assert ready not in (running, pending) and title == title_pixels(title_x)
    if not english:
        click(943, 944)
        shot("panel-empty")
        assert title != title_pixels(title_x)
        click(1014, 944)
        assert shot("panel-result") == ready
        click(70, permissions(desktop, "panel-revoke", ["granted"])[0])
        time.sleep(1)
        focus(first)
        shot("panel-revoked")
        assert title != title_pixels(title_x)
        xdo("key", "ctrl+alt+j")
        capture("panel-reconnect")
        click(515, 343)
        grant("panel-renew")
        focus(first)
        xdo("key", "Escape")
        assert shot("panel-restored") == ready

    edge = round(1400 - 358 * panel_scale)
    # The resize handle starts just outside the dock border.
    target = edge - round(160 * panel_scale) + 2
    xdo("mousemove", str(edge), "500", "mousedown", "1", "sleep", "0.3",
        "mousemove", str(edge - 15), "500", "sleep", "0.2",
        "mousemove", str(target), "500",
        "sleep", "0.3", "mouseup", "1")
    shot("panel-wide")
    # Logical coordinates can round to adjacent device pixels at fractional scale.
    assert any(title == title_pixels(title_x - round(160 * panel_scale) + offset)
               for offset in (-1, 0, 1))
    settings = Path("/tmp/ide-Main/.config/ferron/settings.json")
    content = json.loads(settings.read_text())
    content["agent_hub_dock"] = "left"
    settings.write_text(json.dumps(content))
    time.sleep(1)
    shot("panel-left")
    left = 61 if panel_scale == 1 else 92
    assert title == title_pixels(left)
    content["disable_ai"] = True
    settings.write_text(json.dumps(content))
    time.sleep(1)
    shot("panel-disabled")
    assert title != title_pixels(left)
    print("PASS panel filters", panel_scale)


def main():
    if external:
        fixture("init")
    else:
        profile.mkdir(mode=0o700)
    env = dict(os.environ, HOME=str(profile), AGENT_HUB_ISOLATED_PROFILE=str(profile),
               XDG_CONFIG_HOME=str(profile / "config"), XDG_DATA_HOME=str(profile / "data"),
               XDG_CACHE_HOME=str(profile / "cache"))
    if external:
        env.update(AGENT_HUB_FIXTURE=fixture_mode,
                   XDG_RUNTIME_DIR=str(profile), PATH="/usr/bin:/bin", LIBGL_ALWAYS_SOFTWARE="1")
    roots = [Path("/tmp", name, "demo") for name in "AB"]
    tasks = []
    for index, project in enumerate(roots, 1):
        project.mkdir(parents=True)
        tasks.append(dict(id=index, revision=1, project=str(project), backend="codex",
                          title="Only " + project.parent.name, prompt="Test", runs=[], isolated=True))
    data = profile / "data/agent-hub"
    data.mkdir(parents=True, exist_ok=True)
    if not external:
        (data / "topics.tasks.json").write_text(json.dumps(dict(version=1, next_id=3, tasks=tasks)))
    try:
        assert not (data / "run/ferron.sock").exists()
        with ExitStack() as stack:
            selected = roots[0] / "src"
            selected.mkdir()
            if os.environ.get("FERRON_HUB_TEST_CLIENT") == "1":
                return tasks_scenario(stack, roots)
            if "F03_PALETTE" in os.environ:
                return palette_scenario(stack, selected)
            if "F03_WRITE" in os.environ:
                return write_scenario(stack, env, data)
            if "F03_PANEL" in os.environ:
                return panel_scenario(stack, env)
            if keyboard:
                keyboard_settings(stack, selected, env)
                return
            if os.environ.get("G02_RESUME"):
                return resume(stack, env, roots[1], data)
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
            if os.environ.get("G02_SETTINGS") == "missing":
                assert not (data / "run/ferron.sock").exists()
                settings()
                return
            wait_for((data / "run/ferron.sock").is_socket, "explicit service startup")
            required = capture("desktop-required")
            launch(stack, [hub], env)
            desktop = open_desktop_window()
            time.sleep(1.3)
            permissions(desktop, "empty", [])
            focus(first)
            click(515, 320 if english else 343)
            pending = capture("pending")
            assert required != pending
            click(180, permissions(desktop, "grant-a", ["pending"])[0])
            time.sleep(0.6)
            focus(first)
            ready = capture("ready")
            assert ready not in (pending, required)
            if os.environ.get("G02_RESTORE_PROFILE"):
                check_tasks()
                click(459, 310)
                assert capture("disconnected") != ready
                moved = profile.with_name("moved")
                profile.rename(moved)
                moved.rename(profile)
                click(515, 320 if english else 343)
                assert capture("fresh-request") == pending
                click(180, permissions(desktop, "fresh-grant", ["granted", "pending"])[1])
                time.sleep(0.7)
                focus(first)
                assert capture("fresh-ready") == ready
                check_tasks()
                print("PASS restored profile requires a fresh grant")
                return
            if os.environ.get("G02_SETTINGS"):
                settings()
                return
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
        if os.getenv("F03_LIVE_QUEUE") in ("telegram", "ide-first", "telegram-race", "slots"):
            with ExitStack() as restarted:
                owner = TelegramStand(restarted, env)
                owner.send("status")
                assert owner.wait("status")["live"] == []
                tasks = json.loads((data / "topics.tasks.json").read_bytes())["tasks"]
                if os.getenv("F03_LIVE_QUEUE") == "slots":
                    saved = [task for task in tasks if task["title"] in ("Sixth", "Same folder")]
                    assert sorted(task["title"] for task in saved) == ["Same folder", "Sixth"]
                else:
                    saved = tasks[-1:]
                assert saved and all(len(task["runs"]) == 1 and task["runs"][0]["state"] == "completed"
                                     for task in saved)
                print("PASS G03 replacement owner has no pending decision or duplicate attempt")
        elif not restart_case and not os.getenv("F04_GIT") and (data / "run/ferron.sock").is_socket():
            subprocess.run([hub, "--stop-idle-service"], check=True, env=env, timeout=10)


if __name__ == "__main__":
    run_desktop(main)
