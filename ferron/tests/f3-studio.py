"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f3-studio.py."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo

screen = Path("/tmp/Xvfb_screen0")


def capture(name):
    time.sleep(0.65)
    if Path("/screens").is_dir():
        shutil.copyfile(screen, "/screens/" + name)


def project_visible():
    data = screen.read_bytes()[-1400 * 960 * 4 :]
    offset = 4 * (500 * 1400 + 130)
    return data[offset : offset + 3] == bytes.fromhex("302d2b")


def warning_visible():
    data = screen.read_bytes()[-1400 * 960 * 4 :]
    return bytes.fromhex("29e6ff") in data[700 * 1400 * 4 : 890 * 1400 * 4]


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.45)


def symbols(project):
    stream = sys.stdin.buffer
    while header := stream.readline():
        headers = {}
        while header.strip():
            key, value = header.decode().split(":", 1)
            headers[key.lower()] = value.strip()
            header = stream.readline()
        request = json.loads(stream.read(int(headers["content-length"])))
        if request.get("method") == "textDocument/didOpen" and request["params"][
            "textDocument"
        ]["uri"].endswith("pricing.rs"):
            body = json.dumps(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": request["params"]["textDocument"]["uri"],
                        "diagnostics": [
                            {
                                "range": {
                                    "start": {"line": 1, "character": 0},
                                    "end": {"line": 1, "character": 3},
                                },
                                "severity": severity,
                                "message": message,
                            }
                            for severity, message in [
                                (1, "Missing currency"),
                                (2, "Unused discount"),
                            ]
                        ],
                    },
                }
            )
            print(f"Content-Length: {len(body)}\r\n\r\n{body}", end="", flush=True)
        if "id" not in request:
            continue
        result = None
        if request["method"] == "initialize":
            result = {
                "capabilities": {
                    "workspaceSymbolProvider": True,
                    "textDocumentSync": 1,
                    "definitionProvider": True,
                    "codeActionProvider": True,
                    "renameProvider": {"prepareProvider": True},
                    "documentFormattingProvider": True,
                }
            }
        elif request["method"].startswith("textDocument/"):
            method = request["method"].split("/")[1]
            if method in ("definition", "codeAction", "prepareRename", "formatting"):
                (project / method).touch()
            if method == "prepareRename":
                result = {
                    "start": {"line": 0, "character": 7},
                    "end": {"line": 0, "character": 12},
                }
            elif method == "codeAction":
                result = [
                    {
                        "title": "Choose currency",
                        "kind": "quickfix",
                        "edit": {"changes": {}},
                    }
                ]
            elif method == "formatting":
                result = []
        elif request["method"] == "workspace/symbol":
            result = []
            if request["params"]["query"] == "empty_cart":
                (project / "requested").touch()
                result = [
                    {
                        "name": "empty_cart",
                        "kind": 12,
                        "location": {
                            "uri": (project / "pricing.rs").as_uri(),
                            "range": {
                                "start": {"line": 9, "character": 7},
                                "end": {"line": 9, "character": 17},
                            },
                        },
                    }
                ]
        body = json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result})
        print(f"Content-Length: {len(body)}\r\n\r\n{body}", end="", flush=True)


def set_layout(layout):
    subprocess.run(["setxkbmap", "-layout", layout], check=True)
    time.sleep(0.5)


