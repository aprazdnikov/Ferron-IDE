"""Offline editor comparison with Java and Kotlin extensions mounted read-only."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo

SAMPLES = {
    "Cart.py": (
        "Python",
        "basedpyright",
        "def total(price: int):\n    return price * 2",
    ),
    "cart.rs": (
        "Rust",
        "rust-analyzer",
        "fn total(price: i32) -> i32 {\n    price * 2\n}",
    ),
    "cart.ts": (
        "TypeScript",
        "typescript-language-server",
        "function total(price: number) {\n    return price * 2;\n}",
    ),
    "Cart.java": (
        "Java",
        "jdtls",
        "class Cart {\n    int total(int price) {\n        return price * 2;\n    }\n}",
    ),
    "Cart.kt": (
        "Kotlin",
        "kotlin-language-server",
        "fun total(price: Int): Int {\n    return price * 2\n}",
    ),
}


def send(message):
    data = json.dumps(dict(message, jsonrpc="2.0")).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(data)}\r\n\r\n".encode() + data)
    sys.stdout.buffer.flush()


def server():
    stream = sys.stdin.buffer
    while header := stream.readline():
        length = int(header.split(b":")[1])
        while stream.readline().strip():
            pass
        message = json.loads(stream.read(length))
        method = message.get("method")
        if method == "exit":
            return
        if "id" in message and method:
            result = None
            if method == "initialize":
                result = {"capabilities": {"textDocumentSync": 1}}
            send({"id": message["id"], "result": result})
        if method == "textDocument/didOpen":
            document = message["params"]["textDocument"]
            uri = document["uri"]
            warning = {
                "message": "Проверка редактора",
                "severity": 2,
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 0, "character": 3},
                },
            }
            send(
                {
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": [warning]},
                }
            )
            (Path.home() / Path(uri).name).touch()


def check(enabled):
    home = Path(tempfile.mkdtemp())
    project = home / "Checkout"
    project.mkdir()
    for extension in ("java", "kotlin"):
        shutil.copytree(
            "/" + extension,
            home / ".local/share/ferron/extensions/installed" / extension,
        )
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    wrapper = home / "server"
    wrapper.write_text(
        f"#!/bin/sh\nexec /usr/bin/python3 {Path(__file__).resolve()} server\n"
    )
    wrapper.chmod(0o755)
    initial = Path("assets/settings/initial_user_settings.json").read_text()
    settings = json.loads(re.sub(r",\s*}", "}", re.sub(r"(?m)^\s*//.*$", "", initial)))
    profile = json.loads(Path("ferron/profiles/studio.json").read_text())
    for key, value in profile["profiles"]["Ferron Studio"]["settings"].items():
        assert settings[key] == value, key
    themes = json.loads(Path("assets/themes/ferron/ferron.json").read_text())
    style = next(
        theme["style"] for theme in themes["themes"] if theme["appearance"] == "dark"
    )
    warning = bytes.fromhex(style["warning"][1:])[::-1]
    keyword = bytes.fromhex(style["syntax"]["keyword"]["color"][1:])[::-1]
    settings.update(
        auto_update=False,
        theme="Ferron Studio Dark",
        enable_language_server=enabled,
        session={"trust_all_worktrees": True},
        languages={},
        lsp={},
    )
    for name, (language, adapter, code) in SAMPLES.items():
        (project / name).write_text(code + "\n")
        settings["languages"][language] = {"language_servers": [adapter]}
        settings["lsp"][adapter] = {"binary": {"path": str(wrapper)}}
    (config / "settings.json").write_text(json.dumps(settings))
    mode = "lsp" if enabled else "syntax"
    with subprocess.Popen(
        ["target/debug/ferron", project, project / "Cart.py"],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "Checkout", check=False
                ),
                "window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(2)
            for name in SAMPLES:
                if name != "Cart.py":
                    xdo("key", "ctrl+shift+n")
                    time.sleep(0.3)
                    xdo("type", name)
                    time.sleep(0.4)
                    xdo("key", "Return")
                time.sleep(1)
                if enabled:
                    wait_for((home / name).exists, f"didOpen {name}")
                    wait_for(
                        lambda: warning in Path("/tmp/Xvfb_screen0").read_bytes(),
                        "warning",
                    )
                frame = Path("/tmp/Xvfb_screen0").read_bytes()
                assert (warning in frame) == enabled, name
                assert frame.count(keyword) >= 5, name
                if Path("/screens").is_dir():
                    shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{mode}-{name}")
                print(mode, name, (home / name).exists())
            if not enabled:
                assert not any((home / name).exists() for name in SAMPLES)
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


if sys.argv[1:] == ["server"]:
    server()
else:
    run_desktop(lambda: (check(False), check(True)))
