"""Measure time to the first visible X11 window, not editor readiness."""

import json
import os
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def main():
    with tempfile.TemporaryDirectory() as directory, ExitStack() as stack:
        home = Path(directory)
        project = home / "storefront"
        source = project / "src"
        source.mkdir(parents=True)
        for index in range(1000):
            (source / f"пример_{index}.rs").write_text(f"fn example_{index}() {{}}\n")
        settings = home / ".config/ferron/settings.json"
        settings.parent.mkdir(parents=True)
        settings.write_text(
            json.dumps(
                {
                    "enable_language_server": False,
                    "auto_update": False,
                    "base_keymap": "JetBrains",
                    "ui_language": "ru-RU",
                    "session": {"trust_all_worktrees": True},
                }
            )
        )
        markers = [
            home / relative
            for relative in (
                ".config/zed/settings.json",
                ".local/share/zed/extensions/sentinel",
                ".local/share/zed/db/sentinel",
            )
        ]
        for marker in markers:
            marker.parent.mkdir(parents=True, exist_ok=True)
            marker.write_text('{"font_size": 22}')
        upstream = None
        if Path("/zed/target/debug/zed").is_file():
            other = home / "upstream-project"
            other.mkdir()
            (other / "readme.txt").write_text("upstream")
            upstream = stack.enter_context(
                subprocess.Popen(
                    ["/zed/target/debug/zed", other, other / "readme.txt"],
                    cwd="/zed",
                    env=dict(os.environ, HOME=directory, SHELL="/bin/bash"),
                )
            )
            stack.callback(upstream.terminate)
            wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "upstream-project", check=False
                ),
                "upstream Zed",
            )
        for profile in ("first", "repeat"):
            started = time.monotonic()
            with subprocess.Popen(
                ["target/debug/ferron", project, source / "пример_0.rs"],
                env=dict(os.environ, HOME=directory, SHELL="/bin/bash"),
            ) as process:
                try:
                    window = (
                        wait_for(
                            lambda: xdo(
                                "search",
                                "--onlyvisible",
                                "--name",
                                "storefront",
                                check=False,
                            ),
                            "project",
                        )
                        .splitlines()[0]
                        .decode()
                    )
                    elapsed = time.monotonic() - started
                    xdo("windowfocus", window)
                    time.sleep(3)
                    status = Path(f"/proc/{process.pid}/status").read_text()
                    rss = next(
                        line for line in status.splitlines() if line.startswith("VmRSS")
                    )
                    print(profile, round(elapsed, 2), rss)
                    quit_ferron()
                    assert process.wait(timeout=10) == 0
                finally:
                    if process.poll() is None:
                        process.terminate()
            if upstream:
                assert upstream.poll() is None
                assert xdo(
                    "search", "--onlyvisible", "--name", "upstream-project", check=False
                )
                assert any((home / ".local/share/ferron").rglob("db.sqlite"))
                assert any((home / ".local/share/zed").rglob("db.sqlite"))
                print("Concurrent Zed PASS")
            assert all(marker.read_text() == '{"font_size": 22}' for marker in markers)


run_desktop(main)
