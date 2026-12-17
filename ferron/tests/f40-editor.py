"""Offline editor comparison with Java and Kotlin extensions mounted read-only."""

import json
import os
import re
import shutil
import struct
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


if os.getenv("FER_FALLBACK"):
    del SAMPLES["cart.rs"]
    SAMPLES["cart.go"] = ("Go", "gopls", "package cart\nfunc total(price int) int { return price * 2 }")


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
                if os.getenv("FER_USAGES"):
                    result["capabilities"]["documentHighlightProvider"] = True
                if os.getenv("FER_NAVIGATION"):
                    result["capabilities"].update(definitionProvider=True, implementationProvider=True,
                                                  referencesProvider=True)
                if os.getenv("FER_DIAGNOSTICS") or os.getenv("FER_REFACTOR"):
                    result["capabilities"]["codeActionProvider"] = True
                if os.getenv("FER_COMPLETIONS"):
                    result["capabilities"]["completionProvider"] = {"triggerCharacters": ["."]}
                if os.getenv("FER_FALLBACK"):
                    result["capabilities"]["referencesProvider"] = True
                if os.getenv("FER_SCOPES"):
                    result["capabilities"]["inlayHintProvider"] = True
            elif method == "textDocument/codeAction" and os.getenv("FER_REFACTOR"):
                uri = message["params"]["textDocument"]["uri"]
                result = [
                    {"title": title, "kind": kind, "edit": {"changes": {uri: [{
                        "range": {"start": {"line": 1, "character": 0},
                                  "end": {"line": 2, "character": 0}},
                        "newText": text
                    }]}}}
                    for title, kind, text in [
                        ("Quick fix", "quickfix", "    pass\n"),
                        ("Extract function", "refactor.extract", "    def twice():\n        return price * 2\n    return twice()\n"),
                        ("Extract variable", "refactor.extract.variable", "    cost = price * 2\n    return cost\n"),
                    ]
                ]
            elif method == "textDocument/codeAction" and os.getenv("FER_DIAGNOSTICS"):
                params = message["params"]
                uri = params["textDocument"]["uri"]
                result = []
                content = Path.home() / "change"
                if (params["range"]["start"] == {"line": 0, "character": 8}
                        and not params["context"].get("only")
                        and (not content.exists() or "prcie" in content.read_text())):
                    result = [{"title": "Заменить на price", "kind": "quickfix",
                               "edit": {"changes": {uri: [{
                                   "range": diagnostics[0]["range"], "newText": "price"
                               }]}}}]
                    (Path.home() / "fix-request").touch()
            elif method == "textDocument/completion":
                result = [
                    {"label": "calculate", "kind": 2, "sortText": "01",
                     "labelDetails": {"detail": "(price: int, count: int)", "description": "int"},
                     "documentation": "Возвращает стоимость всех товаров."},
                    {"label": "calculate_tax", "kind": 3, "sortText": "02",
                     "detail": "(price: int) -> float",
                     "documentation": {"kind": "markdown", "value": "**Налог**\n\nСумма налога для товара."}},
                    {"label": "category", "kind": 5, "sortText": "03", "detail": "str"},
                    {"label": "Cart", "kind": 7, "sortText": "04"},
                    {"label": "cart_id", "kind": 6, "sortText": "05", "detail": "int"},
                ]
                (Path.home() / "completion").touch()
            elif os.getenv("FER_USAGES") and method == "textDocument/documentHighlight":
                uri = message["params"]["textDocument"]["uri"]
                positions = [(0, 4, 3)] if uri.endswith("pricing.py") else [(0, 8, 2), (1, 8, 2), (5, 15, 1)]
                result = [{"kind": kind, "range": {
                    "start": {"line": row, "character": column},
                    "end": {"line": row, "character": column + 5},
                }} for row, column, kind in positions]
            elif os.getenv("FER_NAVIGATION") and method in (
                "textDocument/definition", "textDocument/implementation", "textDocument/references"
            ):
                params = message["params"]
                uri = params["textDocument"]["uri"]
                kind = method.split("/")[-1]
                (Path.home() / kind).write_text(json.dumps([Path(uri).name, params["position"]["line"]]))
                base = uri.rsplit("/", 1)[0]
                def location(name, row, column):
                    return {"uri": f"{base}/{name}", "range": {
                        "start": {"line": row, "character": column},
                        "end": {"line": row, "character": column + 5},
                    }}
                result = [location("pricing.py", 0, 4)]
                if kind == "implementation":
                    result.append(location("pricing.py", 4, 8))
                if kind == "references":
                    result = [location("Cart.py", 0, 8), location("Cart.py", 1, 8)]
                    if os.getenv("FER_USAGES") and params["position"]["line"] == 0:
                        result.extend([location("Cart.py", 5, 15), location("pricing.py", 0, 4)])
            elif method == "textDocument/references":
                params = message["params"]
                uri = params["textDocument"]["uri"]
                position = params["position"]
                (Path.home() / (Path(uri).name + ".refs")).write_text(json.dumps(position))
                result = [{"uri": uri, "range": {"start": position, "end": dict(
                    position, character=position["character"] + 5)}}]
                if Path(uri).name == "cart.go":
                    result = []
                if Path(uri).name == "Cart.py":
                    result.append({"uri": uri, "range": {
                        "start": {"line": 3, "character": 6},
                        "end": {"line": 3, "character": 11},
                    }})
            elif method == "textDocument/inlayHint":
                result = [
                    {"position": {"line": 2, "character": 13}, "label": ": int", "kind": 1},
                    {"position": {"line": 5, "character": 33}, "label": "price:", "kind": 2,
                     "paddingRight": True},
                ]
                if os.getenv("FER_HINTS"):
                    result.append({"position": {"line": 1, "character": 27},
                                   "label": " -> int", "kind": 1})
            send({"id": message["id"], "result": result})
        if method == "textDocument/didChange" and (os.getenv("FER_DIAGNOSTICS") or os.getenv("FER_REFACTOR")):
            (Path.home() / "change").write_text(message["params"]["contentChanges"][-1]["text"])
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
            diagnostics = [warning]
            if os.getenv("FER_DIAGNOSTICS"):
                diagnostics = [
                    {"message": message, "source": "Python", "code": f"E{index + 1:03}",
                     "severity": index + 1,
                     "range": {"start": {"line": index, "character": 8},
                               "end": {"line": index, "character": 13}}}
                    for index, message in enumerate([
                        "Имя «prcie» не определено", "Переменная не используется",
                        "Можно упростить выражение", "Уточните тип значения"
                    ])
                ]
            send(
                {
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": diagnostics},
                }
            )
            (Path.home() / Path(uri).name).touch()


