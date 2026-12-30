"""Switch the SDK while a Ferron Run or Debug configuration is alive."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.6)


def capture(name):
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (project / ".zed").mkdir(parents=True)
    server = home / "server"
    server.write_text(
        "#!/bin/sh\n"
        'printf "%s %s %s\\n" "$$" "$PWD" "$(command -v node)" >> "$HOME/servers"\n'
        "exec /usr/bin/python3 /repo/ferron/tests/f40-editor.py server\n"
    )
    server.chmod(0o755)
    sibling = home / "library"
    sibling.mkdir()
    other = sibling / "library.js"
    other.write_text("export const answer = 42;")
    (config / "settings.json").write_text(
        json.dumps(
            {
                "theme": "Ferron Studio Dark",
                "base_keymap": "JetBrains",
                "languages": {
                    "JavaScript": {"language_servers": ["typescript-language-server"]}
                },
                "lsp": {
                    "typescript-language-server": {"binary": {"path": str(server)}}
                },
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
                "node": {"path": "/node/bin/node", "npm_path": "/node/bin/npm"},
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps(
            [
                {
                    "bindings": {
                        "ctrl-alt-n": "ferron::ManageSdks",
                        "ctrl-alt-p": "pane::ActivateNextItem",
                    }
                }
            ]
        )
    )
    source = project / "probe.js"
    source.write_text("""
const fs = require('fs');
fs.appendFileSync('starts', process.pid+' '+process.execPath+'\\n');
setInterval(() => { if (fs.existsSync('release')) process.exit(0) }, 100);
""")
    debug = bool(os.getenv("FER_DAP"))
    scenario = {"label": "Probe", "cwd": "$ZED_WORKTREE_ROOT"}
    if debug:
        adapter = (
            home / ".local/share/ferron/debug_adapters/JavaScript/JavaScript_local"
        )
        adapter.mkdir(parents=True)
        (adapter / "js-debug").symlink_to("/js-debug")
        scenario.update(
            adapter="JavaScript",
            request="launch",
            type="pwa-node",
            program="$ZED_WORKTREE_ROOT/probe.js",
            console="internalConsole",
        )
        name = "debug.json"
    else:
        scenario.update(command="node", args=["probe.js"])
        name = "tasks.json"
    (project / ".zed" / name).write_text(json.dumps([scenario]))
    starts = project / "starts"
    with subprocess.Popen(
        ["target/debug/ferron", project, sibling, source, other],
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

            def servers():
                path = home / "servers"
                return path.read_text().splitlines() if path.exists() else []

            wait_for(lambda: len(servers()) >= 2, "both language servers")
            initial = {
                folder: pid
                for pid, folder, executable in (line.split() for line in servers())
                if executable == "/node/bin/node"
            }
            assert set(initial) == {str(project), str(sibling)}, servers()
            # The two worktrees finish opening in either order.
            if b"library.js" in xdo("getwindowname", window):
                xdo("key", "ctrl+alt+p")
            wait_for(
                lambda: b"probe.js" in xdo("getwindowname", window), "active probe.js"
            )
            time.sleep(0.5)
            click(1140, 17)
            capture("menu")
            click(1070, 118 if debug else 70)
            capture("selected")
            click(1244 if debug else 1210, 17)
            time.sleep(2)
            capture("started")
            wait_for(starts.exists, "initial run")
            pid, binary = starts.read_text().split()
            assert binary == "/node/bin/node", binary
            xdo("key", "ctrl+alt+n")
            time.sleep(1)
            click(333, 202)
            click(606, 580)
            xdo("key", "ctrl+a")
            xdo("type", "/next/bin/node")
            click(1086, 654)
            time.sleep(1)
            capture("changed")
            wait_for(lambda: len(servers()) >= 3, "new language server")
            assert servers()[-1].endswith(f" {project} /next/bin/node"), servers()
            wait_for(
                lambda: not Path("/proc", initial[str(project)]).exists(),
                "old LSP exit",
            )
            click(1086, 654)
            time.sleep(0.7)
            assert len(servers()) == 3, servers()
            assert Path("/proc", initial[str(sibling)]).exists()
            assert len(starts.read_text().splitlines()) == 1
            click(560, 576)
            time.sleep(2)
            capture("restarted")
            wait_for(lambda: len(starts.read_text().splitlines()) == 2, "restart")
            assert starts.read_text().splitlines()[1].endswith(" /next/bin/node")
            wait_for(lambda: not Path("/proc", pid).exists(), "old process exit")
            assert len(servers()) == 3, servers()
            assert Path("/proc", initial[str(sibling)]).exists()
            print(name, "scoped restart and LSP isolation PASS")
        finally:
            (project / "release").touch()
            time.sleep(0.4)
            process.terminate()
            process.wait(timeout=10)


run_desktop(main)
