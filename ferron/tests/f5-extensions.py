"""Offline Linux smoke test. Run through f5-extensions.sh."""

import hashlib
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
from pathlib import Path

from f5_desktop import messages, quit_ferron, run_desktop, wait_for, xdo


def completed(directory):
    requests = {
        msg["id"]
        for msg in messages(directory / "requests")
        if msg.get("method") == "textDocument/completion"
        and msg["params"]["position"] == {"line": 1, "character": 3}
    }
    for msg in messages(directory / "responses"):
        if msg.get("id") in requests and msg.get("result"):
            result = msg["result"]
            items = result if isinstance(result, list) else result.get("items", [])
            if any(item.get("label") == "div" for item in items):
                return True
    return False


def packages():
    releases = {}
    for line in Path(__file__).with_name("extensions.lock").read_text().splitlines():
        name, version, digest = line.split()
        archive = Path("/packages") / f"{name}-{version}.tar.gz"
        if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
            raise ValueError(f"SHA-256 mismatch: {archive}")
        releases.setdefault(name, []).append((version, archive))
    return releases


def index_matches(path, expected):
    try:
        index = json.loads(path.read_bytes())
    except (OSError, json.JSONDecodeError):
        return False
    for name in ("html", "catppuccin"):
        entry = index["extensions"].get(name)
        if (entry["manifest"]["version"] if entry else None) != expected.get(name):
            return False
    themes = [
        key
        for key, entry in index["themes"].items()
        if entry["extension"] == "catppuccin"
    ]
    languages = [
        key for key, entry in index["languages"].items() if entry["extension"] == "html"
    ]
    if not expected:
        return not themes and not languages
    return {"Catppuccin Mocha", "Catppuccin Latte"} <= set(
        themes
    ) and "HTML" in languages


def run_stage(home, stage, expected, theme):
    directory = home / stage
    directory.mkdir()
    extensions = home / ".local/share/ferron/extensions"
    config = home / ".config/ferron"
    config.mkdir(parents=True, exist_ok=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "theme": theme,
                "base_keymap": "JetBrains",
                "restore_on_startup": "none",
                "session": {"trust_all_worktrees": True},
                "auto_update": False,
                "languages": {
                    "HTML": {"language_servers": ["vscode-html-language-server"]}
                },
            }
        )
    )
    project = home / "compatibility"
    project.mkdir(exist_ok=True)
    file = project / "index.html"
    file.write_text("<html><body>\n<di\n</body></html>\n")
    env = dict(
        os.environ,
        HOME=str(home),
        SHELL="/bin/bash",
        TRACE=str(directory),
        PATH=f"{home}/bin:" + os.environ["PATH"],
    )
    with (directory / "log").open("wb") as log:
        process = subprocess.Popen(
            ["target/debug/ferron", project, file], env=env, stdout=log, stderr=log
        )
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "compatibility", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            wait_for(
                lambda: index_matches(extensions / "index.json", expected),
                "extension index",
            )
            if expected:
                colors = json.loads(
                    (
                        extensions / "installed/catppuccin/themes/catppuccin-mauve.json"
                    ).read_bytes()
                )
                color = next(
                    item["style"]["editor.background"]
                    for item in colors["themes"]
                    if item["name"] == theme
                )
                pixel = bytes.fromhex(color[1:])[::-1]
                wait_for(
                    lambda: (
                        Path("/tmp/Xvfb_screen0").read_bytes().count(pixel) > 100000
                    ),
                    theme,
                )
                wait_for(
                    lambda: any(
                        msg.get("method") == "textDocument/didOpen"
                        for msg in messages(directory / "requests")
                    ),
                    "HTML didOpen",
                )
            else:
                time.sleep(1)
            xdo("key", "ctrl+Home", "Down", "End")
            xdo("key", "ctrl+space")
            if expected:
                wait_for(lambda: completed(directory), "HTML completion div", 6)
            else:
                time.sleep(1)
                if (directory / "requests").exists():
                    raise RuntimeError("HTML server started after removal")

        finally:
            quit_ferron()
            try:
                process.wait(timeout=6)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=4)
            if process.returncode:
                raise RuntimeError(f"Ferron exit {process.returncode}")


def main():
    releases = packages()
    server = json.loads(
        Path(
            "/node_modules/@zed-industries/vscode-langservers-extracted/package.json"
        ).read_bytes()
    )
    if server["version"] != "4.10.8":
        raise ValueError("Expected HTML server 4.10.8")
    print(
        subprocess.check_output(["node", "--version"], text=True).strip(),
        server["version"],
    )
    home = Path(tempfile.mkdtemp())
    (home / "bin").mkdir()
    (home / ".bash_profile").write_text(
        'export PATH="$HOME/bin:/tools:/deps/bin:/usr/bin:/bin"\n'
    )
    wrapper = home / "bin/vscode-html-language-server"
    wrapper.write_text("""#!/bin/sh
tee "$TRACE/requests" | /node_modules/.bin/vscode-html-language-server "$@" | tee "$TRACE/responses"
""")
    wrapper.chmod(0o755)
    extensions = home / ".local/share/ferron/extensions"
    installed = extensions / "installed"
    installed.mkdir(parents=True)
    for stage, release, theme in [
        ("install", 0, "Catppuccin Mocha"),
        ("upgrade", 1, "Catppuccin Latte"),
        ("restart", 1, "Catppuccin Latte"),
        ("reset", 0, "Catppuccin Mocha"),
        ("clean", 1, "Catppuccin Latte"),
        ("remove", None, "One Dark"),
    ]:
        expected = {}
        if stage in ("clean", "reset"):
            (extensions / "index.json").unlink()
        for name, versions in releases.items():
            dest = installed / name
            if stage in ("upgrade", "reset", "clean", "remove"):
                shutil.rmtree(dest)
            if release is not None:
                version, archive = versions[release]
                expected[name] = version
                if stage in ("install", "upgrade", "reset", "clean"):
                    with tarfile.open(archive) as package:
                        package.extractall(dest, filter="data")
                    manifest = tomllib.loads((dest / "extension.toml").read_text())
                    if manifest["id"] != name or manifest["version"] != version:
                        raise ValueError("Manifest mismatch")
        try:
            run_stage(home, stage, expected, theme)
        except Exception:
            print(stage, expected, "FAIL")
            print((home / stage / "log").read_text(errors="replace")[-800:])
            for path in home.rglob("Ferron.log"):
                print(path.read_text(errors="replace")[-2400:])
            for msg in messages(home / stage / "requests"):
                if msg.get("method") in (
                    "textDocument/didOpen",
                    "textDocument/completion",
                ):
                    print(msg["params"])
            raise
        print(stage, expected, theme, "div" if expected else "no HTML server", "PASS")


if __name__ == "__main__":
    run_desktop(main)
