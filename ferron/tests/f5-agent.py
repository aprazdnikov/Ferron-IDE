"""Drive a custom ACP process in an offline disposable Ferron profile."""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def serve():
    for line in sys.stdin:
        request = json.loads(line)
        method = request.get("method")
        if "id" not in request:
            continue
        result = {}
        if method == "initialize":
            result = {"protocolVersion": 1, "agentCapabilities": {}}
        elif method == "session/new":
            with Path("/tmp/sessions").open("a") as sessions:
                print(os.getpid(), file=sessions)
            Path("/tmp/workspace").write_text(request["params"]["cwd"])
            result = {"sessionId": "fixture"}
        elif method == "session/prompt":
            Path("/tmp/prompt").write_text(json.dumps(request["params"]))
            print(
                json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "fixture",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": "fixture response"},
                            },
                        },
                    }
                ),
                flush=True,
            )
            result = {"stopReason": "end_turn"}
        print(
            json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}),
            flush=True,
        )


def main():
    home = Path(tempfile.mkdtemp())
    project = home / "agent-example"
    project.mkdir()
    source = project / "example.py"
    source.write_text("answer = 42\n")
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "disable_ai": False,
                "base_keymap": "JetBrains",
                "auto_update": False,
                "enable_language_server": False,
                "session": {"trust_all_worktrees": True},
                "agent_servers": {
                    "fixture": {
                        "type": "custom",
                        "command": "/usr/bin/python3",
                        "args": [str(Path(__file__).resolve()), "serve"],
                    }
                },
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps(
            [
                {
                    "bindings": {
                        "ctrl-alt-j": [
                            "agent::NewExternalAgentThread",
                            {"agent": "fixture"},
                        ]
                    }
                }
            ]
        )
    )
    toggle_hub = os.environ.get("F10_DISABLE_HUB") == "1"
    settings_file = config / "settings.json"
    if toggle_hub:
        preferences = json.loads(settings_file.read_text())
        preferences["agent_hub"] = {"enabled": True, "auto_start": False}
        settings_file.write_text(json.dumps(preferences))
    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(os.environ, HOME=str(home), SHELL="/bin/bash"),
    ) as process:
        try:
            window = (
                wait_for(
                    lambda: xdo(
                        "search", "--onlyvisible", "--name", "example.py", check=False
                    ),
                    "sample project",
                )
                .splitlines()[0]
                .decode()
            )
            xdo("windowfocus", window)
            time.sleep(1)
            xdo("key", "ctrl+alt+j")
            wait_for(Path("/tmp/workspace").exists, "ACP session", 20)
            assert Path("/tmp/workspace").read_text() == str(project)
            time.sleep(1)
            xdo("type", "Explain the fixture")
            xdo("key", "Return")
            prompt = Path("/tmp/prompt")
            wait_for(prompt.exists, "ACP prompt")
            assert "Explain the fixture" in prompt.read_text()
            if toggle_hub:
                preferences["agent_hub"]["enabled"] = False
                settings_file.write_text(json.dumps(preferences))
            time.sleep(1)
            xdo("type", "Follow up")
            xdo("key", "Return")
            wait_for(lambda: "Follow up" in prompt.read_text(), "ACP follow-up")
            assert json.loads(prompt.read_text())["sessionId"] == "fixture"
            if toggle_hub:
                assert len(Path("/tmp/sessions").read_text().splitlines()) == 1
                print("Disabling Hub preserved the ordinary ACP session")
            print("External ACP prompt and follow-up PASS")
            time.sleep(1)
            xdo("mousemove", "830", "125", "click", "1")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        finally:
            if process.poll() is None:
                if Path("/screens").is_dir():
                    shutil.copyfile("/tmp/Xvfb_screen0", "/screens/acp")
                process.terminate()


if __name__ == "__main__":
    if sys.argv[1:] == ["serve"]:
        serve()
    else:
        run_desktop(main)
