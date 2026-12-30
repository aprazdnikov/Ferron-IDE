"""Profile sentinels for disposable desktop acceptance environments."""

import os
import secrets
import sys
from pathlib import Path


def profile(home, app):
    if sys.platform == "win32":
        data = Path(os.environ["LOCALAPPDATA"]) / app
        return Path(os.environ["APPDATA"]) / app, data, data, data, data / "logs"
    if sys.platform == "darwin":
        data = home / "Library/Application Support" / app
        return (
            home / ".config" / app.lower(),
            data,
            home / ".local/state" / app,
            home / "Library/Caches" / app,
            home / "Library/Logs" / app,
        )
    name = app.lower()
    data = home / ".local/share" / name
    return (
        home / ".config" / name,
        data,
        home / ".local/state" / name,
        home / ".cache" / name,
        data / "logs",
    )


def markers(home):
    files = {}
    for app in ("Ferron", "Zed"):
        config, data, state, cache, logs = profile(home, app)
        for folder in (
            config,
            data / "db",
            data / "extensions",
            data / "history",
            data / "sessions",
            state,
            cache,
            logs,
        ):
            files[folder / "fer72-marker"] = secrets.token_hex(16)
    return files


def verify_sessions(home, project, sibling):
    import sqlite3

    for app, own, other in [("Ferron", project, sibling), ("Zed", sibling, project)]:
        data = profile(home, app)[1]
        databases = list((data / "db").rglob("db.sqlite"))
        if not databases:
            raise RuntimeError(f"No {app} session database")
        found = False
        for path in databases:
            with sqlite3.connect(path.as_uri() + "?mode=ro", uri=True) as db:
                tables = {
                    row[0]
                    for row in db.execute(
                        "SELECT name FROM sqlite_master WHERE type='table'"
                    )
                }
                if "workspaces" not in tables:
                    continue
                for row in db.execute("SELECT paths FROM workspaces"):
                    if other.name in str(row):
                        raise RuntimeError(f"Unexpected project in {app} session")
                    found |= own.name in str(row)
        if not found:
            raise RuntimeError(f"No saved project in {app} session")
    print("Independent workspace databases PASS")


def credentials():
    import subprocess
    from contextlib import ExitStack, contextmanager

    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("Disposable runner required")
    host = secrets.token_hex(12) + ".invalid"
    if sys.platform == "win32":
        import win32cred

        def create(name, value):
            win32cred.CredWrite(
                {
                    "Type": win32cred.CRED_TYPE_GENERIC,
                    "TargetName": name,
                    "UserName": "fixture",
                    "CredentialBlob": value.decode("ascii"),
                    "Persist": win32cred.CRED_PERSIST_LOCAL_MACHINE,
                },
                0,
            )

        def read(name):
            blob = win32cred.CredRead(name, win32cred.CRED_TYPE_GENERIC)[
                "CredentialBlob"
            ]
            if isinstance(blob, bytes):
                blob = blob.decode("utf-16-le")
            return blob.rstrip("\x00").encode("ascii")

        def delete(name):
            win32cred.CredDelete(name, win32cred.CRED_TYPE_GENERIC)

        names = ["zed:url=" + host, "ferron:url=" + host]
    elif sys.platform == "darwin":

        def security(command):
            return subprocess.run(
                ["/usr/bin/security", "-i"],
                input=command + b"\n",
                capture_output=True,
                check=True,
            )

        def create(name, value):
            security(f"add-internet-password -a fixture -s {name} -w ".encode() + value)

        def read(name):
            return subprocess.run(
                [
                    "/usr/bin/security",
                    "find-internet-password",
                    "-s",
                    name,
                    "-a",
                    "fixture",
                    "-w",
                ],
                capture_output=True,
                check=True,
            ).stdout.strip()

        def delete(name):
            security(f"delete-internet-password -a fixture -s {name}".encode())

        names = [host, "ferron:" + host]
    else:
        raise RuntimeError("Expected Windows or macOS")

    @contextmanager
    def fixture():
        with ExitStack() as cleanup:
            values = {}

            def verify():
                for name, value in values.items():
                    if read(name) != value:
                        raise RuntimeError("Credential isolation failed")

            for name in names:
                value = secrets.token_hex(16).encode()
                create(name, value)
                cleanup.callback(delete, name)
                values[name] = value
            verify()
            yield verify
            verify()

    return fixture()
