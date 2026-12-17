import json
import os
import subprocess
import time
from pathlib import Path


def wait_for(check, description, timeout=12):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.15)
    raise RuntimeError(f"Timeout: {description}")


def xdo(*args, check=True):
    return subprocess.run(
        ["xdotool", *args], check=check, capture_output=True, timeout=4
    ).stdout.strip()


def run_desktop(main):
    if not Path("/.dockerenv").exists() or Path.cwd() != Path("/repo"):
        raise SystemExit("Run through ferron/tests/f5-desktop.sh")
    os.environ["DISPLAY"] = ":9"
    with subprocess.Popen(
        [
            "Xvfb",
            ":9",
            "-screen",
            "0",
            os.getenv("FER_SCREEN", "1400x960x24"),
            "-nolisten",
            "tcp",
            "-fbdir",
            "/tmp",
        ]
    ) as display:
        try:
            wait_for(lambda: xdo("getdisplaygeometry", check=False), "Xvfb")
            main()
        finally:
            display.terminate()


def quit_ferron():
    xdo("key", "ctrl+shift+a")
    time.sleep(0.3)
    xdo("type", "zed: quit")
    time.sleep(0.3)
    xdo("key", "Return")


def messages(path):
    if not path.exists():
        return
    data = path.read_bytes()
    while data:
        header, separator, data = data.partition(b"\r\n\r\n")
        if not separator or b"Content-Length:" not in header:
            return
        length = int(header.split(b"Content-Length:")[1].splitlines()[0])
        if len(data) < length:
            return
        yield json.loads(data[:length])
        data = data[length:]
