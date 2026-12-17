"""Exercise Studio Code Vision with real rust-analyzer and Cargo in offline Xvfb."""

import json
import os
import shutil
import struct
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo

VISION = """// Checkout
fn total(price: i32) -> i32 {
    price * 2
}

#[test]
fn test_total() -> std::io::Result<()> {
    assert_eq!(total(4), 8);
    std::fs::write("passed", "ok")
}
"""


def pixel(x, y):
    with Path("/tmp/Xvfb_screen0").open("rb") as screen:
        header = struct.unpack(">25I", screen.read(100))
        screen.seek(header[0] + 12 * header[19] + y * header[12] + x * 4)
        return screen.read(3)[::-1]


def capture(stage):
    time.sleep(1)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + stage)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "Checkout"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    profile = json.loads(Path("ferron/profiles/studio.json").read_text())
    settings = profile["profiles"]["Ferron Studio"]["settings"]
    settings.update(ui_language="ru-RU", theme="Ferron Studio Dark", auto_update=False,
                    base_keymap="JetBrains", session={"trust_all_worktrees": True})
    settings["lsp"]["rust-analyzer"]["binary"] = {"path": "/rust/bin/rust-analyzer"}
    if os.getenv("FER_REVIEW"):
        settings["format_on_save"] = "off"
    (config / "settings.json").write_text(json.dumps(settings))
    (config / "keymap.json").write_text(json.dumps([{"bindings": {"ctrl-alt-q": "zed::Quit"}}]))
    file = project / "cart.rs"
    file.write_text(VISION)
    if os.getenv("FER_REVIEW"):
        file.write_text("mod pricing;\npub fn checkout() -> i32 { pricing::total(2) }\n")
        pricing = project / "pricing.rs"
        pricing.write_text("pub fn total(price: i32) -> i32 { price * 2 }\n")
        original = [path.read_text() for path in (file, pricing)]
    (project / "Cargo.toml").write_text(
        '[package]\nname = "cart"\nversion = "0.1.0"\nedition = "2021"\n[lib]\npath = "cart.rs"\n'
    )
    for args in (["init", "-q"], ["add", "."], ["-c", "user.name=Studio Author",
                 "-c", "user.email=studio@localhost", "commit", "-qm", "Add total"]):
        subprocess.run(["git", *args], cwd=project, check=True)

    process = subprocess.Popen(
        ["target/debug/ferron", project, file],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    )
    try:
        window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "Checkout",
                                      check=False), "window")
        xdo("windowfocus", window.splitlines()[0].decode())
        time.sleep(6)
        if os.getenv("FER_FIND"):
            settings["lsp_results_location"] = "picker"
            (config / "settings.json").write_text(json.dumps(settings))
            time.sleep(2)
            xdo("key", "ctrl+Home", "Down", "Home", *["Right"] * 4, "alt+73")
            time.sleep(1)
            capture("find")
            selected, background = pixel(410, 705), pixel(410, 730)
            assert selected != background, "usage list"
            active_line, editor_background = pixel(1200, 194), pixel(1200, 348)
            assert active_line != editor_background, "declaration"
            xdo("key", "Down", "Return")
            capture("jump")
            assert pixel(410, 730) == selected and pixel(410, 705) == background
            assert pixel(1200, 348) == active_line and pixel(1200, 194) == editor_background
            assert file.read_text() == VISION
            print("rust-analyzer: declaration to call in test_total")
            xdo("key", "ctrl+alt+q")
            assert process.wait(timeout=10) == 0
            return
        if os.getenv("FER_REVIEW"):
            for key in ["Escape", "Return"]:
                xdo("key", "ctrl+Home", "Down", "End", *["Left"] * 7)
                time.sleep(2)
                xdo("key", "shift+72")
                capture("rename-" + key)
                time.sleep(1)
                xdo("type", "amount")
                xdo("key", "Return")
                capture("review-" + key)
                assert [path.read_text() for path in (file, pricing)] == original
                xdo("key", key)
                capture("after-" + key)
                xdo("key", "ctrl+s")
                time.sleep(1)
                actual = [path.read_text() for path in (file, pricing)]
                expected = original if key == "Escape" else [text.replace("total", "amount") for text in original]
                assert actual == expected, actual
                print("rust-analyzer", key, actual)
            xdo("key", "ctrl+alt+q")
            assert process.wait(timeout=10) == 0
            return
        xdo("key", "ctrl+End", "Return", "ctrl+s")
        time.sleep(3)
        capture("real")
        xdo("mousemove", "470", "305", "click", "1")
        wait_for((project / "passed").exists, "Cargo test", timeout=25)
        capture("ran")
        settings["theme"] = "Ferron Studio Light"
        (config / "settings.json").write_text(json.dumps(settings))
        capture("light")
        xdo("mousemove", "457", "174", "click", "1")

        def selection_on_call():
            red, green, blue = pixel(541, 340)
            return red < green < blue and blue - red > 40

        wait_for(selection_on_call, "reference selected on line 8")
        capture("references")
        xdo("mousemove", "588", "174", "click", "1")

        def commit_diff():
            red, green, blue = pixel(930, 320)
            return green > max(red, blue)

        wait_for(commit_diff, "commit diff for Studio Author")
        capture("author")
        xdo("key", "ctrl+alt+q")
        assert process.wait(timeout=10) == 0
    finally:
        if process.poll() is None:
            process.terminate()
        process.wait(timeout=10)


run_desktop(main)