def check_navigation(home, config, settings, themes, file):
    wait_for((home / file.name).exists, "Python LSP")
    original = file.read_bytes()

    def request(keys, kind, expected):
        marker = home / kind
        marker.unlink(missing_ok=True)
        xdo("key", keys)
        wait_for(marker.exists, keys)
        time.sleep(0.65)
        actual = json.loads(marker.read_text())
        assert actual == expected, (keys, actual, expected)
        print(keys, actual)

    if os.getenv("FER_USAGES"):
        for theme in themes["themes"]:
            settings["theme"] = theme["name"]
            (config / "settings.json").write_text(json.dumps(settings))
            time.sleep(1)
            row = 0 if theme["appearance"] == "dark" else 1
            xdo("key", "ctrl+Home", *["Down"] * row, "End", *["Left"] * 4)
            request("alt+73", "references", ["Cart.py", row])
            time.sleep(1)
            if Path("/screens").is_dir():
                shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/usages-{theme['appearance']}")
            if theme["appearance"] == "dark":
                xdo("key", "Down", "Down", "Return")
                target = ["Cart.py", 5]
            else:
                xdo("mousemove", "179", "647", "click", "1")
                time.sleep(0.4)
                xdo("mousemove", "366", "647", "click", "1")
                time.sleep(0.5)
                if Path("/screens").is_dir():
                    shutil.copyfile("/tmp/Xvfb_screen0", "/screens/writes")
                xdo("key", "Return")
                target = ["pricing.py", 0]
            time.sleep(0.7)
            request("ctrl+shift+i", "definition", target)
            xdo("key", "Escape")
        assert file.read_bytes() == original
        return

    for theme in themes["themes"]:
        settings["theme"] = theme["name"]
        (config / "settings.json").write_text(json.dumps(settings))
        time.sleep(1)
        xdo("key", "ctrl+Home", "End", "Left", "Left", "Left", "Left")
        for keys, kind in [("ctrl+shift+i", "definition"), ("ctrl+alt+b", "implementation"),
                           ("ctrl+alt+7", "references")]:
            request(keys, kind, ["Cart.py", 0])
            if Path("/screens").is_dir():
                shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{kind}-{theme['appearance']}")
            xdo("key", "Escape")
            time.sleep(0.3)
    xdo("key", "alt+Down")
    time.sleep(0.5)
    request("ctrl+shift+i", "definition", ["Cart.py", 4])
    xdo("key", "Escape", "alt+Down")
    time.sleep(0.5)
    request("ctrl+shift+i", "definition", ["Cart.py", 7])
    xdo("key", "Escape", "alt+Up")
    time.sleep(0.5)
    request("ctrl+b", "definition", ["Cart.py", 4])
    request("ctrl+alt+7", "references", ["pricing.py", 0])
    xdo("type", "price")
    time.sleep(0.5)
    xdo("key", "Return")
    time.sleep(0.5)
    request("ctrl+shift+i", "definition", ["Cart.py", 1])
    xdo("key", "Escape")
    assert file.read_bytes() == original


