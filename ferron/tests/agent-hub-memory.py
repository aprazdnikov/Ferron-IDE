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


def memory(tool, root=project, **arguments):
    messages = [
        dict(id=1, method="initialize", params=dict(
            protocolVersion="2025-06-18", capabilities={},
            clientInfo=dict(name="ferron", version="0.1.0"),
        )),
        dict(method="notifications/initialized"),
        dict(id=2, method="tools/call", params=dict(name=tool, arguments=arguments)),
    ]
    reply = subprocess.run(
        [hub, "--memory-mcp", "--project-dir", root, "--actor", "ferron"],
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


def swap_during_launch(write, launches):
    other = home / "other"
    other.mkdir()
    memory("memory_write", root=other, key="money", title="B", body="Unrelated",
           kind="decision", sources=["other.py"], expected_revision=0)
    original = memory("memory_get", key="money")
    neighbor = memory("memory_get", root=other, key="money")
    assert original["revision"] == neighbor["revision"] == 1
    if write:
        click(436, 272, "entry")
        click(540, 379, "edit")
        xdo("mousemove", "440", "288", "click", "1")
        xdo("key", "ctrl+a")
        xdo("type", "OriginalDraft")
        click(650, 448, "preview")
    barrier = Path("/tmp/hold")
    barrier.touch()
    x, y = (882, 350) if write else (436, 272)
    xdo("mousemove", str(x), str(y), "click", "1")
    wait_for(Path("/tmp/blocked").exists, "MCP started before opening the store")
    project.rename(home / "before")
    project.symlink_to(other, target_is_directory=True)
    barrier.unlink()
    capture("blocked")
    assert not Path("/tmp/unpinned").exists()
    project.unlink()
    (home / "before").rename(project)
    assert memory("memory_get", root=other, key="money") == neighbor
    assert memory("memory_get", key="money") == original
    requests = Path("/tmp/requests")
    if requests.exists():
        assert "tools/call" not in requests.read_text()
    before = launches.read_text()
    click(436, 272, "after-restore")
    assert launches.read_text() == before
    if write:
        click(427, 259, "renewed-consent")
        click(650, 448, "review-again")
        click(882, 350, "save-original")
        saved = memory("memory_get", key="money")
        assert saved["revision"] == 2 and saved["body"] == "OriginalDraft", saved
        assert memory("memory_get", root=other, key="money") == neighbor
    print("PASS directory change during MCP launch revoked consent and preserved both projects")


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
    scenario = os.environ.get("G01_CASE", "save")
    os.environ["FERRON_FAKE_SECRET"] = "test-only"
    identity = project.stat()
    Path("/tmp/expected").write_text(f"{identity.st_dev}:{identity.st_ino}")
    if scenario == "legacy":
        Path("/tmp/legacy").touch()
    launcher = home / "hub"
    launcher.write_text("""#!/bin/sh
if test -n "$FERRON_FAKE_SECRET"; then touch /tmp/leak; fi
echo "$1" >> /tmp/launches
if test -e /tmp/legacy && test "$1" = "--capabilities-json"; then
    echo '{"app_version":"1.6.0","features":["memory_mcp","memory_read_only"]}'
    exit 0
fi
if test "$1" = "--memory-mcp"; then
    case " $* " in
        *" --project-identity $(cat /tmp/expected) "*) ;;
        *) touch /tmp/unpinned; exit 1 ;;
    esac
fi
if test -e /tmp/delay && test "$1" = "--help"; then sleep 2; fi
if test -e /tmp/hold && test "$1" = "--memory-mcp"; then
    touch /tmp/blocked
    while test -e /tmp/hold; do sleep .02; done
    tee /tmp/requests | "/opt/Hub test/agent-hub" "$@"
    exit $?
fi
if test -e /tmp/compare && test "$1" = "--memory-mcp"; then
    rm /tmp/compare
    sleep 1
fi
exec "/opt/Hub test/agent-hub" "$@"
""")
    launcher.chmod(0o700)
    settings["agent_hub"]["binary"] = str(launcher)
    if scenario in ("revoke", "control"):
        Path("/tmp/delay").touch()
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
            launches = Path("/tmp/launches")
            if scenario in ("revoke", "control"):
                xdo("mousemove", "410", "282", "click", "1")
                wait_for(launches.exists, "delayed help")
                if scenario == "control":
                    wait_for(lambda: "--capabilities-json" in launches.read_text(), "successful delayed help")
                    assert launches.read_text().splitlines() == ["--help", "--version", "--capabilities-json"]
                    print("PASS delayed successful help without revocation")
                    return
                settings["disable_ai"] = True
                (config / "settings.json").write_text(json.dumps(settings))
                time.sleep(2.5)
                assert launches.read_text().splitlines() == ["--help"]
                print("PASS no probe after revocation")
                return
            click(410, 282, "check-ru")
            click(427, 259, "list-ru")
            if scenario == "legacy":
                assert launches.read_text().splitlines() == ["--help", "--version", "--capabilities-json"]
                print("PASS unpinned MCP unavailable on older Hub")
                return
            assert "--memory-mcp" in launches.read_text()
            if scenario in ("swap-read", "swap-write"):
                swap_during_launch(scenario == "swap-write", launches)
                return
            if scenario == "swap":
                before = launches.read_text()
                other = home / "other"
                other.mkdir()
                project.rename(home / "before")
                project.symlink_to(other, target_is_directory=True)
                click(436, 272, "after-swap")
                assert launches.read_text() == before and not list(other.iterdir())
                print("PASS no request after directory swap")
                return
            if scenario in ("key", "late"):
                def fill(x, y, value):
                    xdo("mousemove", str(x), str(y), "click", "1")
                    xdo("key", "ctrl+a")
                    xdo("type", value)
                    time.sleep(0.3)
                click(394, 456, "new")
                fill(430, 232, "money")
                fill(745, 232, "AFirst")
                fill(415, 292, "OwnDraft")
                click(477, 451, "preview")
                click(704, 352, "conflict")
                if scenario == "late":
                    click(703, 352, "back-to-editing")
                    delay = Path("/tmp/compare")
                    delay.touch()
                    xdo("mousemove", "470", "451", "click", "1")
                    wait_for(lambda: not delay.exists(), "comparison started")
                    fill(440, 232, "orders")
                    time.sleep(1.1)
                    click(470, 514, "stale-comparison")
                    fill(440, 232, "fresh")
                    click(477, 451, "fresh-preview")
                    click(704, 352, "fresh-saved")
                    assert memory("memory_get", key="fresh")["body"] == "OwnDraft"
                    for key in ["orders", "money"]:
                        assert memory("memory_get", key=key)["revision"] == 1
                    print("PASS stale comparison discarded without losing input")
                    return
                click(470, 352, "compare")
                click(470, 514, "accept-base")
                fill(440, 232, "orders")
                click(658, 448, "attempt-change")
                click(875, 350, "result")
                assert memory("memory_get", key="orders")["revision"] == 1
                saved = memory("memory_get", key="money")
                assert saved["revision"] == 2 and saved["body"] == "OwnDraft", saved
                print("PASS comparison locked the original key and preserved the draft")
                return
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
            assert not Path("/tmp/leak").exists()


if __name__ == "__main__":
    run_desktop(main)
