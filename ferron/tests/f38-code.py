"""Run through ./ferron/tests/f5-desktop.sh ferron/tests/f38-code.py in the disposable desktop."""

import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import messages, quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.5)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    tools = home / "bin"
    tools.mkdir()
    os.environ.update(
        HOME=str(home),
        SHELL="/bin/bash",
        PATH=f"{tools}:/rust/bin:" + os.environ["PATH"],
    )
    project = Path(
        subprocess.check_output(
            ["ferron/tests/fer-06.sh", "--f4"], text=True
        ).splitlines()[-1]
    )
    source = project / "app/src/main.rs"
    if Path("/java-ext").is_dir():
        shutil.copytree(
            "/java-ext", home / ".local/share/ferron/extensions/installed/java"
        )
        (project / "Example.java").write_text(
            'public class Example {\n    public static void main(String[] args) throws Exception {\n        java.nio.file.Files.writeString(java.nio.file.Path.of("class.log"),"hello");\n    }\n}\n'
        )
        (project / ".zed/tasks.json").write_text(
            json.dumps(
                [
                    {
                        "label": "Run $ZED_CUSTOM_java_class_name",
                        "command": "java",
                        "args": ["$ZED_FILE"],
                        "tags": ["java-main"],
                    }
                ]
            )
        )
    for name, binary in [
        ("gdb", "/usr/bin/gdb"),
        ("rust-analyzer", "/rust/bin/rust-analyzer"),
    ]:
        wrapper = tools / name
        wrapper.write_text(f"""#!/bin/bash
set -o pipefail
echo "$RUSTUP_TOOLCHAIN" > "$HOME/{name}-$$.sdk"
tee "$HOME/{name}-$$.in" | {binary} "$@" | tee "$HOME/{name}-$$.out"
""")
        wrapper.chmod(0o755)
    cargo = tools / "cargo"
    cargo.write_text("""#!/bin/bash
log="$HOME/cargo-$$"
echo "$*" > "$log.args"
echo "$RUSTUP_TOOLCHAIN" > "$log.sdk"
/rust/bin/cargo "$@" > >(tee "$log.stdout") 2> >(tee "$log.stderr" >&2)
result=$?
wait
echo "$result" > "$log.exit"
exit "$result"
""")
    cargo.chmod(0o755)
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "ui_language": "ru-RU",
                "theme": "Ferron Studio Dark",
                "auto_update": False,
                "enable_language_server": False,
                "format_on_save": "off",
                "lsp": {
                    "rust-analyzer": {"binary": {"path": str(tools / "rust-analyzer")}}
                },
                "session": {"trust_all_worktrees": True},
            }
        )
    )

    def focus_workspace():
        window = (
            wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "ferron-06", check=False
                ),
                "workspace",
            )
            .splitlines()[0]
            .decode()
        )
        xdo("windowfocus", window)
        return window

    process = subprocess.Popen(["target/debug/ferron", project, source])
    try:
        focus_workspace()

        time.sleep(3)

        def invoked(prefix):
            return [
                file
                for file in home.glob("cargo-*.args")
                if file.read_text().startswith(prefix)
            ]

        sdk = home / "rust-local"
        (sdk / "bin").mkdir(parents=True)
        (sdk / "bin/rustc").symlink_to("/rust/bin/rustc")
        (sdk / "bin/cargo").symlink_to(cargo)
        for db in home.rglob("db.sqlite"):
            with sqlite3.connect(db) as connection:
                if connection.execute(
                    "SELECT 1 FROM sqlite_master WHERE name='kv_store'"
                ).fetchone():
                    connection.execute(
                        "INSERT INTO kv_store(key,value) VALUES (?,?)",
                        (f"ferron.sdk.rustc:{project}/app", str(sdk / "bin/rustc")),
                    )
                    break
        else:
            raise AssertionError("SDK store")
        capture("open")
        xdo("mousemove", "58", "123", "click", "1")
        time.sleep(1.2)
        source.write_text(source.read_text() + "// changed on disk\n")
        time.sleep(1.3)
        xdo("key", "Return")
        capture("stale")
        xdo("key", "Escape")
        time.sleep(0.5)
        assert not invoked("run ")
        print("Stale target rejected PASS")
        xdo("mousemove", "58", "123", "click", "1")
        time.sleep(0.8)
        capture("menu")
        xdo("key", "Escape")
        time.sleep(0.4)
        assert not invoked("run ") and not list(home.glob("gdb-*.out"))
        xdo("key", "ctrl+Home", "Down", "End", "ctrl+shift+76")
        time.sleep(1)
        capture("keyboard")
        xdo("key", "Return")
        wait_for(
            lambda: any(
                path.with_suffix(".stdout").exists()
                and "42" in path.with_suffix(".stdout").read_text()
                for path in invoked("run -p app")
            ),
            "run app",
        )
        capture("run")
        assert any(
            path.with_suffix(".sdk").read_text().strip() == str(sdk)
            for path in invoked("run -p app")
        )
        print("Run with module SDK PASS")
        xdo("mousemove", "280", "149", "click", "1")
        xdo("key", "ctrl+Home", "Down", "ctrl+74")
        time.sleep(0.45)
        xdo("mousemove", "58", "123", "click", "1")
        time.sleep(0.7)
        xdo("key", "Down")
        capture("debug")
        xdo("key", "Return")
        time.sleep(3)
        capture("stopped")
        session = wait_for(lambda: next(iter(home.glob("gdb-*.out")), None), "gdb", 15)
        wait_for(
            lambda: any(
                frame["name"] == "app::main" and frame["line"] == 2
                for message in messages(session)
                for frame in message.get("body", {}).get("stackFrames", [])
            ),
            "breakpoint",
        )
        print("GDB breakpoint PASS")
        xdo("key", "75")
        wait_for(
            lambda: any(
                message.get("event") == "exited" and message["body"]["exitCode"] == 0
                for message in messages(session)
            ),
            "resume",
        )
        time.sleep(0.8)
        xdo("key", "ctrl+shift+n")
        time.sleep(0.4)
        xdo("type", "lib.rs")
        time.sleep(0.6)
        xdo("key", "Return")
        time.sleep(1.3)
        xdo("key", "ctrl+Home", *(["Down"] * 6), "End", "ctrl+shift+76")
        time.sleep(0.8)
        capture("test")
        xdo("key", "Return")
        time.sleep(2)
        capture("result")

        wait_for(
            lambda: any(
                path.with_suffix(".stdout").exists()
                and "doubles_input ... ok" in path.with_suffix(".stdout").read_text()
                for path in invoked("test ")
            ),
            "test",
        )
        print("Test PASS")
        xdo("mousemove", "286", "164", "click", "1")
        if Path("/java-ext").is_dir():
            xdo("key", "ctrl+shift+n")
            time.sleep(0.5)
            xdo("type", "Example.java")
            time.sleep(0.6)
            xdo("key", "Return")
            time.sleep(1.7)
            xdo("key", "ctrl+Home", "End", "ctrl+shift+76")
            time.sleep(0.9)
            capture("class")
            xdo("key", "Return")
            time.sleep(2)
            capture("java-run")
            wait_for(lambda: (project / "class.log").is_file(), "class")
            print("Java class PASS")
            xdo("mousemove", "286", "164", "click", "1")
        quit_ferron()
        assert process.wait(timeout=10) == 0
    finally:
        if process.poll() is None:
            process.terminate()
        process.wait(timeout=10)


run_desktop(main)
