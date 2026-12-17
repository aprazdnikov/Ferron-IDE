"""Offline Linux SDK acceptance. See F9 in ferron/UPSTREAM.md for mounts."""

import json
import os
import shutil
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
                "theme": "Ferron Studio Dark",
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    source = project / "main.py"
    source.write_text(
        'import sys, pathlib\npathlib.Path("ran").write_text(sys.executable)\n'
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
            click(1140, 17)
            capture("sdk-menu")
            click(1080, 318)
            time.sleep(0.8)
            capture("sdk-window")
            click(555, 580)
            time.sleep(3)
            capture("sdk-created")
            interpreter = project / ".venv/bin/python"
            wait_for((project / ".venv/bin/pip").is_file, "creation")
            time.sleep(0.8)
            click(1086, 654)
            time.sleep(1)
            capture("sdk-applied")
            marker = project / ".venv/pyvenv.cfg"
            stamp = marker.stat().st_mtime_ns
            click(555, 580)
            time.sleep(1)
            assert marker.stat().st_mtime_ns == stamp
            capture("sdk-exists")
            for title, y, path in [
                ("jdk", 176, "/usr/lib/jvm/java-25-openjdk-amd64"),
                ("node", 202, "/usr/local/bin/node"),
                ("go", 230, "/sdk/go"),
                ("rust", 258, "/sdk/rust"),
            ]:
                click(333, y)
                click(606, 580)
                xdo("key", "ctrl+a")
                xdo("type", path)
                click(1086, 654)
                time.sleep(0.6)
                capture("sdk-" + title)
            click(1036, 654)
            (project / "Check.java").write_text(
                'import java.nio.file.*; class Check { public static void main(String[] args) throws Exception { Files.writeString(Path.of("jdk-home"),System.getenv("JAVA_HOME")); } }'
            )
            (project / "node.js").write_text(
                'require("fs").writeFileSync("node-home", process.execPath)'
            )
            (project / "check.go").write_text(
                'package main\nimport ("os";"runtime")\nfunc main(){os.WriteFile("go-home",[]byte(runtime.GOROOT()),0600)}'
            )
            (project / "check.rs").write_text("fn main() {}")
            (project / ".zed").mkdir(exist_ok=True)
            for name, cmd, args, file, expected in [
                (
                    "Python",
                    "$ZED_CUSTOM_PYTHON_ACTIVE_ZED_TOOLCHAIN",
                    ["main.py"],
                    "ran",
                    str(interpreter),
                ),
                (
                    "JDK",
                    "java",
                    ["Check.java"],
                    "jdk-home",
                    "/usr/lib/jvm/java-25-openjdk-amd64",
                ),
                ("Node", "node", ["node.js"], "node-home", "/opt/nodejs/"),
                (
                    "Rust",
                    "rustc",
                    ["--emit=metadata", "check.rs"],
                    "libcheck.rmeta",
                    None,
                ),
                ("Go", "go", ["run", "check.go"], "go-home", "/sdk/go"),
            ]:
                (project / ".zed/tasks.json").write_text(
                    json.dumps(
                        [
                            {
                                "label": name,
                                "command": cmd,
                                "args": args,
                                "cwd": "$ZED_WORKTREE_ROOT",
                            }
                        ]
                    )
                )
                time.sleep(1.3)
                click(1140, 17)
                click(1070, 70)
                click(1220, 17)
                time.sleep(1)
                capture("launch-" + name)
                wait_for((project / file).exists, name, timeout=45)
                if expected:
                    assert (project / file).read_text().startswith(expected), (
                        project / file
                    ).read_text()
                print(name, "PASS", flush=True)
            click(501, 179)
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)

    (project / "go-home").unlink()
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
                    "restart",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            time.sleep(2)
            click(1220, 17)
            wait_for((project / "go-home").exists, "restored SDK", timeout=30)
            assert (project / "go-home").read_text() == "/sdk/go"
            print("Go SDK after restart PASS", flush=True)
            click(501, 179)
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)

    other = home / "sibling"
    (other / ".zed").mkdir(parents=True)
    (other / ".zed/tasks.json").write_text((project / ".zed/tasks.json").read_text())
    (other / "check.go").write_text(
        'package main\nimport ("os")\nfunc main(){os.WriteFile("isolated",[]byte("root="+os.Getenv("GOROOT")),0600)}'
    )
    (other / "main.py").touch()
    with subprocess.Popen(
        ["target/debug/ferron", other, other / "main.py"],
        env=dict(
            os.environ,
            HOME=str(home),
            SHELL="/bin/bash",
            PATH=os.environ["PATH"] + ":/sdk/go/bin",
        ),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", "sibling", check=False
                    ),
                    "sibling",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            time.sleep(2)
            click(1140, 17)
            click(1070, 70)
            click(1220, 17)
            wait_for((other / "isolated").exists, "isolated SDK", timeout=30)
            assert (other / "isolated").read_text() == "root="
            print("Sibling project isolation PASS", flush=True)
            click(501, 179)
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
