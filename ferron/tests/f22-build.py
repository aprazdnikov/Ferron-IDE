"""Offline Linux Build acceptance. See F19 in ferron/UPSTREAM.md for mounts."""

import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.5)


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
                "enable_language_server": False,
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
                        "ctrl-alt-1": "ferron::SaveLayout",
                        "ctrl-alt-2": "ferron::SaveRunLayout",
                        "ctrl-alt-3": "ferron::SaveDebugLayout",
                        "ctrl-alt-4": "ferron::RestoreRunLayout",
                    }
                }
            ]
        )
    )
    (project / "Cargo.toml").write_text(
        "[package]\nname='storefront'\nversion='1.0.0'\nedition='2021'\n"
    )
    if os.getenv("FER_DEPENDENCIES"):
        for name, dependency in [("storefront", "pricing"), ("pricing", "math"), ("math", None)]:
            root = project if name == "storefront" else project / name
            if root != project:
                (root / "src").mkdir(parents=True)
                (root / "src/lib.rs").touch()
            text = f"[package]\nname='{name}'\nversion='1.0.0'\nedition='2021'\n"
            if dependency:
                path = ("" if root == project else "../") + dependency
                text += f"[dependencies]\n{dependency}={{path='{path}'}}\n"
            (root / "Cargo.toml").write_text(text)
    (project / "src").mkdir()
    source = project / "src/main.rs"
    source.write_text(
        'fn main(){println!("Ferron");}\n#[test] fn my_test(){assert!(false);}'
    )
    (project / "lcov.info").write_text(
        "SF:src/main.rs\nDA:1,2\nDA:2,0\nend_of_record\n"
    )
    (project / ".ferron").mkdir()
    (project / "server.py").write_text("""
import os, socket
from pathlib import Path
assert Path('prepared').is_file()
with socket.socket() as listener:
    listener.settimeout(8)
    listener.bind(('127.0.0.1',0))
    listener.listen()
    Path("port").write_text(str(listener.getsockname()[1]))
    connection, _ = listener.accept()
    with connection:
        connection.sendall(os.environ["MESSAGE"].encode())
    Path("server").touch()
""")
    (project / "client.py").write_text("""
import socket, time
from pathlib import Path
for _ in range(100):
    if Path("port").is_file() and Path("port").read_text():
        break
    time.sleep(0.05)
with socket.create_connection(("127.0.0.1",int(Path("port").read_text())),timeout=3) as client:
    Path("client").write_bytes(client.makefile("rb").read())
""")
    (project / ".ferron/compound.json").write_text(
        json.dumps(
            {
                "before": [{"program": "touch", "args": ["prepared"]}],
                "run": [
                    {
                        "program": "python3",
                        "args": ["server.py"],
                        "env": {"MESSAGE": "Ferron"},
                    },
                    {"program": "python3", "args": ["client.py"]},
                ],
            }
        )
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
            xdo("key", "ctrl+alt+n")
            time.sleep(3)
            capture("build")
            assert (project / "target/debug/storefront").exists()
            if os.getenv("FER_DEPENDENCIES"):
                click(320, 639)
                time.sleep(2)
                capture("tree")
                click(1346, 51)
                time.sleep(1)
                capture("dependencies")
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            xdo("key", "ctrl+alt+t")
            time.sleep(2)
            capture("tests")
            click(420, 639)
            capture("coverage")
            click(420, 698)
            capture("coverage-editor")
            source.write_text(source.read_text() + "\n")
            time.sleep(1)
            capture("stale")
            click(515, 639)
            for name in ("prepared", "server", "client"):
                wait_for((project / name).exists, name)
            assert (project / "client").read_text() == "Ferron"
            capture("compound")
            (project / ".ferron/compound.json").write_text(
                json.dumps(
                    {
                        "run": [
                            {
                                "program": "sh",
                                "args": [
                                    "-c",
                                    "touch started; sleep 3; touch unexpected",
                                ],
                            }
                        ]
                    }
                )
            )
            click(515, 639)
            wait_for((project / "started").exists, "long process")
            capture("long")
            click(1060, 639)
            time.sleep(3)
            capture("stopped")
            assert not (project / "unexpected").exists()
            build_script = project / "build.rs"
            build_script.write_text(
                'fn main(){std::fs::write("compiling","yes").unwrap();'
                "std::thread::sleep(std::time::Duration::from_secs(5));"
                'std::fs::write("leaked","yes").unwrap();}'
            )
            xdo("key", "ctrl+alt+n")
            wait_for((project / "compiling").exists, "Cargo build script")
            xdo("key", "ctrl+alt+n")
            time.sleep(0.35)
            capture("duplicate")
            click(1060, 639)
            time.sleep(0.5)
            build_script.unlink()
            (project / ".ferron/compound.json").write_text(
                json.dumps(
                    {
                        "before": [{"program": "false"}],
                        "run": [{"program": "touch", "args": ["should-not-run"]}],
                    }
                )
            )
            click(515, 639)
            time.sleep(0.5)
            assert not (project / "should-not-run").exists()
            for key in ("1", "2", "3", "4"):
                xdo("key", "ctrl+alt+" + key)
                time.sleep(0.35)
            (project / "src/lib.rs").write_text("pub fn broken(){\n    missing();\n}\n")
            xdo("key", "ctrl+alt+n")
            time.sleep(2)
            capture("diagnostic")
            click(437, 722)
            wait_for(
                lambda: b"lib.rs" in xdo("getwindowname", window), "Rust diagnostic"
            )
            capture("diagnostic-open")
            (project / "src/lib.rs").write_text("pub fn fixed() {}\n")
            click(1060, 639)
            wait_for(
                (project / "target/debug/libstorefront.rlib").exists, "successful rerun"
            )
            capture("rerun")
            assert not (project / "leaked").exists()
            quit_ferron()
            assert process.wait(timeout=10) == 0
            layouts = set()
            for database in home.rglob("db.sqlite"):
                with sqlite3.connect(database) as connection:
                    if connection.execute(
                        "SELECT 1 FROM sqlite_master WHERE name='kv_store'"
                    ).fetchone():
                        layouts.update(
                            key
                            for (key,) in connection.execute(
                                "SELECT key FROM kv_store WHERE key LIKE 'layout:%'"
                            )
                        )
            assert layouts == {
                f"layout:{slot}:ferron.run.local:{project}"
                for slot in ("Edit", "Run", "Debug")
            }, layouts
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
