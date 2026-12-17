"""Stop a disposable Java or Node program at an editor breakpoint and resume it."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    java = os.getenv("FER_JAVA") == "1"
    settings = {
        "base_keymap": "JetBrains",
        "auto_update": False,
        "enable_language_server": java,
        "session": {"trust_all_worktrees": True},
        "theme": "Ferron Studio Dark",
    }
    (project / ".zed").mkdir(parents=True)
    if java:
        extension = home / ".local/share/ferron/extensions/installed/java"
        shutil.copytree("/java-extension", extension)
        settings["lsp"] = {
            "jdtls": {
                "settings": {
                    "lombok_support": False,
                    "lsp_proxy_path": "/tools/java-lsp-proxy",
                    "java_debug_jar": "/tools/java-debug.jar",
                }
            }
        }
        launch = {
            "label": "Java probe",
            "request": "launch",
            "adapter": "Java",
            "mainClass": "Probe",
            "classPaths": [str(project)],
            "cwd": str(project),
            "console": "internalConsole",
        }
        source = project / "Probe.java"
        source.write_text("""class Probe {
    public static void main(String[] args) throws Exception { java.nio.file.Files.writeString(java.nio.file.Path.of("ready"), "1");
        int result = 21 * 2;
        java.nio.file.Files.writeString(java.nio.file.Path.of("done"), String.valueOf(result));
    }
}
""")
        subprocess.run(["javac", "-g", str(source)], check=True)
    else:
        settings["node"] = {"path": "/node/bin/node", "npm_path": "/node/bin/npm"}
        adapter = (
            home / ".local/share/ferron/debug_adapters/JavaScript/JavaScript_local"
        )
        adapter.mkdir(parents=True)
        (adapter / "js-debug").symlink_to("/js-debug")
        launch = {
            "label": "Node probe",
            "request": "launch",
            "adapter": "JavaScript",
            "type": "pwa-node",
            "program": "$ZED_FILE",
            "console": "internalConsole",
            "runtimeExecutable": "/node/bin/node",
        }
        source = project / "probe.js"
        source.write_text(
            "const fs = require('fs');\nfs.writeFileSync('ready', '1');\nconst result = 21 * 2;\nfs.writeFileSync('done', String(result));\n"
        )
    (config / "settings.json").write_text(json.dumps(settings))
    (project / ".zed/debug.json").write_text(json.dumps([launch]))
    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", source.name, check=False
                ),
                "window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            time.sleep(12 if java else 2)
            xdo("key", "ctrl+Home", "Down", "Down", "ctrl+74")
            time.sleep(0.5)
            xdo("key", "shift+75")
            time.sleep(0.5)
            xdo("type", launch["label"])
            time.sleep(0.5)
            capture("picker")
            xdo("key", "Return")
            time.sleep(3)
            capture("launch")
            wait_for((project / "ready").exists, "debuggee start", 30)
            time.sleep(1)
            capture("breakpoint")
            result = project / "done"
            assert not result.exists()
            xdo("key", "75")
            wait_for(result.exists, "continue")
            assert result.read_text() == "42"
            time.sleep(1)
            quit_ferron()
            assert process.wait(timeout=10) == 0
            print(launch["label"], "breakpoint and resume PASS")
        finally:
            if process.poll() is None:
                process.terminate()


run_desktop(main)
