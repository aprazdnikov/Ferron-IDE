"""Exercise the installed editor in a disposable graphical session with Zed running."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo

linux = sys.platform == "linux"
windows = sys.platform == "win32"


def keys(*names):
    if linux:
        xdo("key", "+".join(names))
    elif sys.platform == "darwin":
        import Quartz

        codes = {"down": 125, "b": 11, "j": 38, "g": 5, "q": 12, "enter": 36}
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


def main():
    if not linux and os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("Run on a disposable hosted runner")
    home = Path(tempfile.mkdtemp()).resolve()
    project = home / "ferron-probe"
    project.mkdir()
    sibling = home / "zed-probe"
    sibling.mkdir()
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
    settings = {
        "base_keymap": "JetBrains",
        "auto_update": False,
        "enable_language_server": False,
        "session": {"trust_all_worktrees": True},
    }
    config = base / ("Ferron" if windows else "ferron")
    zed_config = base / ("Zed" if windows else "zed")
    write_json(config / "settings.json", settings)
    write_json(
        config / "keymap.json",
        [
            {
                "bindings": {
                    "ctrl-shift-b": "editor::ToggleBreakpoint",
                    "ctrl-shift-j": "debugger::Start",
                    "ctrl-shift-g": "debugger::Continue",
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
    with subprocess.Popen([zed, sibling], env=env) as neighbor:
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

                        duplicate = subprocess.run(
                            [editor, project],
                            env=env,
                            timeout=30,
                            check=True,
                            stdout=subprocess.PIPE,
                            text=True,
                        )
                        assert "Ferron is already running" in duplicate.stdout, (
                            duplicate.stdout
                        )
                        print("Second Ferron launch detected while Zed is running PASS")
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
                    wait_for(ready.exists, "debuggee launch", 45)
                    time.sleep(2)
                    done = project / "done"
                    if Path("/screens").is_dir():
                        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/stopped")
                    assert not done.exists(), "missed breakpoint"
                    if not linux:
                        import psutil

                        children = psutil.Process(process.pid).children(recursive=True)
                    keys("ctrl", "shift", "g")
                    wait_for(done.exists, "continue", 20)
                    assert done.read_text() == "42|" + str(sdk), done.read_text()
                    pid = int(ready.read_text())
                    if linux:
                        wait_for(
                            lambda: not Path(f"/proc/{pid}").exists(), "debuggee exit"
                        )
                    else:
                        wait_for(lambda: not psutil.pid_exists(pid), "debuggee exit")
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


if __name__ == "__main__":
    if linux:
        run_desktop(main)
    else:
        main()
