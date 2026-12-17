"""Formatting preview in the disposable Ferron Linux desktop."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.6)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.5)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "ui_language": "ru-RU",
                "theme": "Ferron Studio Dark",
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "format_on_save": "off",
                "autosave": "off",
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    project.mkdir()
    (project / ".editorconfig").write_text(
        "root = true\n[*.rs]\nindent_style = space\nindent_size = 2\n"
    )
    (project / "rustfmt.toml").write_text("tab_spaces = 2\n")
    source = project / "main.rs"
    original = 'fn subtotal(price:i32,qty:i32)->i32{price*qty}\n\n// Compute final price\nfn total(price: i32, tax: i32) -> i32 {\n  price + tax\n}\n\nfn main(){let value=total(subtotal(15,2),3);println!("{value}");}\n'
    source.write_text(original)
    fixtures = {}
    if os.getenv("FERRON_FORMAT_ALL"):
        for name in ("java", "kotlin"):
            extension = Path("/extensions") / name
            if extension.is_dir():
                shutil.copytree(
                    extension, home / ".local/share/ferron/extensions/installed" / name
                )
        tools = home / "bin"
        tools.mkdir()
        for name, jar in [("google-java-format", "java"), ("ktlint", "kotlin")]:
            script = tools / name
            script.write_text(f'#!/bin/sh\nexec java -jar /tools/{jar}.jar "$@"\n')
            script.chmod(0o755)
        os.environ["PATH"] = f"{tools}:" + os.environ["PATH"]
        modules = project / "node_modules"
        modules.mkdir()
        (modules / "prettier").symlink_to("/prettier")
        fixtures = {
            "Example.py": ("answer=42", "answer = 42"),
            "Example.ts": ("const answer=42", "const answer = 42;"),
            "Example.go": (
                "package main\nfunc answer()int{return 42}",
                "func answer() int { return 42 }",
            ),
            "Example.java": ("class Example{int answer=42;}", "  int answer = 42;"),
            "Example.kt": ("val answer=42", "val answer = 42"),
        }
        for name, (before, _) in fixtures.items():
            (project / name).write_text(before + "\n")
    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", "storefront", check=False
                    ),
                    "window",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            time.sleep(2)
            xdo("key", "ctrl+alt+shift+l")
            time.sleep(1)
            capture("preview")
            assert source.read_text() == original
            click(1165, 144)
            capture("next")
            xdo("key", "Escape")
            capture("cancel")
            xdo("key", "ctrl+s")
            time.sleep(0.5)
            assert source.read_text() == original
            xdo("key", "ctrl+alt+shift+l")
            time.sleep(1)
            xdo("key", "Return")
            capture("applied")
            xdo("key", "ctrl+s")
            time.sleep(0.6)
            assert "  let value = total(subtotal(15, 2), 3);" in source.read_text(), (
                source.read_text()
            )
            xdo("key", "ctrl+z")
            time.sleep(0.5)
            xdo("key", "ctrl+s")
            capture("undo")
            assert source.read_text() == original, source.read_text()
            print("Preview, cancel, apply and single undo PASS")
            xdo("key", "ctrl+alt+shift+l")
            time.sleep(1.3)
            updated = "// external edit\n" + original
            source.write_text(updated)
            time.sleep(1.5)
            xdo("key", "Return")
            capture("stale")
            xdo("key", "Escape")
            time.sleep(0.35)
            xdo("key", "ctrl+s")
            time.sleep(0.55)
            assert source.read_text() == updated, source.read_text()
            print("External edit preserved PASS")
            for name, (before, after) in fixtures.items():
                xdo("key", "ctrl+shift+n")
                time.sleep(0.35)
                xdo("type", name)
                time.sleep(0.4)
                xdo("key", "Return")
                time.sleep(0.8)
                assert name in xdo("getwindowname", window).decode(), name
                xdo("key", "ctrl+alt+shift+l")
                time.sleep(2 if name.endswith((".java", ".kt")) else 0.9)
                capture(name)
                path = project / name
                assert path.read_text() == before + "\n"
                xdo("key", "Return")
                time.sleep(0.35)
                xdo("key", "ctrl+s")
                time.sleep(0.55)
                assert after in path.read_text(), (name, path.read_text())
                print(name, "PASS")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
