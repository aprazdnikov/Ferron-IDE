"""Offline diagnostic navigation with the real Sonar Python analyzer."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import messages, quit_ferron, run_desktop, wait_for, xdo


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "sonar-test"
    project.mkdir()
    file = project / "example.py"
    source = "def same(value, extra):\n    if value == value:\n        return True\n    return False\n"
    file.write_text(source)
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    shutil.copy("ferron/profiles/sonar/keymap.json", config)
    settings = json.loads(Path("ferron/profiles/sonar/settings.json").read_text())
    settings["languages"]["Python"]["language_servers"].remove("...")
    settings.update(
        base_keymap="JetBrains",
        auto_update=False,
        restore_on_startup="none",
        session={"trust_all_worktrees": True},
    )
    (config / "settings.json").write_text(json.dumps(settings))
    shutil.copytree(
        "/sonar/ferron-sonar",
        home / ".local/share/ferron/extensions/installed/ferron-sonar",
    )
    (home / "bin").mkdir()
    (home / "bin/java").symlink_to(os.environ["SONAR_JAVA"])
    (home / ".bash_profile").write_text(
        'export PATH="$HOME/bin:/tools:/deps/bin:/usr/bin:/bin"\n'
    )
    wrapper = home / "bin/ferron-sonar"
    wrapper.write_text("""#!/bin/bash
set -o pipefail
tee "$HOME/requests" | /sonar/bin/ferron-sonar 2>"$HOME/errors" | tee "$HOME/responses"
""")
    wrapper.chmod(0o755)

    def diagnostics():
        return [
            msg["params"]["diagnostics"]
            for msg in messages(home / "responses")
            if msg.get("method") == "textDocument/publishDiagnostics"
            and msg["params"]["uri"] == file.as_uri()
        ]

    def found():
        batches = diagnostics()
        if not batches:
            return False
        positions = {
            item["code"]: item["range"]["start"]
            for item in batches[-1]
            if item.get("source") == "sonarlint"
        }
        return positions == {
            "python:S1172": {"line": 0, "character": 16},
            "python:S1764": {"line": 1, "character": 16},
        }

    env = dict(
        os.environ,
        HOME=str(home),
        SHELL="/bin/bash",
        PATH=f"{home}/bin:" + os.environ["PATH"],
    )
    with (home / "log").open("wb") as output:
        process = subprocess.Popen(
            ["target/debug/ferron", project, file],
            env=env,
            stdout=output,
            stderr=output,
        )
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "sonar-test", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            wait_for(found, "Sonar diagnostics", timeout=24)
            print("python:S1172 and python:S1764 PASS")
            time.sleep(1.5)
            xdo("key", "alt+g", "p")
            time.sleep(0.6)
            xdo("key", "--delay", "60", "Escape", *(["shift+Right"] * 5))
            xdo("type", "--delay", "50", "extra")
            xdo("key", "--delay", "100", "Escape", "ctrl+s")
            time.sleep(0.6)
            wait_for(
                lambda: file.read_text() == source.replace("== value", "== extra"),
                "navigate and edit",
                timeout=4,
            )
            wait_for(lambda: diagnostics()[-1] == [], "cleared diagnostics")
            print("Navigate, edit and clear PASS")
            xdo("key", "ctrl+z")
            wait_for(found, "diagnostics after unsaved change")
            print("Unsaved analysis PASS")
            xdo("key", "ctrl+s")
            time.sleep(0.6)
            quit_ferron()
            if process.wait(timeout=8):
                raise RuntimeError("Ferron exit failed")
        except Exception:
            print(file.read_text())
            for path in [
                home / "errors",
                home / "log",
                home / ".local/share/ferron/logs/Ferron.log",
            ]:
                if path.exists():
                    print(path.read_text(errors="replace")[-950:])
            print([str(msg)[:155] for msg in messages(home / "responses")][-6:])
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)


if __name__ == "__main__":
    run_desktop(main)
