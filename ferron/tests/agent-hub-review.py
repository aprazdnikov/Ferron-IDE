"""Local review fixture for the isolated git-context-test build."""
import json
import os
import shutil
import subprocess
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def main():
    config = Path("/tmp/.config/ferron")
    config.mkdir(parents=True, exist_ok=True)
    (config / "settings.json").write_text(json.dumps(dict(
        ui_language=os.environ["LANGUAGE_CASE"], auto_update=False,
        disable_ai=True, enable_language_server=False, theme="Ferron Studio Dark",
        session=dict(trust_all_worktrees=True))))
    (config / "keymap.json").write_text(json.dumps([
        {"bindings": {"ctrl-alt-j": "agent_hub::ReviewExample"}}]))
    project = Path("/tmp/A/магазин")
    project.mkdir(parents=True, exist_ok=True)
    source = project / "answer.py"
    source.write_text("answer = 0\n")
    with subprocess.Popen(["target/debug/ferron", project, source]) as process:
        try:
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "answer.py",
                                          check=False), "answer.py", timeout=40).splitlines()[0].decode()
            xdo("windowfocus", window)
            time.sleep(1.5)
            xdo("key", "ctrl+alt+j")
            time.sleep(1)
            shutil.copyfile("/tmp/Xvfb_screen0", "/screens/summary.xwd")
            for name, x, y in json.loads(os.getenv("REVIEW_CLICKS", "[]")):
                xdo("mousemove", str(x), str(y), "click", "1")
                time.sleep(0.5)
                shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{name}.xwd")
            assert process.poll() is None
            assert source.read_text() == "answer = 0\n"
        finally:
            process.terminate()


run_desktop(main)
