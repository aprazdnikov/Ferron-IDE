"""Verify opt-in import and profile separation using disposable Linux accounts."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    project.mkdir()
    source = project / "example.rs"
    source.write_text("fn main() {}\n")
    settings = home / ".config/ferron/settings.json"
    settings.parent.mkdir(parents=True)
    settings.write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
                "enable_language_server": False,
                "ui_language": "ru-RU",
            }
        )
    )
    (settings.parent / "keymap.json").write_text(
        json.dumps(
            [
                {
                    "bindings": {
                        "ctrl-alt-n": "onboarding::ImportZedSettings",
                        "ctrl-alt-q": "zed::Quit",
                    }
                }
            ]
        )
    )
    zed = home / ".config/zed/settings.json"
    zed.parent.mkdir()
    zed.write_text(
        '// Zed preferences\n{"buffer_font_size": 19, "tab_size": 7, "auto_update": true, "terminal": {"env": {"TOKEN": "private"}}}'
    )
    for name in ("db", "extensions", "history", "sessions"):
        marker = home / ".local/share/zed" / name / "marker"
        marker.parent.mkdir(parents=True)
        marker.write_text(name)

    def snapshot():
        return {
            p: p.read_bytes()
            for root in (zed.parent, home / ".local/share/zed")
            for p in root.rglob("*")
            if p.is_file()
        }

    before = snapshot()
    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "example.rs", check=False
                ),
                "window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(2)
            initial = settings.read_text()
            assert "buffer_font_size" not in initial
            xdo("key", "ctrl+alt+n")
            time.sleep(1.3)
            if Path("/screens").is_dir():
                shutil.copyfile("/tmp/Xvfb_screen0", "/screens/prompt")
            xdo("mousemove", "680", "568", "click", "1")
            time.sleep(0.5)
            if Path("/screens").is_dir():
                shutil.copyfile("/tmp/Xvfb_screen0", "/screens/cancel")
            assert settings.read_text() == initial
            xdo("key", "ctrl+alt+n")
            time.sleep(1.3)
            xdo("mousemove", "680", "541", "click", "1")
            time.sleep(1)
            if Path("/screens").is_dir():
                shutil.copyfile("/tmp/Xvfb_screen0", "/screens/after")
            wait_for(lambda: "buffer_font_size" in settings.read_text(), "import")
            data = json.loads(settings.read_text())
            assert data["buffer_font_size"] == 19 and data["tab_size"] == 7
            assert not data["auto_update"] and "terminal" not in data
            assert data["base_keymap"] == "JetBrains"
            time.sleep(1)
            xdo("key", "ctrl+alt+q")
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
    assert before == snapshot()
    print("Zed isolation, cancellation and selective import PASS")


run_desktop(main)
