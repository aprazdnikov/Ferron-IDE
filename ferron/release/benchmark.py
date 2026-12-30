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


def memory_sample(pid):
    proc = Path("/proc") / str(pid)
    exe = (proc / "exe").readlink()
    sample = {"binary_mib": round((proc / "exe").stat().st_size / 2**20, 1)}
    status = (proc / "status").read_text()
    sample["rss_mib"] = round(int(status.split("VmRSS:")[1].split()[0]) / 1024, 1)
    rollup = proc / "smaps_rollup"
    if rollup.is_file():
        for line in rollup.read_text().splitlines():
            key, _, value = line.partition(":")
            if key in {"Pss", "Pss_Anon", "Pss_File", "Pss_Shmem"}:
                sample[f"{key.lower()}_mib"] = round(int(value.split()[0]) / 1024, 1)

    # A tmpfs-backed executable counts as shmem in smaps_rollup.
    smaps = proc / "smaps"
    if smaps.is_file():
        mapped = False
        resident = 0
        with smaps.open(errors="replace") as stream:
            for line in stream:
                if line.startswith("Rss:") and mapped:
                    resident += int(line.split()[1])
                elif line[0] in "0123456789abcdef":
                    fields = line.split(maxsplit=5)
                    mapped = len(fields) == 6 and fields[5].rstrip() == str(exe)
        sample["binary_rss_mib"] = round(resident / 1024, 1)
    return sample


def rust_project(project):
    (project / "Cargo.toml").write_text(
        '[package]\nname="sample"\nversion="0.1.0"\nedition="2024"\n'
    )
    src = project / "src"
    src.mkdir()
    root = src / "lib.rs"
    root.write_text("".join(f"pub mod part{i};\n" for i in range(100)))
    for index in range(100):
        (src / f"part{index}.rs").write_text(
            "".join(f"pub fn f{i}() -> usize {{ {i} }}\n" for i in range(100))
        )
        folder = project / f"module{index}"
        folder.mkdir()
        for item in range(100):
            (folder / f"file{item}.txt").write_text(f"item {item}\n")
    return root


def analyzer_pid(parent):
    for status in Path("/proc").glob("[0-9]*/status"):
        try:
            fields = dict(
                line.split(":", 1) for line in status.read_text().splitlines()
            )
            if (
                fields["Name"].strip() == "rust-analyzer"
                and int(fields["PPid"]) == parent
            ):
                return int(status.parent.name)
        except (FileNotFoundError, ProcessLookupError):
            continue
    return None


def measure_workspace(process):
    server = until(lambda: analyzer_pid(process.pid))
    time.sleep(6)
    result = {}
    for stage, keys in [
        ("open", "ctrl+shift+e"),
        ("hidden", "ctrl+b"),
        ("reopened", "ctrl+shift+e"),
    ]:
        xdo("key", keys)
        time.sleep(1)
        if analyzer_pid(process.pid) != server:
            raise RuntimeError("rust-analyzer stopped or restarted")
        for role, pid in [("editor", process.pid), ("analyzer", server)]:
            sample = memory_sample(pid)
            for metric in ("rss_mib", "pss_anon_mib"):
                result[f"{stage}_{role}_{metric}"] = sample[metric]
    return result


def run(binary, screen, home):
    project = home / "sample"
    project.mkdir()
    large = os.getenv("FER_MEMORY") == "1"
    for index in range(0 if large else 500):
        (project / f"data{index}.txt").write_text(
            f"marker{index:04d}\n" + "content\n" * 256
        )
    if large:
        file = rust_project(project)
    else:
        file = project / "input.txt"
        file.write_text("example\n")
    lsp = {}
    if large:
        if os.getenv("FER_LEAN") == "1":
            lsp = json.loads(Path("/rust-memory.json").read_text())["lsp"]
        lsp.setdefault("rust-analyzer", {})["binary"] = {
            "path": "/rust/bin/rust-analyzer"
        }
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
                    "enable_language_server": large,
                    "lsp": lsp,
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
                            "ctrl-shift-e": "project_panel::ToggleFocus",
                            "ctrl-b": "workspace::ToggleLeftDock",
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
                        file.name,
                    ],
                    capture_output=True,
                    check=False,
                ).stdout.splitlines()
                return windows and windows[0].decode()

            window = until(visible)
            startup = elapsed(start)
            xdo("windowfocus", window)
            if large:
                result = measure_workspace(process)
                xdo("key", "ctrl+alt+q")
                assert process.wait(timeout=10) == 0
                return result
            time.sleep(1.5)
            memory = memory_sample(process.pid)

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
            status = Path(f"/proc/{process.pid}/status").read_text()
            memory["after_search_rss_mib"] = round(
                int(status.split("VmRSS:")[1].split()[0]) / 1024, 1
            )
            memory["peak_rss_mib"] = round(
                int(status.split("VmHWM:")[1].split()[0]) / 1024, 1
            )
            xdo("key", "ctrl+alt+q")
            assert process.wait(timeout=10) == 0
            return {
                "start_ms": startup,
                **memory,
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
                for iteration in range(2 if os.getenv("FER_MEMORY") == "1" else 5):
                    for name in list(results)[:: 1 if iteration % 2 == 0 else -1]:
                        with tempfile.TemporaryDirectory() as home:
                            result = run(name, screen, Path(home))
                        results[name].append(result)
                        print(name, result)
                for name, runs in results.items():
                    for metric in runs[0]:
                        values = [run[metric] for run in runs]
                        print(name, metric, statistics.median(values), max(values))
        finally:
            display.terminate()
