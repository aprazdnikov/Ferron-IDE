"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f5-toml.py."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.7)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    settings = {
        "ui_language": "ru-RU",
        "base_keymap": "JetBrains",
        "theme": "Ferron Studio Dark",
        "auto_update": False,
        "enable_language_server": False,
        "session": {"trust_all_worktrees": True},
    }
    (config / "settings.json").write_text(json.dumps(settings))
    project = home / "catalog-test"
    project.mkdir()
    file = project / "example.toml"
    file.write_text('[package]\nname = "ferron"\n')
    log = home / "log"
    with log.open("wb") as output:
        process = subprocess.Popen(
            ["target/debug/ferron", project, file],
            env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
            stdout=output,
            stderr=output,
        )
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "catalog-test", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(2)
            capture("toml-before")
            xdo("mousemove", "965", "890", "click", "1")
            time.sleep(2)
            capture("toml-after")
            extensions = home / ".local/share/ferron/extensions"
            package = "toml"
            directory = extensions / "installed" / package

            def version():
                try:
                    index = json.loads((extensions / "index.json").read_bytes())
                except (OSError, json.JSONDecodeError):
                    return "pending"
                return (
                    index["extensions"]
                    .get(package, {})
                    .get("manifest", {})
                    .get("version")
                )

            wait_for(lambda: version() == "1.1.0", "TOML installed")
            for name in (
                "LICENSE",
                "LICENSE-grammar",
                "grammars/toml.wasm",
                "extension.wasm",
                "languages/toml/config.toml",
            ):
                if not (directory / name).is_file():
                    raise RuntimeError(f"Missing {name}")
            print("TOML 1.1.0 installed offline")
            quit_ferron()
            if process.wait(timeout=6):
                raise RuntimeError("Ferron exit failed")
        except Exception:
            capture("failure")
            print(log.read_text(errors="replace")[-800:])
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=4)


if __name__ == "__main__":
    run_desktop(main)
