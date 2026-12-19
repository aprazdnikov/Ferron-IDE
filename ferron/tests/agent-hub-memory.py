"""Use f5-desktop.sh with -v "$HUB_BIN:/opt/Hub test/agent-hub:ro"."""

import json
import os
import shutil
import subprocess
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo

home = Path("/tmp/demo")
project = home / "atlas"
hub = "/opt/Hub test/agent-hub"


def memory(tool, **arguments):
    messages = [
        dict(id=1, method="initialize", params=dict(
            protocolVersion="2025-06-18", capabilities={},
            clientInfo=dict(name="ferron", version="0.1.0"),
        )),
        dict(method="notifications/initialized"),
        dict(id=2, method="tools/call", params=dict(name=tool, arguments=arguments)),
    ]
    reply = subprocess.run(
        [hub, "--memory-mcp", "--project-dir", project, "--actor", "ferron"],
        input="".join(json.dumps(dict(jsonrpc="2.0", **msg)) + "\n" for msg in messages),
        text=True, capture_output=True, timeout=8, check=True,
    )
    result = json.loads(reply.stdout.splitlines()[-1])["result"]
    assert not result.get("isError"), result
    return json.loads(result["content"][0]["text"])


def capture(name):
    time.sleep(0.9)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", f"/screens/{name}.xwd")


def click(x, y, name):
    xdo("mousemove", str(x), str(y), "click", "1", "mousemove", "250", "570")
    capture(name)


def main():
    os.environ.update(HOME=str(home), SHELL="/bin/bash", LANG="C.UTF-8")
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    project.mkdir()
    source = project / "pricing.py"
    source.write_text("from decimal import Decimal\n\n\ndef total(lines, tax_rate):\n"
                      "    subtotal = sum(item.price * item.quantity for item in lines)\n"
                      "    return subtotal * (Decimal(1) + tax_rate)\n")
    for key, title, body, kind in [
        ("money", "Расчёт стоимости", "Денежные суммы храним в Decimal. Округление выполняется только при формировании счёта.", "decision"),
        ("orders", "Заказы и возвраты", "Проверять статус заказа перед повторной отправкой уведомлений.", "context"),
        ("tax", "Налоговые ставки", "Ставка передаётся параметром. Налог считается от суммы всех позиций заказа.", "artifact"),
    ]:
        memory("memory_write", key=key, title=title, body=body, kind=kind,
               sources=["pricing.py"], expected_revision=0)
    settings = dict(
        ui_language="ru-RU", theme="Ferron Studio Dark", disable_ai=False,
        base_keymap="JetBrains", auto_update=False, enable_language_server=False,
        session=dict(trust_all_worktrees=True),
        agent_hub=dict(enabled=True, binary=hub, auto_start=True,
                       notifications=True, memory_mode="read_write"),
    )
    (config / "settings.json").write_text(json.dumps(settings))
    bindings = {"ctrl-alt-j": "agent_hub::OpenMemory"}
    (config / "keymap.json").write_text(json.dumps([{"bindings": bindings}]))
    with subprocess.Popen(["target/debug/ferron", project, source]) as process:
        try:
            window = wait_for(
                lambda: xdo("search", "--onlyvisible", "--name", "pricing.py", check=False),
                "pricing.py", timeout=30,
            ).splitlines()[0].decode()
            xdo("windowfocus", window)
            time.sleep(1.2)
            xdo("key", "ctrl+alt+j")
            capture("trust-ru")
            click(410, 282, "check-ru")
            click(427, 259, "list-ru")
            click(436, 272, "entry-ru")
            click(540, 379, "edit-ru")
            click(650, 448, "preview-ru")
            assert memory("memory_get", key="money")["revision"] == 1
            click(882, 350, "saved-ru")
            saved = memory("memory_get", key="money")
            assert saved["revision"] == 2 and len(saved["sources"]) == 2, saved
            print("PASS confirmed revision 2 and preserved the original source")
            click(976, 105, "settings-ru")
        finally:
            process.terminate()


run_desktop(main)
