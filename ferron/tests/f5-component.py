"""Open the generated Preact project in the isolated F5 desktop."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "ferron-web"
    shutil.copytree("/web", project, symlinks=True)
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    source = project / "tests/component.test.tsx"
    with subprocess.Popen(
        ["target/debug/ferron", project, source], env=dict(os.environ, HOME=str(home))
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search",
                        "--onlyvisible",
                        "--name",
                        "component.test.tsx",
                        check=False,
                    ),
                    "TSX editor",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            xdo("key", "ctrl+Home", *(["Down"] * 6), "Home", *(["Right"] * 24))

            def navigate():
                if b"PriceLabel.tsx" in xdo("getwindowname", window):
                    return True
                xdo("key", "ctrl+b")
                time.sleep(1)

            wait_for(navigate, "Preact component definition", 35)
            print("TSX definition PASS")
            xdo("key", "ctrl+End", "Return")
            xdo("type", "const   amount=42")
            xdo("key", "ctrl+s")
            wait_for(
                lambda: (
                    "const amount = 42;" in (project / "src/PriceLabel.tsx").read_text()
                ),
                "TSX Prettier",
            )
            print("TSX format PASS")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()


if __name__ == "__main__":
    run_desktop(main)
