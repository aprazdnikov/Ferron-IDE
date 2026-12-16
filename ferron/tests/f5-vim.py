"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f5-vim.py."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def main():
    profile = Path("ferron/profiles/vim")
    home = Path(tempfile.mkdtemp())
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    settings = json.loads((profile / "settings.json").read_text())
    settings.update(
        restore_on_startup="none",
        auto_update=False,
        session={"trust_all_worktrees": True},
    )
    (config / "settings.json").write_text(json.dumps(settings))
    shutil.copy(profile / "keymap.json", config)
    project = home / "vim-test"
    project.mkdir()
    file = project / "words.txt"
    file.write_text("one\ntwo\nthree\n")
    log = home / "log"

    def verify(name, keys, expected):
        xdo("key", "--delay", "75", *keys.split())
        time.sleep(0.3)
        xdo("key", "colon", "w", "Return")
        wait_for(lambda: file.read_text() == expected, name, timeout=4)
        print(name, "PASS")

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
                    "search", "--onlyvisible", "--name", "vim-test", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(1)
            verify("insert and jk", "g g i a j k", "aone\ntwo\nthree\n")
            verify("visual", "0 v l U", "AOne\ntwo\nthree\n")
            verify("undo", "u", "aone\ntwo\nthree\n")
            verify(
                "macro", "g g q a I x Escape j q at a at at", "xaone\nxtwo\nxthree\n"
            )
            verify("delete and paste", "g g d d p", "xtwo\nxaone\nxthree\n")
            verify(
                "search and replace",
                "g g slash t h r Return R t h i r d Escape",
                "xtwo\nxaone\nxthird\n",
            )
            verify(
                "substitute",
                "colon percent s slash x slash z slash g Return",
                "ztwo\nzaone\nzthird\n",
            )
            quit_ferron()
            if process.wait(timeout=6):
                raise RuntimeError("Ferron exit failed")
        except Exception:
            print(repr(file.read_text()), log.read_text(errors="replace")[-600:])
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=4)


if __name__ == "__main__":
    run_desktop(main)
