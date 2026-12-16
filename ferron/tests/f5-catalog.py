"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f5-catalog.py."""

import json
import os
import re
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


def main():
    home = Path(tempfile.mkdtemp())
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    initial = Path("assets/settings/initial_user_settings.json").read_text()
    initial = re.sub(r"(?m)^\s*//.*$", "", initial)
    settings = json.loads(re.sub(r",\s*}", "}", initial))
    settings.update(
        auto_update=False,
        enable_language_server=False,
        restore_on_startup="none",
        session={"trust_all_worktrees": True},
    )
    settings_path = config / "settings.json"
    settings_path.write_text(json.dumps(settings))
    project = home / "catalog-test"
    project.mkdir()
    file = project / "main.rs"
    file.write_text("""fn main() {
    let prices = [125, 320, 81];
    println!("Total: {}", total(&prices));
}

fn total(prices: &[u32]) -> u32 {
    prices.iter().sum()
}

#[test]
fn empty_cart() {
    assert_eq!(total(&[]), 0);
}
""")
    log = home / "log"
    with log.open("wb") as output:
        process = subprocess.Popen(
            ["target/debug/ferron", project, file],
            env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
            stdout=output,
            stderr=output,
        )
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "catalog-test", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            for mode, color in [("Light", "ffffff"), ("Dark", "1e1f22")]:
                settings["theme"]["mode"] = mode.lower()
                settings_path.write_text(json.dumps(settings))
                wait_for(
                    lambda color=color: (
                        Path("/tmp/Xvfb_screen0")
                        .read_bytes()
                        .count(bytes.fromhex(color)[::-1])
                        > 160000
                    ),
                    mode,
                )
                capture(mode)
            xdo("key", "ctrl+shift+a")
            time.sleep(0.5)
            xdo("type", "zed: extensions")
            time.sleep(0.5)
            xdo("key", "Return")
            time.sleep(1)
            capture("catalog")
            xdo("type", "fresult")
            time.sleep(0.8)
            xdo("mousemove", "1296", "244", "click", "1")
            time.sleep(1)
            capture("installed")
            extensions = home / ".local/share/ferron/extensions"
            package = "ferron-rust-snippets"
            directory = extensions / "installed" / package

            def version():
                try:
                    index = json.loads((extensions / "index.json").read_bytes())
                except (OSError, json.JSONDecodeError):
                    return "pending"
                return (
                    index["extensions"]
                    .get(package, {})
                    .get("manifest", {})
                    .get("version")
                )

            wait_for(lambda: version() == "1.1.0", "Rust snippets installed")
            if "fresult" not in (directory / "snippets/rust.json").read_text():
                raise RuntimeError("Missing fresult snippet")
            xdo("click", "1")
            capture("removed")
            wait_for(
                lambda: version() is None and not directory.exists(),
                "Rust snippets removed",
            )
            print("Studio Light/Dark, catalog install and uninstall PASS")
            quit_ferron()
            if process.wait(timeout=6):
                raise RuntimeError("Ferron exit failed")
        except Exception:
            capture("failure")
            print(log.read_text(errors="replace")[-800:])
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=4)


if __name__ == "__main__":
    run_desktop(main)
