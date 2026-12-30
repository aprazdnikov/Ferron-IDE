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
    return any(bytes.fromhex("ffa879") in data[(1400 * y + 10) * 4 : (1400 * y + 30) * 4]
               for y in range(46, 66))


def warning_visible(*, error=False):
    data = screen.read_bytes()[-1400 * 960 * 4 :]
    for y in range(688, 706):
        for x in range(292, 308):
            offset = 4 * (y * 1400 + x)
            blue, green, red = data[offset:offset + 3]
            if error and red > green + 90 and red > blue + 90:
                return True
            if not error and red > 130 and red > green > blue + 60:
                return True
    return False


def first_error_row():
    # The incomplete-diagnostics banner can move the first result down one row.
    data = screen.read_bytes()[-1400 * 960 * 4:]
    for y in range(709, 755):
        for x in range(526, 545):
            offset = 4 * (y * 1400 + x)
            blue, green, red = data[offset:offset + 3]
            if red > green + 90 and abs(blue - green) < 10:
                return y + 4
    return None


def check_editor_inspection(expected, *, underline_only=False):
    if not os.getenv("FER_EDITOR_INSPECTIONS"):
        return
    data = screen.read_bytes()[-1400 * 960 * 4:]
    for name, left, top, width, height in [
        ("underline", 388, 244, 26, 3),
        ("scrollbar", 1351, 185, 11, 7),
    ]:
        if underline_only and name == "scrollbar":
            continue
        levels = set()
        for y in range(top, top + height):
            for x in range(left, left + width):
                offset = 4 * (y * 1400 + x)
                blue, green, red = data[offset:offset + 3]
                if red > green + 45 and red > blue + 40 and abs(green - blue) < 30:
                    levels.add("error")
                elif red > green + 15 and green > blue + 30:
                    levels.add("warning")
        assert levels == ({expected} if expected else set()), (name, expected, levels)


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
        if os.getenv("F04_GIT_STATE") in ("inspections", "comparison", "by-type") and request.get("method") in ("textDocument/didOpen", "textDocument/didChange"):
            document = request["params"]["textDocument"]
            if document["uri"].endswith("Main-example.py"):
                issues = (("B", 5), ("C", 6)) if (project / "fixed").exists() else (("A", 3), ("B", 5))
                rows = [dict(range=dict(start=dict(line=0, character=0), end=dict(line=0, character=end)),
                             severity=2 if os.getenv("F04_PROFILE") else 1, source="clippy", code="demo-" + name, message="same heading\nissue " + name + (" included from /opt/example/path.h" if os.getenv("F04_LSP_PATH") else ""))
                        for name, end in issues]
                if ".agent-hub-worktrees/" in document["uri"] and (project / "clear-copy").exists():
                    rows = []

                def send_issues(items, **fields):
                    packet = json.dumps(dict(jsonrpc="2.0", method="textDocument/publishDiagnostics",
                                             params=dict(uri=document["uri"], diagnostics=items, **fields))).encode()
                    sys.stdout.buffer.write(f"Content-Length: {len(packet)}\r\n\r\n".encode() + packet)
                    sys.stdout.buffer.flush()

                if os.getenv("F04_STALE_VERSION"):
                    if (project / "fixed").exists():
                        send_issues([], version=document["version"] - 1)
                        (project / "stale").touch()
                        time.sleep(5)
                    else:
                        unchanged = rows
                    send_issues(unchanged, version=document["version"])
                    if (project / "fixed").exists():
                        for _ in range(240):
                            if (project / "send-older").exists():
                                send_issues([], version=document["version"] - 1)
                                (project / "older-sent").touch()
                                break
                            time.sleep(0.05)
                else:
                    send_issues(rows)
                if os.getenv("F04_REFRESH") and not (project / "armed").exists():
                    import threading
                    (project / "armed").touch()

                    def publish(uri, original):
                        for _ in range(3600):
                            if (project / "signal").exists():
                                break
                            time.sleep(0.05)
                        else:
                            return
                        keep = 0 if os.getenv("F04_REFRESH") == "unrelated" else 1
                        changed = [original[keep], dict(original[1], code="demo-C", message="same heading\nissue C")]
                        payload = json.dumps(dict(jsonrpc="2.0", method="textDocument/publishDiagnostics",
                                                  params=dict(uri=uri, diagnostics=changed))).encode()
                        sys.stdout.buffer.write(f"Content-Length: {len(payload)}\r\n\r\n".encode() + payload)
                        sys.stdout.buffer.flush()
                        (project / "sent").write_bytes(payload)

                    threading.Thread(target=publish, args=(document["uri"], rows), daemon=True).start()
        if os.getenv("FER_SCAN_PAGES") and request.get("method") == "textDocument/didOpen":
            if request["params"]["textDocument"]["uri"].endswith("a199.rs"):
                with (project / "page-opens").open("a") as log:
                    log.write("x")
        if request.get("method") == "textDocument/didOpen" and request["params"][
            "textDocument"
        ]["uri"].endswith(("pricing.rs", "extra.rs") if os.getenv("FER_SCAN") else "pricing.rs"):
            if request["params"]["textDocument"]["uri"].endswith("extra.rs"):
                (project / "extra-opened").touch()
                if os.getenv("FER_SCAN_PAGES"):
                    late = json.dumps({
                        "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                        "params": {"uri": (project / "a199.rs").as_uri(), "diagnostics": [{
                            "range": {"start": {"line": 0, "character": 0},
                                      "end": {"line": 0, "character": 2}},
                            "severity": 1, "source": "storefront",
                            "code": "delayed", "message": "Late diagnostic"
                        }]},
                    })
                    print(f"Content-Length: {len(late)}\r\n\r\n{late}", end="", flush=True)
                    (project / "late-sent").touch()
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
                                } if severity == 1 or not os.getenv("FER_EDITOR_INSPECTIONS") else {
                                    "start": {"line": 4, "character": 0},
                                    "end": {"line": 4, "character": 3},
                                },
                                "severity": severity,
                                **({"source": "storefront",
                                    "code": "currency" if severity == 1 else "discount"}
                                   if os.getenv("FER_INSPECTIONS") else {}),
                                **({"source": "rustc", "code": "unused_variables"}
                                   if severity == 2 and (project / "catalog-ready").exists() else {}),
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
        if os.getenv("FER_SCAN") and request.get("method") == "textDocument/didChange":
            params = request["params"]
            if any("// USD" in change["text"] for change in params["contentChanges"]):
                (project / ("changed-" + params["textDocument"]["uri"].split("/")[-1])).touch()
            elif (project / ("changed-" + params["textDocument"]["uri"].split("/")[-1])).exists():
                (project / ("undo-" + params["textDocument"]["uri"].split("/")[-1])).touch()
        if "id" not in request:
            continue
        result = None
        if request["method"] == "initialize":
            result = {
                "capabilities": {
                    "workspaceSymbolProvider": True,
                    "textDocumentSync": 1,
                    "definitionProvider": True,
                    "codeActionProvider": {"codeActionKinds": ["source.fixAll", "quickfix"]} if os.getenv("FER_SCAN") else True,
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
                if os.getenv("FER_INSPECTIONS"):
                    result[0]["edit"]["changes"][request["params"]["textDocument"]["uri"]] = [{
                        "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 0}},
                        "newText": "    // USD\n",
                    }]
                if os.getenv("FER_SCAN") and "source.fixAll" in request["params"]["context"].get("only", []):
                    result[0]["kind"] = "source.fixAll"
                    uri = request["params"]["textDocument"]["uri"]
                    if os.getenv("FER_OLD_VERSION") and uri.endswith("pricing.rs"):
                        result[0]["edit"] = {"documentChanges": [{
                            "textDocument": {"uri": uri, "version": 9999},
                            "edits": result[0]["edit"]["changes"][uri],
                        }]}
                    (project / ("fix-" + request["params"]["textDocument"]["uri"].split("/")[-1])).touch()
            elif method == "formatting":
                result = []
        elif request["method"] == "workspace/symbol":
            result = []
            if request["params"]["query"] == "Cart" and os.getenv("FER_EVERYWHERE"):
                result = [{"name": "Cart", "kind": kind, "location": {
                    "uri": (project / name).as_uri(),
                    "range": {"start": {"line": 0, "character": 7},
                              "end": {"line": 0, "character": 11}},
                }} for kind, name in [(12, "main.rs"), (23, "cart.rs")]]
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
            bytes.fromhex("3b3533ff") * 40
            in screen.read_bytes()[-1400 * 960 * 4 :][(165 * 1400 + 460) * 4 : (165 * 1400 + 690) * 4]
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


def check_inspection_startup(home, project):
    with subprocess.Popen(
        ["target/debug/ferron", project, project / "pricing.rs"],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            wait_for(lambda: xdo("search", "--onlyvisible", "--name", "storefront",
                                 check=False), "restart with saved profile")
            time.sleep(2)
            capture("startup")
            check_editor_inspection("error", underline_only=True)
            print("FER-59 startup passed")
        finally:
            if process.poll() is None:
                process.terminate()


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
    if os.getenv("FER_EVERYWHERE"):
        user_settings = config / "settings.json"
        settings = json.loads(user_settings.read_text())
        settings.update(ui_language="ru-RU", theme=os.environ["FER_EVERYWHERE"])
        user_settings.write_text(json.dumps(settings))
        (project / "cart.rs").write_text("struct Cart {\n    total: u32,\n}\n")
    if os.getenv("FER_SCOPE"):
        rules = project / "node_modules/eslint/lib/rules"
        rules.mkdir(parents=True)
        (rules / "test-catalog-rule.js").write_text("throw Error('must not execute')")
    if os.getenv("FER_INSPECTIONS"):
        user_settings = config / "settings.json"
        settings = json.loads(user_settings.read_text())
        settings.update(ui_language="ru-RU", theme=os.environ["FER_INSPECTIONS"])
        user_settings.write_text(json.dumps(settings))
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
    if os.getenv("FER_SCAN"):
        (project / "extra.rs").write_text((project / "pricing.rs").read_text())
        if os.getenv("FER_SCAN_PAGES"):
            for index in range(200):
                (project / f"a{index:03}.rs").write_text("fn example() {}")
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
        ["target/debug/ferron", project, project / "pricing.rs" if os.getenv("FER_INSPECTIONS") else source],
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
            if os.getenv("FER_INSPECTIONS"):
                xdo("key", "alt+6")
                capture("problems")
                check_editor_inspection("warning")
                if os.getenv("FER_SCAN"):
                    assert not (project / "extra-opened").exists()
                    click(805, 642)
                    capture("scan")
                    for scope in (505, 420):
                        click(scope, 672)
                        click(612, 672)
                        capture(f"scope-{scope}")
                        assert not (project / "extra-opened").exists()
                    click(330, 672)
                    click(612, 672)
                    if os.getenv("FER_SCAN_PAGES"):
                        opens = project / "page-opens"
                        wait_for(opens.exists, "first batch")
                        capture("first-batch")
                    wait_for(lambda: (project / "extra-opened").exists(), "project scan")
                    capture("results")
                    if os.getenv("FER_SCAN_PAGES"):
                        wait_for((project / "late-sent").exists, "late first-batch event")
                        click(711, 672)
                        wait_for(lambda: opens.read_text() == "xx", "return to first batch")
                        capture("returned")
                        row = wait_for(first_error_row, "late diagnostic row")
                        xdo("mousemove", "680", str(row), "click", "--repeat", "2", "1")
                        wait_for(lambda: b"a199.rs" in xdo("getwindowname", window), "late result navigation")
                        print("FER-65 pages passed")
                        return
                    click(382, 725)
                    capture("category")
                    click(1280, 672)
                    capture("confirm")
                    assert not list(project.glob("fix-*.rs"))
                    click(1280, 672)
                    capture("preview")
                    if os.getenv("FER_OLD_VERSION"):
                        wait_for((project / "fix-pricing.rs").exists, "versioned action")
                        xdo("key", "Return")
                        time.sleep(1)
                        assert not list(project.glob("changed-*.rs"))
                        print("FER-64 invalid LSP version rejected PASS")
                        return
                    assert not list(project.glob("changed-*.rs"))
                    xdo("key", "Escape")
                    time.sleep(0.5)
                    assert not list(project.glob("changed-*.rs"))
                    click(1280, 672)
                    click(1280, 672)
                    capture("preview-reopened")
                    if os.getenv("FER_STALE"):
                        path = project / "pricing.rs"
                        external = path.read_text().replace("total", "costs")
                        path.write_text(external)
                        xdo("key", "Return")
                        time.sleep(1)
                        capture("rejected")
                        assert path.read_text() == external
                        assert not list(project.glob("changed-*.rs"))
                        print("FER-64 stale group rejected PASS")
                        return
                    click(299, 203)
                    capture("preview-selected")
                    click(299, 203)
                    xdo("key", "Return")
                    capture("fixed-all")
                    for name in ("extra.rs", "pricing.rs"):
                        wait_for(lambda name=name: (project / ("changed-" + name)).exists(), name)
                        assert "// USD" not in (project / name).read_text()
                    xdo("key", "ctrl+z")
                    capture("undo")
                    for name in ("extra.rs", "pricing.rs"):
                        wait_for(lambda name=name: (project / ("undo-" + name)).exists(), name)
                    print("FER-64 passed")
                    return
                click(700, 642)
                capture("inspections")
                if os.getenv("FER_RULES"):
                    click(790, 642)
                    if os.getenv("FER_SCOPE"):
                        click(355, 904)
                    click(1310, 675)
                    capture("catalog")
                    if os.getenv("FER_SCOPE"):
                        click(686, 711)
                        check_editor_inspection("error")
                        click(355, 904)
                        check_editor_inspection("warning")
                        click(355, 904)
                        check_editor_inspection("error")
                        click(600, 711)
                        check_editor_inspection("warning")
                        click(350, 775)
                        capture("detected")
                        click(365, 718)
                        xdo("type", "test-catalog-rule")
                        capture("eslint")
                        xdo("key", "ctrl+a", "BackSpace")
                        click(350, 775)
                    click(365, 718)
                    xdo("type", "unused_variables")
                    capture("catalog-search")
                    if os.getenv("FER_SCOPE"):
                        click(510, 741)
                        xdo("mousemove", "900", "610")
                        capture("example")
                    click(1145, 741)
                    capture("catalog-override")
                    click(365, 718)
                    xdo("key", "ctrl+a", "BackSpace")
                    click(350, 749)
                    capture("catalog-changed")
                    check_editor_inspection("warning")
                    process.terminate()
                    process.wait(timeout=10)
                    (project / "catalog-ready").touch()
                    check_inspection_startup(home, project)
                    print("FER-62 passed" if os.getenv("FER_SCOPE") else "FER-61 passed")
                    return
                if os.getenv("FER_MANAGER"):
                    click(790, 642)
                    capture("manager")
                    xdo("type", "discount")
                    capture("filtered")
                    click(350, 675)
                    xdo("type", "Team")
                    click(540, 675)
                    click(686, 711)
                    capture("team")
                    check_editor_inspection("error")
                    click(950, 675)
                    click(350, 748)
                    capture("default")
                    check_editor_inspection("warning")
                    click(350, 675)
                    xdo("type", "Imported")
                    click(830, 675)
                    capture("imported")
                    check_editor_inspection("error")
                    click(350, 675)
                    xdo("type", "Review")
                    click(645, 675)
                    capture("renamed")
                    click(745, 675)
                    check_editor_inspection("error")
                    click(745, 675)
                    capture("deleted")
                    check_editor_inspection("warning")
                    click(310, 772)
                    check_editor_inspection("error")
                    process.terminate()
                    process.wait(timeout=10)
                    check_inspection_startup(home, project)
                    return
                click(620, 672)
                click(305, 642)
                capture("strict")
                check_editor_inspection("error")
                assert warning_visible(error=True)
                if os.getenv("FER_EDITOR_INSPECTIONS") == "restart":
                    process.terminate()
                    process.wait(timeout=10)
                    check_inspection_startup(home, project)
                    return
                if os.getenv("FER_EDITOR_INSPECTIONS"):
                    xdo("mousemove", "403", "238")
                    time.sleep(0.7)
                    capture("strict-hover")
                click(700, 642)
                click(1335, 735)
                click(305, 642)
                capture("hidden-rule")
                check_editor_inspection(None)
                assert not warning_visible() and not warning_visible(error=True)
                click(700, 642)
                click(1320, 672)
                click(305, 642)
                capture("reset")
                check_editor_inspection("warning")
                assert warning_visible()
                if os.getenv("FER_EDITOR_INSPECTIONS"):
                    xdo("mousemove", "403", "238")
                    time.sleep(0.7)
                    capture("hover")
                click(1230, 670)
                capture("fix")
                assert "// USD" not in (project / "pricing.rs").read_text()
                xdo("key", "Return")
                time.sleep(0.6)
                xdo("key", "ctrl+s")
                capture("fixed")
                wait_for(lambda: "// USD" in (project / "pricing.rs").read_text(), "selected quick fix")
                print("FER-59 passed" if os.getenv("FER_EDITOR_INSPECTIONS") else "FER-58 passed")
                return
            if os.getenv("FER_EVERYWHERE"):
                def search(query, name):
                    xdo("key", "Shift_L", "Shift_L")
                    time.sleep(0.5)
                    if name == "class" and os.environ["FER_EVERYWHERE"].endswith("Light"):
                        xdo("type", "#Cart")
                        capture("symbols")
                        click(408, 133)
                    else:
                        xdo("type", query)
                    capture(name)
                    xdo("key", "Return")
                    time.sleep(0.6)

                search("@Cart", "class")
                wait_for(lambda: b"cart.rs" in xdo("getwindowname", window), "class filter")
                search("/pricing.rs", "file")
                wait_for(lambda: b"pricing.rs" in xdo("getwindowname", window), "file")
                search("?Cart", "history")
                capture("replay")
                xdo("key", "Return")
                wait_for(lambda: b"cart.rs" in xdo("getwindowname", window), "history replay")
                search(":buffer_font_size", "setting")
                capture("settings")
                wait_for(lambda: "Настройки" in xdo(
                    "search", "--onlyvisible", "--name", "Ferron IDE",
                    "getwindowname", "%@", check=False).decode(), "open setting")
                print("Search Everywhere PASS", os.environ["FER_EVERYWHERE"])
                return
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
            click(1210, 17)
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
            click(1240, 642)
            wait_for(lambda: not warning_visible(), "filter warnings")
            click(1240, 642)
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
            click(1352, 17)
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
