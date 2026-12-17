"""Start two real npm builds in a single window and hold both until released."""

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
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "ui_language": "ru-RU",
                "base_keymap": "JetBrains",
                "auto_update": False,
                "enable_language_server": False,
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
                        "ctrl-alt-p": "pane::ActivateNextItem",
                    }
                }
            ]
        )
    )
    roots = [home / name for name in ("backend", "frontend")]
    sources = []
    for root in roots:
        root.mkdir()
        source = root / (root.name + ".js")
        sources.append(source)
        (root / "package.json").write_text(
            json.dumps({"name": root.name, "scripts": {"build": "node " + source.name}})
        )
        source.write_text("""
const fs=require('fs');
const name=process.env.npm_package_name;
console.log('started '+name);
fs.writeFileSync('running',name);
const timer=setInterval(()=>{
    if(fs.existsSync('release')){
        clearInterval(timer);
        fs.writeFileSync('finished',name);
        console.log('completed '+name);
    }
},100);
""")
    with subprocess.Popen(
        ["target/debug/ferron", *roots, *sources],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = wait_for(
                lambda: xdo(
                    "search",
                    "--onlyvisible",
                    "--name",
                    r"(frontend|backend)\.js",
                    check=False,
                ),
                "window",
            ).splitlines()
            assert len(window) == 1
            xdo("windowfocus", window[0].decode())
            time.sleep(2)
            capture("roots")
            xdo("key", "ctrl+alt+n")
            wait_for(
                lambda: any((root / "running").is_file() for root in roots),
                "first build",
            )
            xdo("mousemove", "411", "146", "click", "1")
            xdo("key", "ctrl+alt+p")
            time.sleep(0.5)
            xdo("key", "ctrl+alt+n")
            time.sleep(1)
            capture("parallel")
            wait_for(
                lambda: all((root / "running").is_file() for root in roots),
                "parallel builds",
            )
            for root in roots:
                assert (root / "running").read_text() == root.name
                (root / "release").touch()
                wait_for((root / "finished").is_file, root.name)
                assert (root / "finished").read_text() == root.name
            time.sleep(0.7)
            capture("completed")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()


run_desktop(main)
