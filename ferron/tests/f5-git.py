"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f5-git.py."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def main():
    profile = Path("ferron/profiles/git")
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
    project = home / "git-test"
    project.mkdir()
    shutil.copy(profile / "tasks.json", config)
    directory = project / "nested"
    directory.mkdir()
    file = directory / "demo file.txt"
    log = home / "log"
    trace = home / "trace"
    env = dict(os.environ, HOME=str(home), SHELL="/bin/bash")

    def git(*args):
        return subprocess.check_output(
            ["git", *args], cwd=project, env=env, text=True
        ).strip()

    git("init", "-b", "main")
    for author, value in [("Alice", "first"), ("Boris", "second")]:
        file.write_text(f"stable\n{value}\n")
        git("add", ".")
        git(
            "-c",
            f"user.name={author}",
            "-c",
            f"user.email={author}@example.org",
            "commit",
            "-m",
            f"Set {value}",
        )
    git("branch", "review", "HEAD~1")
    editor_env = dict(env, GIT_TRACE2_EVENT=str(trace))
    path = str(file.relative_to(project))

    def completed(command, *arguments):
        if not trace.exists():
            return False
        sessions = set()
        for line in trace.read_bytes().splitlines(keepends=True):
            if not line.endswith(b"\n"):
                continue
            event = json.loads(line)
            if event["event"] == "start":
                args = event["argv"][1:]
                if command in args and all(argument in args for argument in arguments):
                    sessions.add(event["sid"])
            if (
                event["event"] == "exit"
                and event["sid"] in sessions
                and event["code"] == 0
            ):
                return True
        return False

    def gutter():
        # Compare the editor's left margin before and after toggling annotations.
        pixels = Path("/tmp/Xvfb_screen0").read_bytes()[-1400 * 960 * 4 :]
        return b"".join(
            pixels[row * 5600 : row * 5600 + 800] for row in range(110, 165)
        )

    with log.open("wb") as output:
        process = subprocess.Popen(
            ["target/debug/ferron", project, file],
            env=editor_env,
            stdout=output,
            stderr=output,
        )
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "git-test", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            wait_for(lambda: completed("blame", path), "inline blame")
            xdo("key", "Down")
            time.sleep(0.6)
            before = gutter()
            xdo("key", "alt+g", "b")
            wait_for(
                lambda: sum(a != b for a, b in zip(before, gutter())) > 1500,
                "blame gutter",
            )
            wait_for(
                lambda: completed(
                    "show", git("rev-parse", "HEAD"), git("rev-parse", "HEAD~1")
                ),
                "both blame commits",
            )
            print("blame PASS")
            xdo("key", "alt+g", "l")
            wait_for(
                lambda: completed("log", "-L", "2,2:./demo file.txt"), "line history"
            )
            print("line history PASS")
            xdo("mousemove", "500", "145", "click", "1")
            xdo("key", "alt+g", "s")
            time.sleep(0.5)
            xdo("type", "review")
            xdo("key", "Return")
            wait_for(
                lambda: (
                    git("branch", "--show-current") == "review"
                    and file.read_text() == "stable\nfirst\n"
                ),
                "switch branch",
            )
            print("branch PASS")
            time.sleep(0.5)
            xdo("key", "alt+g", "h")
            wait_for(lambda: completed("log", "--follow", path), "file history")
            print("file history PASS")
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
