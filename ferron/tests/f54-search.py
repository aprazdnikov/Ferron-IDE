import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.8)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", Path("/screens") / name)


def check_library(home, project, files, original):
    with subprocess.Popen(["target/debug/ferron", project, files[0]],
                          env=dict(os.environ, HOME=str(home), SHELL="/bin/bash")) as process:
        try:
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "Checkout", check=False), "restart")
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(2)
            xdo("key", "ctrl+shift+r")
            time.sleep(0.6)
            xdo("mousemove", "560", "100", "click", "1")
            time.sleep(0.35)
            xdo("mousemove", "1040", "215", "click", "1")
            time.sleep(0.35)
            xdo("mousemove", "185", "265", "click", "1")
            capture("persisted")
            xdo("mousemove", "350", "300", "click", "1")
            capture("loaded")
            xdo("mousemove", "1010", "100", "click", "1")
            capture("preview")
            xdo("key", "Escape")
            time.sleep(0.4)
            xdo("mousemove", "1040", "215", "click", "1")
            time.sleep(0.35)
            xdo("mousemove", "335", "300", "click", "1")
            capture("example")
            xdo("mousemove", "1040", "215", "click", "1")
            time.sleep(0.35)
            xdo("mousemove", "285", "265", "click", "1")
            capture("history")
            xdo("mousemove", "350", "300", "click", "1")
            capture("recalled")
            xdo("mousemove", "1010", "100", "click", "1")
            time.sleep(0.8)
            xdo("key", "Return")
            time.sleep(0.6)
            xdo("key", "ctrl+s")
            capture("result")
            expected = original.replace("price(42);", "cost(42);")
            wait_for(lambda: all(path.read_text() == expected for path in files[:2]), "number constraint")
            assert files[2].read_text() == original
            xdo("mousemove", "1040", "215", "click", "1")
            time.sleep(0.35)
            xdo("mousemove", "285", "265", "click", "1")
            time.sleep(0.35)
            xdo("mousemove", "110", "330", "click", "1")
            capture("cleared")
            xdo("mousemove", "185", "265", "click", "1")
            time.sleep(0.35)
            xdo("mousemove", "1060", "300", "click", "1")
            capture("deleted")
            print("FER-57 passed")
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "Checkout"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    settings = dict(base_keymap="JetBrains", format_on_save="off", auto_update=False,
                    enable_language_server=False, ui_language="ru-RU",
                    theme=os.getenv("FER_THEME", "Ferron Studio Dark"),
                    session={"trust_all_worktrees": True})
    (config / "settings.json").write_text(json.dumps(settings))
    files = [project / name for name in ("main.txt", "prices.txt", "ignore.md")]
    original = "price12 price34\n"
    structural = os.getenv("FER_STRUCTURE")
    if structural:
        files = [project / name for name in ("main.rs", "prices.rs", "ignore.md")]
        original = 'fn price12() {}\nfn run() { price12(); price34(); }\n// price12\nconst NAME: &str = "price12";\n'
    if structural == "pages":
        original = "fn run() {\n" + "    price12();\n" * 70 + "}\n"
    if structural in ("template", "template-find", "library"):
        original = ('fn run() { price(pair(a, b)); price(a, b); price(42); }\n'
                    '// price(42)\nconst NAME: &str = "price(42)";\n')
    for path in files:
        path.write_text(original)
    with subprocess.Popen(["target/debug/ferron", project, files[0]],
                          env=dict(os.environ, HOME=str(home), SHELL="/bin/bash")) as process:
        try:
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "Checkout", check=False), "window")
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(2)
            if structural == "template-find":
                xdo("key", "ctrl+shift+f")
                time.sleep(0.6)
                xdo("type", "price")
                capture("seed")
                xdo("mousemove", "530", "100", "click", "1")
                time.sleep(0.35)
                xdo("type", "price($x$)")
                capture("template")
                xdo("mousemove", "1010", "100", "click", "1")
                capture("preview")
                xdo("mousemove", "440", "245", "click", "1")
                capture("jump")
                assert all(path.read_text() == original for path in files)
                return
            if structural == "find":
                xdo("key", "ctrl+shift+f")
                time.sleep(0.6)
                xdo("type", "price12")
                capture("find")
                xdo("mousemove", "1010", "100", "click", "1")
                capture("preview")
                xdo("mousemove", "375", "166", "click", "1")
                capture("calls")
                xdo("mousemove", "440", "245", "click", "1")
                capture("jump")
                assert all(path.read_text() == original for path in files)
                return
            xdo("key", "ctrl+shift+r")
            time.sleep(0.6)
            if structural == "library":
                xdo("type", "price")
                xdo("key", "Tab")
                xdo("type", "cost($x$)")
                xdo("mousemove", "560", "100", "click", "1")
                time.sleep(0.35)
                xdo("type", "price($x:number$)")
                capture("template")
                xdo("mousemove", "1040", "215", "click", "1")
                capture("library")
                xdo("mousemove", "900", "265", "click", "1")
                xdo("type", "Numbers")
                xdo("mousemove", "1060", "265", "click", "1")
                capture("saved")
                process.terminate()
                process.wait(timeout=10)
                check_library(home, project, files, original)
                return
            if structural == "template":
                xdo("type", "price")
                xdo("key", "Tab")
                xdo("type", "cost($x$)")
                capture("seed")
                xdo("mousemove", "560", "100", "click", "1")
                time.sleep(0.35)
                xdo("type", "price($x$)")
                capture("template")
                xdo("mousemove", "1010", "100", "click", "1")
                capture("preview")
                xdo("key", "Return")
                time.sleep(0.6)
                xdo("key", "ctrl+s")
                capture("result")
                expected = original.replace("price(pair", "cost(pair").replace("price(42);", "cost(42);")
                wait_for(lambda: all(path.read_text() == expected for path in files[:2]), "AST replacements")
                assert files[2].read_text() == original
                print("FER-56 passed", settings["theme"])
                return
            xdo("key", "alt+r")
            xdo("type", "price([0-9]+)")
            xdo("key", "Tab")
            xdo("type", "cost$1")
            capture("search")
            xdo("mousemove", "430", "100", "click", "1")
            time.sleep(0.3)
            xdo("type", "*.rs" if structural else "*.txt")
            capture("mask")
            xdo("mousemove", "1010", "100", "click", "1")
            capture("preview")
            xdo("key", "Escape")
            time.sleep(0.4)
            xdo("mousemove", "180", "298", "click", "1")
            xdo("key", "ctrl+s")
            time.sleep(0.4)
            assert all(path.read_text() == original for path in files)
            xdo("mousemove", "1010", "100", "click", "1")
            time.sleep(0.8)
            if structural == "pages":
                capture("pages")
                xdo("mousemove", "1040", "166", "click", "1")
                xdo("key", "Return")
                capture("empty")
                xdo("mousemove", "300", "242", "click", "1")
                capture("single")
            elif structural:
                xdo("mousemove", "375", "166", "click", "1")
                capture("calls")
                xdo("mousemove", "300", "242", "click", "1")
                xdo("mousemove", "300", "378", "click", "1")
                capture("selected")
            xdo("key", "Return")
            time.sleep(0.6)
            xdo("mousemove", "180", "298", "click", "1")
            xdo("key", "ctrl+s")
            capture("applied")

            if structural == "pages":
                expected = original.replace("price12", "cost12", 1)
                wait_for(lambda: files[0].read_text() == expected, "one of 140 matches")
                assert all(path.read_text() == original for path in files[1:])
                print("FER-55 pagination passed")
                return
            if structural:
                expected = original.replace("price34", "cost34")
                wait_for(lambda: files[0].read_text() == expected, "one selected call")
                assert all(path.read_text() == original for path in files[1:])
                print("FER-55 passed", settings["theme"])
                return
            wait_for(lambda: all(path.read_text() == "cost12 cost34\n" for path in files[:2]), "both replacements")
            assert files[2].read_text() == original
            print("FER-54 passed", settings["theme"])
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
