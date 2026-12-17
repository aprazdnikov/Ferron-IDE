"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f40-studio.py."""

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
        ui_language="ru-RU",
        auto_update=False,
        enable_language_server=False,
        restore_on_startup="none",
        session={"trust_all_worktrees": True},
    )
    settings_path = config / "settings.json"
    settings_path.write_text(json.dumps(settings))
    (config / "keymap.json").write_text(json.dumps([
        {"bindings": {
            "ctrl-alt-s": "pane::SplitRight",
            "ctrl-alt-1": ["workspace::ActivatePane", 0],
            "ctrl-alt-2": ["workspace::ActivatePane", 1],
        }}
    ]))
    project = home / "marketplace"
    package = project / "app/api"
    package.mkdir(parents=True)
    for name in ["router.py", "settings.py", "models.py", "__init__.py"]:
        (package / name).touch()
    (project / "README.md").touch()
    (project / "pyproject.toml").touch()
    file = package / "setup.py"
    file.write_text("""from contextlib import asynccontextmanager
from fastapi import FastAPI

from app.api.router import router
from app.api.settings import settings


@asynccontextmanager
async def lifespan(app: FastAPI):
    # Подключаем очередь событий
    connection = await connect(settings.BROKER_URL, timeout=30)
    try:
        yield
    finally:
        await connection.close()


def create_app() -> FastAPI:
    app = FastAPI(
        title="Marketplace",
        version=settings.VERSION,
        lifespan=lifespan,
    )
    app.include_router(router, prefix="/api")
    return app
""")
    def git(*args):
        subprocess.run(["git", *args], cwd=project, check=True)

    original = file.read_text()
    file.write_text(original.replace("timeout=30", "timeout=10").replace(
        "    # Подключаем очередь событий\n", ""
    ))
    git("init", "-q")
    git("checkout", "-qb", "feature/marketplace-admin")
    report = package / "private/customers/orders/checkout/long_order_report.py"
    report.parent.mkdir(parents=True)
    report.write_text("def calculate_total(items):\n    return sum(items)\n")
    git("add", ".")
    git("-c", "user.name=Ferron", "-c", "user.email=test@localhost",
        "commit", "-qm", "Initial project")
    file.write_text(original)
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
                    "search", "--onlyvisible", "--name", "marketplace", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            themes = json.loads(Path("assets/themes/ferron/ferron.json").read_text())
            for theme in themes["themes"]:
                settings["theme"] = theme["name"]
                settings_path.write_text(json.dumps(settings))
                color = bytes.fromhex(theme["style"]["editor.background"][1:])[::-1]
                wait_for(
                    lambda: Path("/tmp/Xvfb_screen0").read_bytes().count(color) > 160000,
                    theme["name"],
                )
                xdo("key", "ctrl+Home", "Down", "Down", "Down")
                capture(theme["appearance"])
                frame = Path("/tmp/Xvfb_screen0").read_bytes()
                syntax = theme["style"]["syntax"]
                for token in ("function.definition", "function.kwargs",
                              "function.decorator", "keyword", "string", "comment"):
                    pixel = bytes.fromhex(syntax[token]["color"][1:])[::-1]
                    assert frame.count(pixel) > 5, (theme["name"], token)
            xdo("key", "ctrl+alt+s")
            time.sleep(0.7)
            xdo("key", "ctrl+shift+n")
            time.sleep(0.4)
            xdo("type", report.name)
            time.sleep(0.5)
            xdo("key", "Return")
            capture("split-light")
            settings["theme"] = "Ferron Studio Dark"
            settings_path.write_text(json.dumps(settings))
            time.sleep(0.6)
            capture("split-dark")
            xdo("windowsize", window.splitlines()[0].decode(), "960", "720")
            capture("narrow")
            for key, target, marker in [
                ("ctrl+alt+1", file, "left_pane"),
                ("ctrl+alt+2", report, "right_pane"),
            ]:
                xdo("key", key)
                time.sleep(0.4)
                xdo("key", "ctrl+End", "Return")
                xdo("type", "# " + marker)
                xdo("key", "ctrl+s")
                wait_for(lambda: marker in target.read_text(), marker)
            xdo("mousemove", "161", "706", "click", "1")
            capture("reveal")
            quit_ferron()
            assert process.wait(timeout=10) == 0
        except Exception:
            print(log.read_text(errors="replace")[-2000:])
            raise
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


run_desktop(main)
