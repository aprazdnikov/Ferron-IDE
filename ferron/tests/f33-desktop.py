"""Exercise the installed editor in a disposable graphical session with Zed running."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo
from f72_isolation import markers, verify_sessions

linux = sys.platform == "linux"
windows = sys.platform == "win32"


def dap_progress(directory):
    stages = set()
    for path in directory.glob("debugpy.adapter-*.log"):
        text = path.read_text(errors="replace")
        for marker in re.finditer(r"Client\[1\] (?:<--|-->) (?=\{)", text):
            try:
                message, _ = json.JSONDecoder().raw_decode(text, marker.end())
            except json.JSONDecodeError:
                continue  # The adapter may still be writing this record.
            kind = message.get("type")
            body = message.get("body") or {}
            if kind == "event" and message.get("event") == "stopped":
                if body.get("reason") == "breakpoint":
                    stages.add("breakpoint")
            if kind == "response" and message.get("success"):
                frames = body.get("stackFrames") or []
                if message.get("command") == "stackTrace" and frames:
                    frame = frames[0]
                    if frame.get("line") == 4 and Path(
                        frame.get("source", {}).get("path", "")
                    ).name == "probe.py":
                        stages.add("probe:4")
            if kind == "request" and message.get("command") == "continue":
                stages.add("continue")
    return stages


def keys(*names):
    if linux:
        xdo("key", "+".join(names))
    elif sys.platform == "darwin":
        import Quartz

        codes = {
            "down": 125,
            "b": 11,
            "j": 38,
            "g": 5,
            "q": 12,
            "enter": 36,
            "esc": 53,
            "i": 34,
        }
        modifiers = {
            "ctrl": Quartz.kCGEventFlagMaskControl,
            "shift": Quartz.kCGEventFlagMaskShift,
        }
        flags = sum(modifiers[key] for key in names[:-1])
        for pressed in (True, False):
            event = Quartz.CGEventCreateKeyboardEvent(None, codes[names[-1]], pressed)
            Quartz.CGEventSetFlags(event, flags)
            Quartz.CGEventPost(Quartz.kCGHIDEventTap, event)
            time.sleep(0.1)
    else:
        import pyautogui

        pyautogui.hotkey(*names, interval=0.1)
    time.sleep(0.5)


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("x", encoding="utf-8") as file:
        json.dump(value, file)


def owns_window(pid, title):
    if linux:
        for window in xdo(
            "search", "--onlyvisible", "--name", title, check=False
        ).splitlines():
            if xdo("getwindowpid", window.decode(), check=False) == str(pid).encode():
                return True
        return False
    if windows:
        import win32gui
        import win32process

        matches = []

        def check(window, _):
            if (
                win32gui.IsWindowVisible(window)
                and win32process.GetWindowThreadProcessId(window)[1] == pid
                and title in win32gui.GetWindowText(window)
            ):
                matches.append(window)
            return True

        win32gui.EnumWindows(check, None)
        return bool(matches)
    import Quartz

    return any(
        window.get("kCGWindowOwnerPID") == pid
        and title in (window.get("kCGWindowName") or "")
        for window in Quartz.CGWindowListCopyWindowInfo(
            Quartz.kCGWindowListOptionOnScreenOnly, Quartz.kCGNullWindowID
        )
    )


def check_instances(editor, project, process, zed, sibling, neighbor, env, phase):
    for binary, folder, name in [(zed, sibling, "Zed"), (editor, project, "Ferron")]:
        result = subprocess.run(
            [binary, folder],
            env=env,
            timeout=30,
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        )
        if (
            not windows
            and f"{name.lower()} is already running" not in result.stdout.lower()
        ):
            raise RuntimeError(f"Second {name} launch was not detected")
        if process.poll() is not None or neighbor.poll() is not None:
            raise RuntimeError("Original editor exited")
    for binary, folder, name, owner in [
        (zed, sibling, "zed", neighbor),
        (editor, project, "ferron", process),
    ]:
        if linux and not Path("/zed-cli").is_file():
            continue
        request = folder / f"{name}-{phase}.txt"
        request.write_text(name)
        if linux:
            command = [f"/{name}-cli", "--zed", binary, request]
        elif windows:
            command = [binary, request]
        else:
            command = ["/usr/bin/open", "-a", binary.parents[2], request]
        subprocess.run(command, env=env, check=True, timeout=30)
        wait_for(
            lambda owner=owner, request=request: owns_window(owner.pid, request.name),
            request.name,
            25,
        )
        if linux:
            window = xdo(
                "search", "--onlyvisible", "--name", request.name
            ).splitlines()[0]
            xdo("windowfocus", window.decode())
    if not linux or Path("/zed-cli").is_file():
        print("Verified window ownership", phase, flush=True)

    print("Both single-instance checks PASS")


def main():
    if not linux and os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("Run on a disposable hosted runner")
    home = Path(tempfile.mkdtemp()).resolve()
    project = home / "ferron-probe"
    project.mkdir()
    sibling = home / "zed-probe"
    sibling.mkdir()
    neighbor_file = sibling / "neighbor.txt"
    neighbor_file.write_text("Zed")
    env = os.environ.copy()
    if linux:
        env.update(HOME=str(home), SHELL="/bin/bash")
        base = home / ".config"
        editor = Path("target/debug/ferron").absolute()
        zed = Path("/zed-editor")
        shutil.copytree("/python-env", project / ".venv", symlinks=True)
    else:
        base = Path(os.environ["APPDATA"]) if windows else Path.home() / ".config"
        editor = Path(os.environ["FERRON_BIN"])
        zed = Path(os.environ["ZED_BIN"])
        subprocess.run([sys.executable, "-m", "venv", ".venv"], cwd=project, check=True)
    sdk = project / ".venv" / ("Scripts/python.exe" if windows else "bin/python")
    if not linux:
        subprocess.run([sdk, "-m", "pip", "install", "debugpy==1.8.22"], check=True)
    adapter = next((project / ".venv").rglob("debugpy/adapter"))
    if sys.platform == "darwin":
        traces = tempfile.TemporaryDirectory(dir=home)
        env["DEBUGPY_LOG_DIR"] = traces.name
    settings = {
        "base_keymap": "JetBrains",
        "auto_update": False,
        "enable_language_server": False,
        "session": {"trust_all_worktrees": True},
    }
    config = base / ("Ferron" if windows else "ferron")
    zed_config = base / ("Zed" if windows else "zed")
    profile_home = home if linux else Path.home()
    sentinels = markers(profile_home)
    for path, value in sentinels.items():
        write_json(path, value)
    write_json(config / "settings.json", settings)
    write_json(
        config / "keymap.json",
        [
            {
                "bindings": {
                    "ctrl-shift-b": "editor::ToggleBreakpoint",
                    "ctrl-shift-j": "debugger::Start",
                    "ctrl-shift-g": "debugger::Continue",
                    "ctrl-shift-i": "onboarding::ImportZedSettings",
                    "ctrl-shift-q": "zed::Quit",
                }
            }
        ],
    )
    write_json(
        zed_config / "settings.json", {"auto_update": False, "buffer_font_size": 17}
    )
    write_json(
        project / ".zed/settings.json",
        {"dap": {"Debugpy": {"binary": adapter.relative_to(project).as_posix()}}},
    )
    write_json(
        project / ".zed/debug.json",
        [
            {
                "label": "probe",
                "request": "launch",
                "adapter": "Debugpy",
                "python": str(sdk),
                "program": "$ZED_FILE",
                "cwd": "$ZED_WORKTREE_ROOT",
                "console": "internalConsole",
            }
        ],
    )
    source = project / "probe.py"
    source.write_text(
        'from pathlib import Path\nimport sys, os\nPath("ready").write_text(str(os.getpid()))\nresult = 21 * 2\nPath("done").write_text(str(result) + "|" + sys.executable)\n'
    )
    (project / "test_probe.py").write_text(
        "import unittest\nclass TestProbe(unittest.TestCase):\n    def test_result(self):\n        self.assertEqual(21 * 2, 42)\n"
    )
    for args in [["py_compile", "probe.py"], ["unittest", "test_probe"]]:
        subprocess.run([sdk, "-m", *args], cwd=project, check=True)
    with subprocess.Popen([zed, sibling, neighbor_file], env=env) as neighbor:
        try:
            time.sleep(5)
            assert neighbor.poll() is None
            with subprocess.Popen([editor, project, source], env=env) as process:
                try:
                    if linux:
                        window = wait_for(
                            lambda: xdo(
                                "search",
                                "--onlyvisible",
                                "--name",
                                "probe.py",
                                check=False,
                            ),
                            "window",
                        ).splitlines()[0]
                        xdo("windowfocus", window.decode())
                    time.sleep(6)
                    if process.poll() is not None:
                        raise RuntimeError(
                            f"Ferron exited before opening project: {process.returncode}"
                        )
                    if windows:
                        import ctypes

                        user = ctypes.windll.user32
                        foreground = ctypes.c_ulong()
                        user.GetWindowThreadProcessId(
                            user.GetForegroundWindow(), ctypes.byref(foreground)
                        )
                        if foreground.value != process.pid:
                            raise RuntimeError("Ferron has no foreground window")
                    if sys.platform == "darwin":
                        import Quartz

                        if not Quartz.CGPreflightPostEventAccess():
                            raise RuntimeError(
                                "macOS runner lacks Accessibility permission for keyboard events"
                            )
                        import AppKit

                        app = AppKit.NSRunningApplication.runningApplicationWithProcessIdentifier_(
                            process.pid
                        )
                        app.activateWithOptions_(
                            AppKit.NSApplicationActivateIgnoringOtherApps
                        )
                        time.sleep(2)
                        focus = (
                            AppKit.NSWorkspace.sharedWorkspace().frontmostApplication()
                        )
                        print(
                            "Foreground",
                            focus.localizedName(),
                            focus.processIdentifier(),
                            flush=True,
                        )
                        assert focus.processIdentifier() == process.pid
                    if linux:
                        xdo("key", "ctrl+Home")
                    for _ in range(3):
                        keys("Down" if linux else "down")
                    keys("ctrl", "shift", "b")
                    if Path("/screens").is_dir():
                        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/marked")
                    keys("ctrl", "shift", "j")
                    if linux:
                        xdo("type", "probe")
                    else:
                        import pyautogui

                        pyautogui.write("probe", interval=0.15)
                    time.sleep(1)
                    keys("Return" if linux else "enter")
                    ready = project / "ready"
                    deadline = time.monotonic() + 45
                    wait_for(ready.exists, "debuggee launch", 45)
                    if sys.platform == "darwin":
                        # ready precedes the breakpoint. Wait for the editor to
                        # inspect the paused frame before sending a shortcut.
                        wait_for(
                            lambda: {"breakpoint", "probe:4"}
                            <= dap_progress(Path(traces.name)),
                            "breakpoint and stack trace",
                            deadline - time.monotonic(),
                        )
                        print("DAP breakpoint probe.py:4", flush=True)
                    else:
                        time.sleep(2)
                    done = project / "done"
                    if Path("/screens").is_dir():
                        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/stopped")
                    assert not done.exists(), "missed breakpoint"
                    if not linux:
                        import psutil

                        children = psutil.Process(process.pid).children(recursive=True)
                    if sys.platform == "darwin":
                        app.activateWithOptions_(
                            AppKit.NSApplicationActivateIgnoringOtherApps
                        )
                        wait_for(
                            lambda: AppKit.NSWorkspace.sharedWorkspace()
                            .frontmostApplication()
                            .processIdentifier()
                            == process.pid,
                            "Ferron foreground before continue",
                        )
                    keys("ctrl", "shift", "g")
                    wait_for(done.exists, "continue", 20)
                    if sys.platform == "darwin":
                        assert "continue" in dap_progress(Path(traces.name))
                    assert done.read_text() == "42|" + str(sdk), done.read_text()
                    pid = int(ready.read_text())
                    if linux:
                        wait_for(
                            lambda: not Path(f"/proc/{pid}").exists(), "debuggee exit"
                        )
                    else:
                        wait_for(lambda: not psutil.pid_exists(pid), "debuggee exit")
                    settings_file = config / "settings.json"
                    before = settings_file.read_bytes()
                    keys("ctrl", "shift", "i")
                    time.sleep(1)
                    keys("Escape" if linux else "esc")
                    assert settings_file.read_bytes() == before
                    keys("ctrl", "shift", "i")
                    time.sleep(1)
                    keys("Return" if linux else "enter")
                    wait_for(
                        lambda: "buffer_font_size" in settings_file.read_text(),
                        "confirmed import",
                    )
                    assert (
                        json.loads(settings_file.read_text())["buffer_font_size"] == 17
                    )
                    print("Import cancellation and confirmation PASS")
                    check_instances(
                        editor, project, process, zed, sibling, neighbor, env, "first"
                    )
                    if sys.platform == "darwin":
                        app.activateWithOptions_(
                            AppKit.NSApplicationActivateIgnoringOtherApps
                        )
                        time.sleep(1)
                    keys("ctrl", "shift", "q")
                    assert process.wait(timeout=15) == 0
                    if not linux:
                        _, alive = psutil.wait_procs(children, timeout=10)
                        assert not alive, alive
                    assert neighbor.poll() is None
                    assert (
                        json.loads((zed_config / "settings.json").read_text())[
                            "buffer_font_size"
                        ]
                        == 17
                    )
                    print(
                        "Ferron + Zed, Python SDK, build, test, breakpoint, continue and exit PASS"
                    )
                except Exception:
                    if sys.platform == "darwin":
                        import Quartz

                        print("DAP stages", sorted(dap_progress(Path(traces.name))))
                        log = Path.home() / "Library/Logs/Ferron/Ferron.log"
                        if log.exists():
                            for line in log.read_text(errors="replace").splitlines()[
                                -100:
                            ]:
                                if any(
                                    key in line
                                    for key in ("ERROR", "WARN", "dap::", "toolchain")
                                ):
                                    print(line[:300], flush=True)
                        for window in Quartz.CGWindowListCopyWindowInfo(
                            Quartz.kCGWindowListOptionOnScreenOnly, 0
                        ):
                            if window.get("kCGWindowOwnerPID") == process.pid:
                                print(
                                    "Ferron window",
                                    window.get("kCGWindowName"),
                                    window.get("kCGWindowBounds"),
                                    flush=True,
                                )
                    raise
                finally:
                    if process.poll() is None:
                        process.terminate()
        finally:
            neighbor.terminate()
            if sys.platform == "darwin":
                traces.cleanup()
    verify_sessions(profile_home, project, sibling)
    with subprocess.Popen([editor], env=env) as process:
        try:
            time.sleep(6)
            with subprocess.Popen([zed], env=env) as neighbor:
                try:
                    time.sleep(6)
                    first = not linux or Path("/zed-cli").is_file()
                    wait_for(
                        lambda: owns_window(
                            process.pid, "ferron-first.txt" if first else "probe.py"
                        ),
                        "Ferron restored window",
                        25,
                    )
                    wait_for(
                        lambda: owns_window(
                            neighbor.pid, "zed-first.txt" if first else "neighbor.txt"
                        ),
                        "Zed restored window",
                        25,
                    )
                    check_instances(
                        editor, project, process, zed, sibling, neighbor, env, "reverse"
                    )
                finally:
                    neighbor.terminate()
        finally:
            process.terminate()
    verify_sessions(profile_home, project, sibling)
    for path, value in sentinels.items():
        if json.loads(path.read_text()) != value:
            raise RuntimeError(f"Profile marker modified: {path.name}")
    print("Independent profiles PASS")


if __name__ == "__main__":
    if linux:
        run_desktop(main)
    else:
        main()
