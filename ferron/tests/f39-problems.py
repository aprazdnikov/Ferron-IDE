"""Offline Problems panel acceptance in the disposable Ferron desktop."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "ui_language": "ru-RU",
                "theme": "Ferron Studio Dark",
                "base_keymap": "JetBrains",
                "lsp": {"rust-analyzer": {"binary": {"path": "/rust/bin/rust-analyzer"}}},
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps(
            [
                {
                    "bindings": {
                        "ctrl-alt-n": "ferron::BuildProject",
                        "ctrl-alt-t": "ferron::RunProjectTests",
                    }
                }
            ]
        )
    )
    (project / "Cargo.toml").write_text(
        "[package]\nname='storefront'\nversion='1.0.0'\nedition='2021'\n"
    )
    (project / "src").mkdir()
    source = project / "src/main.rs"
    source.write_text(
        'fn main(){println!("Ferron");}\n#[test] fn my_test(){assert!(false);}'
    )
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
            xdo("key", "ctrl+alt+t")
            time.sleep(2)
            capture("tests")
            library = project / "src/lib.rs"
            library.write_text("pub fn broken(){\n    missing();\n}\n")
            xdo("key", "ctrl+alt+n")
            time.sleep(4)
            capture("build")
            xdo("key", "alt+6")
            time.sleep(2)
            capture("panel")
            for key, name in [("Down", "first"), ("Down", "second"), ("Up", "back")]:
                xdo("key", key)
                time.sleep(1)
                capture(name)
            xdo("key", "Return")
            time.sleep(0.5)
            xdo("key", "ctrl+alt+Left")
            time.sleep(1)
            capture("history")
            xdo("key", "ctrl+alt+Right")
            time.sleep(0.7)
            capture("forward")
            xdo("key", "ctrl+a", "BackSpace", "ctrl+s")
            wait_for(lambda: not library.read_text().strip(), "saved fix")
            time.sleep(1)
            xdo("key", "ctrl+alt+n")
            time.sleep(3)
            assert (project / "target/debug/storefront").exists()
            xdo("key", "alt+6")
            time.sleep(3)
            capture("fixed")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