def check_diagnostics(home, config, settings, themes, file):
    wait_for((home / file.name).exists, "Python LSP")
    for theme in themes["themes"]:
        settings["theme"] = theme["name"]
        (config / "settings.json").write_text(json.dumps(settings))
        time.sleep(1)
        xdo("mousemove", "495", "129")
        time.sleep(1)
        if Path("/screens").is_dir():
            shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{theme['appearance']}")
        frame = Path("/tmp/Xvfb_screen0").read_bytes()
        header = struct.unpack_from(">25I", frame)
        start = header[0] + 12 * header[19]
        # The error and caret share a row. The outside edge must still show red.
        edge = start + (header[4] - 39) * 4
        colors = [struct.unpack_from("BBB", frame, edge + row * header[12])
                  for row in range(118, 124)]
        assert any(red > max(blue, green) + 35 for blue, green, red in colors), colors
        marker = home / "fix-request"
        marker.unlink(missing_ok=True)
        xdo("mousemove", "550", "214", "click", "1")
        wait_for(marker.exists, "request fix at diagnostic")
        time.sleep(0.7)
        if Path("/screens").is_dir():
            shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/menu-{theme['appearance']}")
        assert file.read_text().startswith("total = prcie * 2")
        changed = home / "change"
        changed.unlink(missing_ok=True)
        xdo("key", "Return")
        wait_for(lambda: changed.exists() and changed.read_text().startswith("total = price * 2"), "apply fix")
        original = file.read_text()
        xdo("key", "ctrl+s")
        wait_for(lambda: file.read_text().startswith("total = price * 2"), "save fix")
        assert file.read_text() == original.replace("prcie", "price")
        # A visible disk write can precede completion of the editor's save task.
        time.sleep(0.6)
        xdo("key", "ctrl+z")
        wait_for(lambda: changed.read_text() == original, "undo fix")
        time.sleep(0.3)
        xdo("key", "ctrl+s")
        wait_for(lambda: file.read_text() == original, "save original")
        xdo("key", "ctrl+Home")
        xdo("mousemove", "800", "580")


def check_completions(home, config, settings, themes, file):
    wait_for((home / file.name).exists, "Python LSP")
    for theme in themes["themes"]:
        settings["theme"] = theme["name"]
        (config / "settings.json").write_text(json.dumps(settings))
        time.sleep(1)
        marker = home / "completion"
        marker.unlink(missing_ok=True)
        xdo("key", "ctrl+a")
        xdo("type", "cart.")
        wait_for(marker.exists, "completion request")
        time.sleep(0.5)
        xdo("key", "Down", "Down")
        for stage in ("first", "next"):
            time.sleep(0.7)
            if Path("/screens").is_dir():
                shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{stage}-{theme['appearance']}")
            if stage == "first":
                xdo("key", "Down")
        xdo("key", "Return", "ctrl+s")
        wait_for(lambda: file.read_text().strip() == "cart.calculate_tax", "completion insertion")


