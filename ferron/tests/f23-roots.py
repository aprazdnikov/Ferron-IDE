"""Start two real npm builds in a single window and hold both until released."""

import json
import os
import shutil
import sqlite3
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
                        "ctrl-alt-s": "ferron::ManageSdks",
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
fs.writeFileSync('runtime',process.execPath);
fs.writeFileSync('version',process.version);
fs.appendFileSync('pids',process.pid+'\\n');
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
            if os.getenv("FER_ROOTS"):
                database = next(path for path in home.rglob("db.sqlite") if
                    sqlite3.connect(path).execute("select 1 from kv_store where key='session_id'").fetchone())
                with sqlite3.connect(database) as db:
                    for root in roots:
                        db.execute("insert or replace into kv_store (key,value) values (?,?)",
                                   (f"ferron.sdk.node:{root}", f"/{root.name}/bin/node"))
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
            if os.getenv("FER_RESTART_BUILD"):
                previous = {root: (root / "pids").read_text() for root in roots}
                assert len({(root / "version").read_text() for root in roots}) == 2
                xdo("key", "ctrl+alt+s")
                time.sleep(1)
                xdo("mousemove", "333", "202", "click", "1")
                time.sleep(0.5)
                xdo("mousemove", "606", "580", "click", "1")
                xdo("key", "ctrl+a")
                xdo("type", "/node/bin/node")
                xdo("mousemove", "1086", "654", "click", "1")
                time.sleep(1)
                xdo("key", "Escape")
                time.sleep(0.6)
                capture("offer")
                assert all((root / "pids").read_text() == previous[root] for root in roots)
                xdo("mousemove", "915", "634", "click", "1")
                time.sleep(1)
                capture("resumed")
                changed = wait_for(lambda: next((root for root in roots
                    if (root / "pids").read_text() != previous[root]), None), "restart build")
                assert (changed / "runtime").read_text() == "/node/bin/node"
                assert len((changed / "pids").read_text().splitlines()) == 2
                for root in roots:
                    if root != changed:
                        assert (root / "pids").read_text() == previous[root]
                        assert Path("/proc", previous[root].strip()).exists()
                print("Independent build restart PASS")
            for root in roots:
                assert (root / "running").read_text() == root.name
                (root / "release").touch()
                wait_for((root / "finished").is_file, root.name)
                assert (root / "finished").read_text() == root.name
            time.sleep(0.7)
            capture("completed")
            if os.getenv("FER_ROOTS") and not os.getenv("FER_RESTART_BUILD"):
                for root in roots:
                    assert (root / "runtime").read_text() == f"/{root.name}/bin/node", (root / "runtime").read_text()
                assert len({(root / "version").read_text() for root in roots}) == 2
                xdo("key", "alt+6")
                time.sleep(1)
                for x, y in [(430, 642), (520, 642), (65, 906)]:
                    xdo("mousemove", str(x), str(y), "click", "1")
                    time.sleep(0.6)
                capture("first")
                xdo("mousemove", "70", "878", "click", "1")
                time.sleep(0.6)
                capture("second")
                with sqlite3.connect(database) as db:
                    catalog = json.loads(db.execute("select value from kv_store where key='ferron.inspections.v2'").fetchone()[0])
                    assert len(catalog["projects"]) == 1
                print("Independent SDKs and local profile PASS")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()


run_desktop(main)
