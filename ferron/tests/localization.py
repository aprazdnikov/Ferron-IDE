"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/localization.py."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.7)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def title(text):
    return (
        text
        in xdo(
            "search",
            "--onlyvisible",
            "--name",
            "Ferron IDE",
            "getwindowname",
            "%@",
            check=False,
        ).decode()
    )


def problems_active():
    data = Path("/tmp/Xvfb_screen0").read_bytes()[-1400 * 960 * 4 :]
    # Active Problems icon in Ferron Studio Dark on the left tool window bar.
    scale = float(os.getenv("GPUI_X11_SCALE_FACTOR", "1"))
    return any(
        bytes.fromhex("ffa879")
        in data[(1400 * y + round(12 * scale)) * 4 : (1400 * y + round(29 * scale)) * 4]
        for y in range(960 - round(60 * scale), 960 - round(40 * scale))
    )


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "studio Тест проекта"
    project.mkdir()
    other = project / "second.txt"
    other.write_text("unchanged")
    directory = project / ("Длинное имя проекта " * 4).strip() / "Исходные файлы"
    directory.mkdir(parents=True)
    source = directory / "Run файл.txt"
    source.write_text("Database")
    settings = home / ".config/ferron/settings.json"
    settings.parent.mkdir(parents=True)

    keymap = settings.with_name("keymap.json")
    bindings = json.dumps(
        [{"context": "Editor", "bindings": {"ctrl-9": "workspace::Save"}}]
    )
    keymap.write_text(bindings)

    def language(locale):
        settings.write_text(
            json.dumps(
                {
                    "ui_language": locale,
                    "base_keymap": "JetBrains",
                    "theme": "Ferron Studio Dark",
                    "ensure_final_newline_on_save": False,
                    "autosave": "off",
                    "session": {"trust_all_worktrees": True},
                }
            )
        )
        time.sleep(1)

    language("ru-RU")
    with subprocess.Popen(
        ["target/debug/ferron", project, other, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", "studio", check=False
                    ),
                    "workspace",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowsize", window, "1400", "960", "windowfocus", window)
            time.sleep(1)

            def active_file():
                return xdo("getwindowname", window).decode()

            wait_for(lambda: ".txt" in active_file(), "document title")
            if other.name in active_file():
                xdo("key", "ctrl+Page_Up")
            wait_for(lambda: source.name in active_file(), "initial tab")
            xdo("key", "ctrl+End")
            xdo("type", "a")
            xdo("key", "ctrl+shift+a")
            time.sleep(0.4)
            xdo("type", "problems")
            capture("palette")
            xdo("key", "Return")
            capture("problems")
            wait_for(problems_active, "English command in Russian palette")
            xdo("key", "alt+4")
            capture("run")
            wait_for(lambda: not problems_active(), "switch to Run")
            xdo("key", "Escape", "ctrl+Home", "Right", "Right")
            capture("cursor")
            scale = float(os.getenv("GPUI_X11_SCALE_FACTOR", "1"))
            xdo(
                "mousemove",
                str(round(20 * scale)),
                str(round(17 * scale)),
                "click",
                "1",
            )
            capture("menu")
            xdo("key", "Escape")
            time.sleep(0.3)
            xdo("key", "ctrl+comma")
            capture("settings")

            wait_for(lambda: title("Настройки"), "Russian settings")
            language("en-US")
            wait_for(lambda: title("Settings"), "English settings")
            language("ru-RU")
            wait_for(lambda: title("Настройки"), "live language change")
            capture("restored")
            settings_window = (
                xdo("search", "--onlyvisible", "--name", "Ferron IDE")
                .splitlines()[-1]
                .decode()
            )
            xdo("windowfocus", settings_window)
            if os.environ.get("GPUI_X11_SCALE_FACTOR", "1") == "1":
                xdo("mousemove", "314", "232", "click", "1")
                capture("appearance")
            xdo("key", "Escape")
            time.sleep(0.5)
            xdo("windowfocus", window)
            xdo("type", "z")
            xdo("key", "ctrl+18")
            capture("position")
            wait_for(
                lambda: source.read_text() == "Daztabasea", "active tab and cursor"
            )
            assert other.read_text() == "unchanged"
            assert keymap.read_text() == bindings
            xdo("key", "ctrl+z")
            xdo("key", "ctrl+End", "ctrl+z", "ctrl+s")
            time.sleep(0.4)
            capture("undo")
            assert source.read_text() == "Database", source.read_text()
            xdo("key", "ctrl+shift+z", "ctrl+s")
            wait_for(lambda: source.read_text() == "Databasea", "undo history")
            language("en-US")
            xdo("type", "x")
            xdo("key", "ctrl+70")
            capture("unsaved-en")
            xdo("key", "Escape")
            time.sleep(0.5)
            language("ru-RU")
            subprocess.run(["setxkbmap", "-layout", "ru"], check=True)
            time.sleep(0.4)
            xdo("key", "ctrl+70")
            capture("unsaved")
            assert source.read_text() == "Databasea"
            xdo("key", "Escape")
            time.sleep(0.4)
            xdo("key", "ctrl+39")
            capture("saved-ru")
            wait_for(
                lambda: source.read_text() == "Databaseax", "save on Russian keyboard"
            )
            assert other.read_text() == "unchanged"
            subprocess.run(["setxkbmap", "-layout", "us"], check=True)
            time.sleep(0.5)
            quit_ferron()
            assert process.wait(timeout=8) == 0

        finally:
            if process.poll() is None:
                process.terminate()

    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", "studio", check=False
                    ),
                    "restored workspace",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowsize", window, "1400", "960", "windowfocus", window)
            time.sleep(1)
            xdo("key", "ctrl+comma")
            wait_for(lambda: title("Настройки"), "language persisted")
            settings_window = (
                xdo("search", "--onlyvisible", "--name", "Ferron IDE")
                .splitlines()[-1]
                .decode()
            )
            xdo("windowfocus", settings_window, "key", "Escape")
            time.sleep(0.5)
            xdo("windowfocus", window, "key", "Shift_L", "Shift_L")
            time.sleep(0.5)
            xdo("type", ">")
            subprocess.run(["setxkbmap", "-layout", "ru"], check=True)
            time.sleep(0.4)
            # Physical X11 keycodes for «проблемы» on the Russian keyboard.
            xdo("key", "42", "43", "44", "59", "45", "28", "55", "39")
            capture("everywhere")
            xdo("key", "Return")
            capture("restored-problems")
            wait_for(problems_active, "Russian command in Search Everywhere")
            subprocess.run(["setxkbmap", "-layout", "us"], check=True)
            time.sleep(0.4)
            quit_ferron()
            assert process.wait(timeout=8) == 0
            print("Localization PASS")
        finally:
            if process.poll() is None:
                process.terminate()


if __name__ == "__main__":
    run_desktop(main)
