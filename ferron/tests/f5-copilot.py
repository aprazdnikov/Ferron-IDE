"""Offline Copilot LSP handshake in a disposable Ferron profile."""

import json
import os
import subprocess
import tempfile
from pathlib import Path

from f5_desktop import messages, quit_ferron, run_desktop, wait_for, xdo

VERSION = "1.580.3"


def status(home):
    requests = list(messages(home / "requests"))
    check = next((msg for msg in requests if msg.get("method") == "checkStatus"), None)
    if not check:
        return None
    for response in messages(home / "responses"):
        if response.get("id") == check["id"] and "method" not in response:
            if response.get("result", {}).get("status") != "NotSignedIn":
                raise RuntimeError("Expected NotSignedIn from Copilot")
            return requests
    return None


def main():
    home = Path(tempfile.mkdtemp())
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    modules = home / ".local/share/ferron/copilot/node_modules/@github"
    modules.mkdir(parents=True)
    packages = Path("/node_modules/@github")
    server = "copilot-language-server"
    native = server + "-linux-x64"
    for package in (server, native):
        if (
            json.loads((packages / package / "package.json").read_text())["version"]
            != VERSION
        ):
            raise ValueError(f"Expected {package} {VERSION}")
    (modules / server).symlink_to(packages / server)
    (modules / native).mkdir()
    wrapper = modules / native / server
    wrapper.write_text(f"""#!/bin/bash
set -o pipefail
mkdir {home}/session-$$
tee {home}/session-$$/requests | {packages / native / server} "$@" | tee {home}/session-$$/responses
""")
    wrapper.chmod(0o755)
    # Only the npm metadata lookup is simulated. The native server runs unchanged.
    npm = home / "npm"
    npm.write_text(
        """#!/bin/sh
case " $* " in
  *" info "*"@github/copilot-language-server "*) echo '{"versions":["VERSION"],"dist-tags":{"latest":"VERSION"}}' ;;
  *" config "*) echo null ;;
  *" --version "*) echo 11.0.0 ;;
  *) exit 1 ;;
esac
""".replace("VERSION", VERSION)
    )
    npm.chmod(0o755)
    settings = json.loads(Path("ferron/profiles/copilot/settings.json").read_text())
    settings.update(
        base_keymap="JetBrains",
        enable_language_server=False,
        auto_update=False,
        restore_on_startup="none",
        node={"path": "/tools/node", "npm_path": str(npm)},
        session={"trust_all_worktrees": True},
    )
    (config / "settings.json").write_text(json.dumps(settings))
    project = home / "copilot-test"
    project.mkdir()
    file = project / "example.py"
    file.write_text("Example\n")
    log = home / "log"
    with log.open("wb") as output:
        process = subprocess.Popen(
            ["target/debug/ferron", project, file],
            env=dict(
                os.environ,
                HOME=str(home),
                SHELL="/bin/bash",
            ),
            stdout=output,
            stderr=output,
        )
        try:
            window = wait_for(
                lambda: xdo(
                    "search", "--onlyvisible", "--name", "copilot-test", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            requests = wait_for(
                lambda: next(
                    (
                        result
                        for folder in home.glob("session-*")
                        if (result := status(folder))
                    ),
                    None,
                ),
                "Copilot status",
                timeout=12,
            )
            params = next(
                msg["params"] for msg in requests if msg.get("method") == "initialize"
            )
            editor = params["initializationOptions"]["editorInfo"]
            if editor != {"name": "Ferron", "version": params["clientInfo"]["version"]}:
                raise RuntimeError(f"Unexpected editor identity {editor}")
            if any(
                msg.get("method") in ("signIn", "textDocument/didOpen")
                for msg in requests
            ):
                raise RuntimeError(
                    "Unexpected sign-in or document before authorization"
                )
            print(editor, VERSION, "NotSignedIn PASS")
            quit_ferron()
            if process.wait(timeout=12):
                raise RuntimeError("Ferron exit failed")
        except Exception:
            print(log.read_text(errors="replace")[-950:])
            for path in home.glob("session-*/requests"):
                print([msg.get("method") for msg in messages(path)])
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=4)


if __name__ == "__main__":
    run_desktop(main)
