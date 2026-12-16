"""Interactive Linux device login. Run only on a trusted local desktop."""

import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path


def main():
    root = Path(__file__).resolve().parents[2]
    binary = Path(os.environ.get("FERRON_BIN", root / "target/debug/ferron")).resolve()
    profile = root / "ferron/profiles/copilot/settings.json"
    packages = root / "target/f5-copilot/node_modules/@github"
    with tempfile.TemporaryDirectory(prefix="ferron-copilot-") as directory:
        home = Path(directory)
        project = home / "Ferron-Copilot-Test"
        project.mkdir()
        file = project / "example.py"
        file.write_text("def add_numbers(first, second):\n    ")
        config = home / ".config/ferron"
        config.mkdir(parents=True)
        settings = json.loads(profile.read_text())
        settings.update(
            auto_update=False,
            enable_language_server=False,
            restore_on_startup="none",
            base_keymap="JetBrains",
            telemetry={"metrics": False, "diagnostics": False},
        )
        (config / "settings.json").write_text(json.dumps(settings))
        destination = home / ".local/share/ferron/copilot/node_modules/@github"
        for package in ("copilot-language-server", "copilot-language-server-linux-x64"):
            shutil.copytree(packages / package, destination / package)

        # Do not inherit credentials, personal settings or protocol tracing.
        env = {
            key: os.environ[key]
            for key in (
                "PATH",
                "DISPLAY",
                "XAUTHORITY",
                "XDG_RUNTIME_DIR",
                "LANG",
                "USER",
            )
            if key in os.environ
        }
        env.update(
            HOME=directory,
            ZED_FILE_WATCHER_MODE="poll",
            SHELL="/bin/bash",
            XDG_CONFIG_HOME=str(home / ".config"),
            XDG_DATA_HOME=str(home / ".local/share"),
            DBUS_SESSION_BUS_ADDRESS=f"unix:path={home}/no-keyring",
        )
        subprocess.run([binary, project, file], cwd=project, env=env, check=True)


if __name__ == "__main__":
    main()