def check_scopes(home, config, settings, themes, file):
    wait_for((home / file.name).exists, "Python LSP")
    original = file.read_bytes()
    for theme in themes["themes"]:
        settings["theme"] = theme["name"]
        (config / "settings.json").write_text(json.dumps(settings))
        time.sleep(1)
        style = theme["style"]
        hints = style["hint.background"]

        def capture(stage):
            time.sleep(0.7)
            frame = Path("/tmp/Xvfb_screen0").read_bytes()
            if Path("/screens").is_dir():
                (Path("/screens") / (stage + "-" + theme["appearance"])).write_bytes(frame)
            header = struct.unpack_from(">25I", frame)
            start, stride = header[0] + 12 * header[19], header[12]
            return b"".join(frame[start + row * stride + 400 * 4:start + row * stride + 970 * 4]
                            for row in range(118, 320))

        def pixels(area, color):
            return area.count(bytes.fromhex(color[1:])[::-1])

        xdo("key", "ctrl+Home", "Down", "Down", "Down", "Down", "Down", "End")
        scope = capture("scope")
        assert pixels(scope, style["editor.indent_guide_active"]) >= 30, "active guide"
        assert pixels(scope, hints) > 500, "inline hints"
        if os.getenv("FER_HINTS"):
            options = settings["languages"]["Python"].setdefault("inlay_hints", {})
            options["show_return_type_hints"] = False
            (config / "settings.json").write_text(json.dumps(settings))
            without_returns = pixels(capture("without-returns"), hints)
            totals = []
            for key in ("show_return_type_hints", "show_type_hints", "show_parameter_hints"):
                options.update(show_type_hints=False, show_parameter_hints=False,
                               show_return_type_hints=False)
                options[key] = True
                (config / "settings.json").write_text(json.dumps(settings))
                count = pixels(capture(key), hints)
                assert count > 100, (key, count)
                totals.append(count)
            assert sum(totals) == pixels(scope, hints), (totals, pixels(scope, hints))
            assert without_returns == sum(totals[1:]), (without_returns, totals)
            options.clear()
            (config / "settings.json").write_text(json.dumps(settings))
            assert pixels(capture("restored"), hints) == sum(totals)
            assert file.read_bytes() == original
            continue
        xdo("key", "Menu")
        time.sleep(0.4)
        xdo("key", *["Down"] * 8, "Right")
        capture("menu")
        xdo("key", "Escape", "Escape")
        time.sleep(0.3)
        xdo("key", "ctrl+Home", "ctrl+shift+9")
        folded = capture("folded")
        assert pixels(folded, hints) == 0, "fold all"
        xdo("key", "ctrl+shift+0")
        expanded = capture("expanded")
        assert pixels(expanded, hints) > 500, "unfold all"
        xdo("key", "Next", "Next")
        sticky = capture("sticky")
        assert pixels(sticky, hints) == 0, "scroll past hints"
        assert pixels(sticky, style["syntax"]["keyword"]["color"]) > 5, "sticky headers"
        assert file.read_bytes() == original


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
    if os.getenv("FER_FALLBACK") or os.getenv("FER_REFACTOR"):
        settings["ui_language"] = "ru-RU"
    for name, (language, adapter, code) in SAMPLES.items():
        if name == "Cart.py" and os.getenv("FER_FALLBACK"):
            code += "\n\nprint(total(2))"
        (project / name).write_text(code + "\n")
        settings["languages"][language] = {"language_servers": [adapter]}
        settings["lsp"][adapter] = {"binary": {"path": str(wrapper)}}
    if os.getenv("FER_NAVIGATION"):
        settings["ui_language"] = "ru-RU"
        (project / "Cart.py").write_text(
            "gross = total(2)\nprice = total(3)\n\nclass Cart:\n"
            "    def checkout(self):\n        return total(4)\n\n"
            "    def subtotal(self):\n        return total(1)\n"
        )
        (project / "pricing.py").write_text(
            "def total(count):\n    return count * 100\n\nclass PriceList:\n"
            "    def total(self, count):\n        return count * 120\n"
        )
    if os.getenv("FER_DIAGNOSTICS"):
        settings["format_on_save"] = "off"
        settings["ui_language"] = "ru-RU"
        (project / "Cart.py").write_text(
            "total = prcie * 2\ncount = items.size\nprice = value + 0\nstate = ready\n"
            + "# cart\n" * 100
        )
    if os.getenv("FER_SCOPES"):
        settings["ui_language"] = "ru-RU"
        (project / "Cart.py").write_text(
            "class Checkout:\n"
            "    def total(self, orders):\n"
            "        total = 0\n"
            "        for order in orders:\n"
            "            if order.ready:\n"
            "                total += convert(order.price)\n"
            + "".join(f"        # Check order {i}\n" for i in range(60))
            + "        return total\n"
        )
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
            if os.getenv("FER_REFACTOR"):
                wait_for((home / "Cart.py").exists, "Python LSP")
                changed = home / "change"
                for theme in themes["themes"]:
                    settings["theme"] = theme["name"]
                    (config / "settings.json").write_text(json.dumps(settings))
                    time.sleep(1)
                    for key, expected in [("ctrl+alt+shift+t", None), ("ctrl+alt+m", "def twice"), ("ctrl+alt+v", "cost =")]:
                        xdo("key", "ctrl+End", "Up", "End", *["shift+Left"] * 9)
                        time.sleep(0.7)
                        changed.unlink(missing_ok=True)
                        xdo("key", key)
                        time.sleep(0.7)
                        if Path("/screens").is_dir():
                            shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{key}-{theme['appearance']}")
                        assert not changed.exists()
                        if expected is None:
                            xdo("key", "Escape")
                            continue
                        xdo("key", "Return")
                        time.sleep(0.7)
                        assert not changed.exists()
                        if Path("/screens").is_dir():
                            shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/review-{key}-{theme['appearance']}")
                        xdo("key", "Return")
                        wait_for(lambda: changed.exists() and expected in changed.read_text(), key)
                        xdo("key", "ctrl+z")
                        wait_for(lambda: changed.read_text() == (project / "Cart.py").read_text(), "undo")
                        print(theme["appearance"], key, expected)
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            if os.getenv("FER_NAVIGATION"):
                check_navigation(home, config, settings, themes, project / "Cart.py")
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            if os.getenv("FER_DIAGNOSTICS"):
                check_diagnostics(home, config, settings, themes, project / "Cart.py")
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            if os.getenv("FER_COMPLETIONS"):
                check_completions(home, config, settings, themes, project / "Cart.py")
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            if os.getenv("FER_SCOPES"):
                check_scopes(home, config, settings, themes, project / "Cart.py")
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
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
                if os.getenv("FER_FALLBACK"):
                    record = home / (name + ".refs")
                    assert not record.exists(), f"eager references for {name}"
                    lines = SAMPLES[name][2].splitlines()
                    row = next(i for i, line in enumerate(lines) if "total" in line)
                    x, y = {"Cart.java": (460, 174), "cart.go": (430, 152)}.get(name, (430, 130))
                    xdo("mousemove", str(x), str(y))
                    wait_for(record.exists, f"hover {name}")
                    assert json.loads(record.read_text()) == {
                        "line": row, "character": lines[row].index("total")
                    }, name
                    time.sleep(0.5)
                frame = Path("/tmp/Xvfb_screen0").read_bytes()
                if os.getenv("FER_FALLBACK"):
                    if name == "Cart.py":
                        record.unlink()
                        xdo("click", "1")
                        wait_for(record.exists, "find usages by click")
                    xdo("mousemove", "900", "380")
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
elif any(os.getenv(key) for key in ("FER_SCOPES", "FER_FALLBACK", "FER_COMPLETIONS", "FER_DIAGNOSTICS", "FER_NAVIGATION", "FER_REFACTOR")):
    run_desktop(lambda: check(True))
else:
    run_desktop(lambda: (check(False), check(True)))
