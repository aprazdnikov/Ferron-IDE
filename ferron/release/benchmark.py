"""Measure visible X11 responses in a disposable Ubuntu container."""

import json
import mmap
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def xdo(*args):
    return subprocess.run(
        ["xdotool", *args],
        check=True,
        capture_output=True,
        timeout=4,
    ).stdout.strip()


def until(check):
    end = time.monotonic() + 15
    while time.monotonic() < end:
        result = check()
        if result:
            return result
        time.sleep(0.005)
    raise RuntimeError("Timed out waiting for " + check.__name__)


def elapsed(start):
    return round(1000 * (time.monotonic() - start), 1)


def run(binary, screen):
    home = Path(tempfile.mkdtemp())
    project = home / "sample"
    project.mkdir()
    for index in range(500):
        (project / f"data{index}.txt").write_text(
            f"marker{index:04d}\n" + "content\n" * 256
        )
    file = project / "input.txt"
    file.write_text("example\n")
    for name in ("ferron", "zed"):
        config = home / ".config" / name
        config.mkdir(parents=True)
        (config / "settings.json").write_text(
            json.dumps(
                {
                    "search": {"search_on_type": False},
                    "cursor_blink": False,
                    "base_keymap": "VSCode",
                    "theme": "One Dark",
                    "auto_update": False,
                    "enable_language_server": False,
                    "disable_ai": True,
                    "session": {"trust_all_worktrees": True},
                    "telemetry": {"diagnostics": False, "metrics": False},
                }
            )
        )
        (config / "keymap.json").write_text(
            json.dumps(
                [
                    {
                        "bindings": {
                            "ctrl-alt-q": "zed::Quit",
                            "ctrl-alt-g": "editor::OpenExcerpts",
                        }
                    }
                ]
            )
        )
    start = time.monotonic()
    with subprocess.Popen(
        [binary, project, file], env=dict(os.environ, HOME=str(home))
    ) as process:
        try:

            def visible():
                if process.poll() is not None:
                    raise RuntimeError("Editor exited early")
                windows = subprocess.run(
                    [
                        "xdotool",
                        "search",
                        "--onlyvisible",
                        "--name",
                        "input.txt",
                    ],
                    capture_output=True,
                    check=False,
                ).stdout.splitlines()
                return windows and windows[0].decode()

            window = until(visible)
            startup = elapsed(start)
            xdo("windowfocus", window)
            time.sleep(1.5)
            memory = round(
                int(
                    Path(f"/proc/{process.pid}/status")
                    .read_text()
                    .split("VmRSS:")[1]
                    .split()[0]
                )
                / 1024,
                1,
            )

            def region(y, h):
                return b"".join(
                    screen[offset : offset + 2800]
                    for offset in range(
                        len(screen) - (960 - y) * 5600 + 440,
                        len(screen) - (960 - y - h) * 5600 + 440,
                        5600,
                    )
                )

            before = region(90, 95)
            start = time.monotonic()
            xdo("key", "--delay", "0", "w")
            until(lambda: region(90, 95) != before)
            typing = elapsed(start)
            xdo("key", "ctrl+s")
            until(lambda: file.read_text().startswith("wexample"))
            xdo("key", "ctrl+shift+f")
            time.sleep(0.5)
            xdo("key", "ctrl+a")
            xdo("type", "marker0499")
            time.sleep(0.6)
            before = region(156, 74)
            start = time.monotonic()
            xdo("key", "--delay", "0", "Return")
            until(lambda: region(156, 74) != before)
            search = elapsed(start)
            time.sleep(0.6)
            xdo("key", "Escape", "ctrl+alt+g")
            until(lambda: b"data499.txt" in xdo("getwindowname", window))
            xdo("key", "ctrl+alt+q")
            assert process.wait(timeout=10) == 0
            return {
                "start_ms": startup,
                "rss_mib": memory,
                "typing_ms": typing,
                "search_ms": search,
            }
        finally:
            if process.poll() is None:
                if Path("/shots").is_dir():
                    shutil.copyfile("/tmp/Xvfb_screen0", "/shots/failure")
                process.terminate()


if __name__ == "__main__":
    os.environ["DISPLAY"] = ":9"
    with subprocess.Popen(
        [
            "Xvfb",
            ":9",
            "-noreset",
            "-screen",
            "0",
            "1400x960x24",
            "-nolisten",
            "tcp",
            "-fbdir",
            "/tmp",
        ]
    ) as display:
        try:
            time.sleep(0.6)
            with (
                open("/tmp/Xvfb_screen0", "rb") as file,
                mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as screen,
            ):
                results = {name: [] for name in sys.argv[1:]}
                for iteration in range(5):
                    for name in list(results)[:: 1 if iteration % 2 == 0 else -1]:
                        result = run(name, screen)
                        results[name].append(result)
                        print(name, result)
                for name, runs in results.items():
                    for metric in runs[0]:
                        values = [run[metric] for run in runs]
                        print(name, metric, statistics.median(values), max(values))
        finally:
            display.terminate()