def check_shortcuts(project):
    xdo("key", "ctrl+Home", *(["Right"] * 8))
    time.sleep(0.6)
    # Xvfb can resolve the F6 keysym to a different key. 72 is the physical F6 key.
    for shortcut, method in [
        ("shift+72", "prepareRename"),
        ("ctrl+b", "definition"),
        ("ctrl+alt+l", "formatting"),
    ]:
        marker = project / method
        marker.unlink(missing_ok=True)
        xdo("key", shortcut)
        wait_for(marker.exists, shortcut)
        capture(method)
        xdo("key", "Escape")
        time.sleep(0.3)
    xdo("key", "alt+Return")
    capture("codeAction")
    # Zed requests code actions before the menu opens. Check the selected menu row.
    wait_for(
        lambda: (
            bytes.fromhex("744930")
            in screen.read_bytes()[-1400 * 960 * 4 :][140 * 1400 * 4 : 170 * 1400 * 4]
        ),
        "code action popup",
    )
    xdo("key", "Escape")
    time.sleep(0.3)
    set_layout("ru")
    xdo("key", "ctrl+shift+57")
    capture("ru-finder")
    set_layout("us")
    xdo("type", "main.rs")
    capture("finder")
    xdo("key", "Return")
    time.sleep(0.5)
    xdo("key", "ctrl+Home")
    xdo("type", "// keyboard")
    xdo("key", "ctrl+s")
    source = project / "main.rs"
    wait_for(lambda: source.read_text().startswith("// keyboard"), "file finder")
    set_layout("ru")
    # Send the physical I and Ctrl+S keys with the Cyrillic keymap active.
    xdo("key", "31", "ctrl+39")
    capture("russian")
    wait_for(
        lambda: source.read_text().startswith("// keyboardш"), "Russian layout save"
    )
    set_layout("us")


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "format_on_save": "off",
                "formatter": "language_server",
                "project_panel": {"dock": "left"},
                "theme": "Ferron Studio Dark",
                "tabs": {
                    "file_icons": True,
                    "git_status": True,
                    "show_close_button": "always",
                },
                "lsp": {
                    "rust-analyzer": {
                        "binary": {
                            "path": sys.executable,
                            "arguments": [
                                str(Path(__file__).resolve()),
                                "symbols",
                                str(project),
                            ],
                        }
                    }
                },
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    keymap = config / "keymap.json"
    bindings = json.dumps(
        [{"context": "Editor", "bindings": {"ctrl-9": "ferron::SearchEverywhere"}}]
    )
    keymap.write_text(bindings)
    source = project / "main.rs"
    source.write_text("""mod pricing;

fn main() {
    let prices = [125, 320, 81];
    println!("Total: {}", pricing::total(&prices));
}
""")
    (project / "pricing.rs").write_text("""pub fn total(prices: &[u32]) -> u32 {
    prices.iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_cart() {
        assert_eq!(total(&[]), 0);
    }
}
""")
    (project / "check.py").write_text("""import os
import time
from pathlib import Path

if Path("checked").exists():
    Path("running").write_text(str(os.getpid()))
    time.sleep(60)
print("Cart total = 526")
Path("checked").touch()
""")
    (project / ".zed").mkdir()
    (project / ".zed/tasks.json").write_text(
        json.dumps(
            [
                {
                    "label": "Check prices",
                    "command": "python3 check.py",
                }
            ]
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
            time.sleep(1)
            capture("editor")
            wait_for(project_visible, "project panel")
            click(20, 54)
            capture("hidden")
            wait_for(lambda: not project_visible(), "hidden project panel")
            click(20, 54)
            xdo("key", "Shift_L", "Shift_L")
            capture("search")
            xdo("type", "/pricing.rs")
            capture("found")
            xdo("key", "Return")
            capture("opened")
            wait_for(
                lambda: b"pricing.rs" in xdo("getwindowname", window), "file scope"
            )
            (project / "requested").unlink(missing_ok=True)
            xdo("key", "ctrl+18")
            time.sleep(0.4)
            xdo("type", "#empty_cart")
            wait_for(lambda: (project / "requested").exists(), "symbol request")
            capture("symbol")
            xdo("key", "Return")
            time.sleep(0.5)
            xdo("key", "Shift_L", "Shift_L")
            time.sleep(0.35)
            xdo("key", "Escape")
            time.sleep(0.4)
            xdo("type", "test_")
            xdo("key", "ctrl+s")
            capture("edited")
            wait_for(
                lambda: "fn test_empty_cart" in (project / "pricing.rs").read_text(),
                "symbol location and focus",
            )
            check_shortcuts(project)
            click(1220, 17)
            capture("run")
            xdo("type", "Check prices")
            time.sleep(0.5)
            xdo("key", "Return")
            capture("task")
            wait_for(lambda: (project / "checked").exists(), "run toolbar")
            click(340, 646)
            wait_for(lambda: (project / "running").exists(), "rerun task")
            pid = int((project / "running").read_text())
            capture("running")
            click(336, 646)
            wait_for(lambda: not Path(f"/proc/{pid}").exists(), "stop task")
            click(1330, 646)
            capture("history")
            click(1330, 646)
            xdo("key", "alt+6")
            capture("problems")
            wait_for(warning_visible, "diagnostic warning in Problems")
            click(454, 646)
            wait_for(lambda: not warning_visible(), "filter warnings")
            click(454, 646)
            wait_for(warning_visible, "show warnings")
            xdo("key", "alt+4")
            capture("return-run")
            wait_for(lambda: not warning_visible(), "return to Run")
            xdo("windowsize", window, "800", "500")
            capture("compact")
            xdo("windowsize", window, "1400", "960")
            time.sleep(0.6)
            click(500, 180)
            click(20, 54)
            wait_for(lambda: not project_visible(), "hide before restart")
            click(1356, 17)
            xdo("type", ">zed: quit")
            capture("action")
            xdo("key", "Return")
            if process.wait(timeout=6):
                raise RuntimeError("Ferron exit failed")
        finally:
            if process.poll() is None:
                process.terminate()

    with subprocess.Popen(
        ["target/debug/ferron", project],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", "storefront", check=False
                    ),
                    "restored workspace",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            time.sleep(1)
            capture("restored")
            assert keymap.read_text() == bindings
            wait_for(
                lambda: b"main.rs" in xdo("getwindowname", window),
                "active file restored",
            )
            xdo("key", "alt+Right")
            wait_for(
                lambda: b"pricing.rs" in xdo("getwindowname", window),
                "second tab restored",
            )
            xdo("key", "alt+Left")
            if project_visible():
                raise RuntimeError("Project dock reopened after restart")
            click(20, 54)
            wait_for(project_visible, "project restored")
            click(500, 180)
            quit_ferron()
            if process.wait(timeout=6):
                raise RuntimeError("Ferron exit failed")
            print(
                "Studio panels, file and symbol search, focus, task, action and restart PASS"
            )
        finally:
            if process.poll() is None:
                process.terminate()


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "symbols":
        symbols(Path(sys.argv[2]))
    else:
        run_desktop(main)
