"""Offline Linux package manager acceptance. See F13 in ferron/UPSTREAM.md for mounts."""

import json
import os
import shutil
import subprocess
import tempfile
import time
import zipfile
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def click(x, y):
    xdo("mousemove", str(x), str(y), "click", "1")
    time.sleep(0.5)


def capture(name):
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "ui_language": "ru-RU",
                "theme": "Ferron Studio Dark",
                "base_keymap": "JetBrains",
                "enable_language_server": False,
                "auto_update": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    source = project / "main.py"
    source.write_text("print('Ferron')\n")
    (project / "requirements.txt").write_text("# local fixture\n")
    subprocess.run(["python3", "-m", "venv", project / ".venv"], check=True)
    wheels = home / "wheels"
    wheels.mkdir()
    for version in ("1.0", "2.0"):
        prefix = f"ferrondemo-{version}.dist-info"
        with zipfile.ZipFile(wheels / f"ferrondemo-{version}-py3-none-any.whl", "w") as archive:
            archive.writestr(f"{prefix}/METADATA", f"Metadata-Version: 2.1\nName: ferrondemo\nVersion: {version}\n")
            archive.writestr(f"{prefix}/WHEEL", "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
            archive.writestr(f"{prefix}/RECORD", "".join(f"{prefix}/{name},,\n" for name in ("METADATA", "WHEEL", "RECORD")))
    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash", PIP_NO_INDEX="1", PIP_FIND_LINKS=str(wheels)),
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
            time.sleep(2)
            capture("tree")
            click(1346, 51)
            capture("dep-menu")
            click(1220, 79)
            time.sleep(1)
            capture("manager")
            click(440, 209)
            xdo("type", "ferrondemo")
            click(480, 248)
            time.sleep(1)
            capture("pkg-search")
            def installed():
                return sorted(path.name for path in (project / ".venv").glob(
                    "lib/python*/site-packages/ferrondemo-*.dist-info"
                ))

            click(425, 374)
            click(554, 248)
            capture("preview")
            click(962, 646)
            assert not installed()
            click(554, 248)
            click(1030, 646)
            wait_for(lambda: installed() == ["ferrondemo-1.0.dist-info"], "installation")
            time.sleep(1)
            click(390, 249)
            time.sleep(1)
            capture("installed")
            click(930, 210)
            xdo("key", "ctrl+a")
            xdo("type", "2.0")
            click(654, 248)
            click(1030, 646)
            wait_for(lambda: installed() == ["ferrondemo-2.0.dist-info"], "update")
            time.sleep(1)
            click(763, 248)
            click(1030, 646)
            wait_for(lambda: not installed(), "uninstall")
            time.sleep(1)
            assert (project / "requirements.txt").read_text() == "# local fixture\n"
            quit_ferron()
            process.wait(timeout=10)
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
