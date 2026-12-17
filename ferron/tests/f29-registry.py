"""Private registry smoke test using only a disposable loopback credential."""

import hashlib
import io
import json
import os
import secrets
import shutil
import subprocess
import tarfile
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo

token = secrets.token_hex(16)
lookup = threading.Event()
package = {"name": "demo-ferron", "version": "1.0.0"}
archive = io.BytesIO()
with tarfile.open(fileobj=archive, mode="w:gz") as tar:
    metadata = json.dumps(package).encode()
    file = tarfile.TarInfo("package/package.json")
    file.size = len(metadata)
    tar.addfile(file, io.BytesIO(metadata))


class Registry(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get("Authorization") != "Bearer " + token:
            self.send_error(401)
            return
        if self.path == "/demo-ferron":
            lookup.set()
            version = {
                **package,
                "dist": {
                    "tarball": f"http://127.0.0.1:{self.server.server_port}/demo-ferron/-/demo-ferron-1.0.0.tgz",
                    "shasum": hashlib.sha1(archive.getvalue()).hexdigest(),
                },
            }
            data = json.dumps(
                {
                    "name": package["name"],
                    "time": {"1.0.0": "2020-01-01T00:00:00.000Z"},
                    "dist-tags": {"latest": "1.0.0"},
                    "versions": {"1.0.0": version},
                }
            ).encode()
        elif self.path == "/demo-ferron/-/demo-ferron-1.0.0.tgz":
            data = archive.getvalue()
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header(
            "Content-Type",
            "application/octet-stream"
            if self.path.endswith(".tgz")
            else "application/json",
        )
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def check(manager, lock, port):
    home = Path(tempfile.mkdtemp())
    project = home / "storefront"
    project.mkdir()
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "base_keymap": "JetBrains",
                "ui_language": "ru-RU",
                "auto_update": False,
                "enable_language_server": False,
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps([{"bindings": {"ctrl-alt-n": "ferron::ReloadProject", "ctrl-alt-p": "ferron::ManagePackages"}}])
    )
    registry = f"127.0.0.1:{port}"
    (project / ".npmrc").write_text(
        f"registry=http://{registry}/\n//{registry}/:_authToken={token}\n"
    )
    if manager == "yarn":
        (project / ".yarnrc.yml").write_text(
            f'npmRegistryServer: "http://{registry}"\nnpmAlwaysAuth: true\nnpmAuthToken: "{token}"\nunsafeHttpWhitelist: ["127.0.0.1"]\nnodeLinker: node-modules\n'
        )
    version = subprocess.check_output(
        [manager, "--version"], text=True, cwd=home
    ).strip()
    (project / "package.json").write_text(
        json.dumps(
            {
                "name": "storefront",
                "version": "1.0.0",
                "packageManager": f"{manager}@{version}",
                "dependencies": {"demo-ferron": "1.0.0"},
                "scripts": {"postinstall": "touch unexpected"},
            }
        )
    )
    source = project / "main.py"
    source.write_text("# test")
    with subprocess.Popen(
        ["target/debug/ferron", project, source],
        env=dict(
            os.environ, HOME=str(home), SHELL="/bin/bash", YARN_ENABLE_TELEMETRY="0"
        ),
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
            if os.getenv("FER_LOOKUP") and manager != "npm":
                xdo("key", "ctrl+alt+p")
                time.sleep(1)
                xdo("mousemove", "440", "209", "click", "1")
                xdo("type", "demo-ferron")
                lookup.clear()
                xdo("mousemove", "480", "248", "click", "1")
                found = lookup.wait(6)
                time.sleep(1)
                if Path("/screens").is_dir():
                    shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + manager)
                assert found, manager
                xdo("key", "Escape")
                time.sleep(0.5)
            xdo("key", "ctrl+alt+n")
            time.sleep(1)
            xdo("mousemove", "1050", "305", "click", "1")
            wait_for((project / lock).exists, manager + " lockfile", 25)
            wait_for(
                (project / "node_modules/demo-ferron/package.json").exists,
                manager + " install",
            )
            assert token not in (project / lock).read_text()
            assert not (project / "unexpected").exists()
            assert [
                name
                for name in ("package-lock.json", "pnpm-lock.yaml", "yarn.lock")
                if (project / name).exists()
            ] == [lock]
            quit_ferron()
            assert process.wait(timeout=10) == 0
            print(manager, version, "ok")
        finally:
            if process.poll() is None:
                process.terminate()


def main():
    with ThreadingHTTPServer(("127.0.0.1", 0), Registry) as registry:
        thread = threading.Thread(target=registry.serve_forever, daemon=True)
        thread.start()
        try:
            for manager, lock in [
                ("pnpm", "pnpm-lock.yaml"),
                ("yarn", "yarn.lock"),
                ("npm", "package-lock.json"),
            ]:
                check(manager, lock, registry.server_port)
        finally:
            registry.shutdown()
            thread.join()


run_desktop(main)
