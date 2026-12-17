"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f40-studio.py."""

import json
import os
import re
import shutil
import struct
import subprocess
import tempfile
import time
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def capture(name):
    time.sleep(0.7)
    if Path("/screens").is_dir():
        shutil.copyfile("/tmp/Xvfb_screen0", "/screens/" + name)


def frame_pixel_reader(frame):
    # Xvfb stores BGRX pixels after the XWD header and color table.
    header = struct.unpack_from(">25I", frame)
    start = header[0] + 12 * header[19]
    stride = header[12]

    def pixel(x, y):
        offset = start + stride * y + x * 4
        return frame[offset:offset + 3]

    return pixel


def check_dock_edges(frame, style):
    pixel = frame_pixel_reader(frame)
    panel = bytes.fromhex(style["panel.background"][1:])[::-1]
    gap = bytes.fromhex(style["background"][1:])[::-1]
    editor = bytes.fromhex(style["editor.background"][1:])[::-1]
    vertical = [pixel(x, 300) for x in range(327, 334)]
    horizontal = [pixel(1100, y) for y in range(515, 522)]
    assert vertical == [panel] + [gap] * 5 + [editor], ("Project edge", vertical)
    assert horizontal == [editor] + [gap] * 5 + [panel], ("Git edge", horizontal)


def acceptance(window, theme, file, report):
    scale = float(os.environ["GPUI_X11_SCALE_FACTOR"])
    width, height = map(int, os.environ["FER_SCREEN"].split("x")[:2])
    xdo("windowmove", window, "0", "0")
    xdo("windowsize", window, str(width), str(height))
    xdo("mousemove", "5", "5")
    style = theme["style"]
    screen = Path("/tmp/Xvfb_screen0")
    def color(value):
        return bytes.fromhex(value[1:])[::-1]

    def count(value):
        return screen.read_bytes().count(color(value))

    def key(*keys):
        xdo("key", "--delay", "90", *keys)

    wait_for(lambda: count(style["editor.background"]) > width * height // 4, "editor")
    key("ctrl+Home", "Down", "Down", "Down")
    capture("editor")
    pixel = frame_pixel_reader(screen.read_bytes())
    # Measure the project/editor gap in device pixels to catch ignored DPI settings.
    gap = color(style["background"])
    line = [pixel(x, round(300 * scale)) for x in range(round(315 * scale), round(345 * scale))]
    assert abs(line.count(gap) - 5 * scale) <= 1, line
    for token in ("function.definition", "function.decorator", "keyword", "string"):
        assert count(style["syntax"][token]["color"]) > 5, token
    key("Menu", "Down")
    capture("menu")
    assert count(style["border.focused"]) > 200 * scale, "menu focus"
    key("Escape", "ctrl+alt+u", "Tab")
    capture("sdk")
    pixel = frame_pixel_reader(screen.read_bytes())
    assert pixel(width // 2, round(80 * scale)) == color(style["surface.background"]), "SDK dialog"
    key("Escape")
    time.sleep(0.4)
    xdo("mousemove", str(width - round(220 * scale)), str(round(17 * scale)), "click", "1")
    time.sleep(0.5)
    key("Down", "Down", "Return")
    capture("run")
    pixel = frame_pixel_reader(screen.read_bytes())
    assert pixel(width // 2, round(80 * scale)) == color(style["surface.background"]), "run dialog"
    key("Escape")
    time.sleep(0.4)
    start = time.monotonic()
    key("alt+9")
    wait_for(lambda: count(style["accents"][1]) > 50 * scale, "merge lane")
    elapsed = time.monotonic() - start
    capture("git")
    key("shift+Escape")
    time.sleep(0.5)
    key("ctrl+alt+3", "ctrl+shift+n")
    time.sleep(0.6)
    xdo("type", report.name)
    time.sleep(0.5)
    key("Return")
    capture("split")
    key("ctrl+alt+2", "ctrl+End", "Return")
    xdo("type", "# right_pane")
    key("ctrl+s")
    wait_for(lambda: "right_pane" in report.read_text(), "keyboard navigation")
    key("ctrl+alt+1", "ctrl+End", "Return")
    xdo("type", "# left_pane")
    key("ctrl+s")
    wait_for(lambda: "left_pane" in file.read_text(), "left pane")
    print(json.dumps({"git_seconds": round(elapsed, 3), "gap_px": line.count(gap)}))


def check_tabs(themes, settings, settings_path, report):
    scale = float(os.getenv("GPUI_X11_SCALE_FACTOR", "1"))
    screen = Path("/tmp/Xvfb_screen0")
    wait_for(lambda: screen.read_bytes().count(bytes.fromhex("438fdf")[::-1]) > 50,
             "Python icons in the project tree")
    time.sleep(0.7)
    for name in ("router.py", "models.py", report.name):
        xdo("key", "ctrl+shift+n")
        time.sleep(0.5)
        xdo("type", name)
        time.sleep(0.4)
        xdo("key", "Return")
        time.sleep(0.5)

    for theme in themes:
        mode = theme["appearance"]
        settings["theme"] = theme["name"]
        settings_path.write_text(json.dumps(settings))
        xdo("mousemove", "10", "10")
        time.sleep(0.6)
        capture("tabs-" + mode)
        xdo("key", "ctrl+End", "Return")
        marker = "# changed-" + mode
        xdo("type", marker)
        capture("dirty-" + mode)
        style = theme["style"]
        active = bytes.fromhex(style["tab.active_background"][1:])[::-1]
        accent = bytes.fromhex(style["text.accent"][1:])[::-1]

        def active_span(pixel):
            edge = round(48 * scale)
            row = [x for x in range(round(380 * scale), round(1150 * scale))
                   if pixel(x, edge) == active]
            assert len(row) > 90 * scale, (mode, "active tab")
            return min(row), max(row)

        dirty = frame_pixel_reader(screen.read_bytes())
        bounds = active_span(dirty)
        indicator = (bounds[0] + round(5 * scale), round(58 * scale))
        assert dirty(*indicator) == accent, (mode, "unsaved indicator")
        assert not any(dirty(x, indicator[1]) == accent
                       for x in range(round(382 * scale), bounds[0])), "Other dirty tab"
        xdo("key", "ctrl+s")
        wait_for(lambda: marker in report.read_text(), "save active tab")
        capture("saved-" + mode)
        saved = frame_pixel_reader(screen.read_bytes())
        assert active_span(saved) == bounds, (mode, "tab moved on save")
        assert saved(*indicator) == active, (mode, "indicator after save")
        xdo("mousemove", str(round(436 * scale)), str(round(58 * scale)))
        capture("hover-" + mode)
        hovered = frame_pixel_reader(screen.read_bytes())
        assert active_span(hovered) == bounds, (mode, "tab moved on hover")
        hover = bytes.fromhex(style["ghost_element.hover"][1:])[::-1]
        assert hovered(round(410 * scale), round(49 * scale)) == hover, "Inactive tab hover"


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
    acceptance_mode = os.getenv("FER_ACCEPT")
    if acceptance_mode:
        settings["theme"] = "Ferron Studio " + acceptance_mode.title()
    settings_path = config / "settings.json"
    settings_path.write_text(json.dumps(settings))
    (config / "keymap.json").write_text(json.dumps([
        {"bindings": {
            "ctrl-alt-s": "pane::SplitRight",
            "ctrl-alt-3": "pane::SplitRight",
            "ctrl-alt-u": "ferron::ManageSdks",
            "ctrl-alt-i": "zed::OpenSettings",
            "ctrl-alt-1": ["workspace::ActivatePane", 0],
            "ctrl-alt-2": ["workspace::ActivatePane", 1],
        }}
    ]))
    project = home / "marketplace"
    package = project / "app/api"
    package.mkdir(parents=True)
    for name in ["router.py", "settings.py", "models.py", "__init__.py"]:
        (package / name).touch()
    if os.getenv("FER_ICONS"):
        for name in ("Client.java", "Client.kt", "client.ts", "client.js", "client.rs", "client.go"):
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
    if acceptance_mode or os.getenv("FER_GIT_LOG"):
        def commit(name, title):
            (project / name).write_text(title)
            git("add", name)
            git("-c", "user.name=Ferron", "-c", "user.email=test@localhost",
                "commit", "-qm", title)

        git("branch", "main")
        git("checkout", "-qb", "fix/retry")
        commit("queue.py", "Повторить отправку заказа при таймауте")
        git("checkout", "-q", "feature/marketplace-admin")
        commit("cart.py", "Рассчитать стоимость корзины")
        git("-c", "user.name=Ferron", "-c", "user.email=test@localhost",
            "merge", "--no-ff", "-qm", "Merge fix/retry", "fix/retry")
        git("tag", "v1.0")
        git("update-ref", "refs/remotes/origin/main", "main")
        commit("api.py", "Добавить фильтр заказов по магазину и статусу доставки")
        commit("billing.py", "Проверить оплату заказа")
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
            if os.getenv("FER_TABS"):
                check_tabs(themes["themes"], settings, settings_path, report)
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            if acceptance_mode:
                theme = next(item for item in themes["themes"] if item["appearance"] == acceptance_mode)
                acceptance(window.splitlines()[0].decode(), theme, file, report)
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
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
                if os.getenv("FER_ICONS"):
                    for tint in ("438fdf", "f3b632", "367ac5", "f5ca53", "9674ee", "ed714b"):
                        assert frame.count(bytes.fromhex(tint)[::-1]) > 4, (theme["name"], tint)
                syntax = theme["style"]["syntax"]
                for token in ("function.definition", "function.kwargs",
                              "function.decorator", "keyword", "string", "comment"):
                    pixel = bytes.fromhex(syntax[token]["color"][1:])[::-1]
                    assert frame.count(pixel) > 5, (theme["name"], token)
                if os.getenv("FER_MENUS"):
                    mode = theme["appearance"]

                    def check_surface(name, token, rows):
                        capture(name + "-" + mode)
                        pixel = frame_pixel_reader(Path("/tmp/Xvfb_screen0").read_bytes())
                        expected = bytes.fromhex(theme["style"][token][1:])[::-1]
                        for row in rows:
                            assert pixel(700, row) == expected, (name, mode, token, row)

                    xdo("mousemove", "600", "230", "click", "3")
                    time.sleep(0.4)
                    xdo("key", "Down")
                    check_surface("menu", "border.focused", [234, 255])
                    xdo("key", "Escape")
                    time.sleep(0.3)
                    xdo("key", "ctrl+alt+u")
                    check_surface("sdk", "surface.background", [80, 650])
                    xdo("key", "Escape")
                    time.sleep(0.3)
                    xdo("mousemove", "1180", "17", "click", "1")
                    capture("dropdown-" + mode)
                    xdo("key", "Down", "Down", "Return")
                    check_surface("run", "surface.background", [80, 650])
                    xdo("key", "Escape")
                    time.sleep(0.3)
            if os.getenv("FER_ICONS"):
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            if os.getenv("FER_MENUS"):
                xdo("key", "ctrl+alt+i")
                time.sleep(1)
                capture("settings")
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
            if os.getenv("FER_GIT_LOG"):
                settings["theme"] = "Ferron Studio Dark"
                settings_path.write_text(json.dumps(settings))
                time.sleep(1)
                xdo("key", "alt+9")
                time.sleep(2)
                def graph_colors(mode, *, check_edges=False):
                    frame = Path("/tmp/Xvfb_screen0").read_bytes()
                    style = next(t["style"] for t in themes["themes"] if t["appearance"] == mode)
                    if check_edges:
                        check_dock_edges(frame, style)
                    return tuple(
                        frame.count(bytes.fromhex(color[1:])[::-1])
                        for color in style["accents"][:2]
                    )

                capture("history")
                main_lane, merge_lane = graph_colors("dark", check_edges=True)
                assert min(main_lane, merge_lane) > 50, "Expected two lanes after merge"
                xdo("mousemove", "680", "730", "click", "1")
                capture("details")

                def click(x, y):
                    xdo("mousemove", str(x), str(y), "click", "1")
                    time.sleep(0.5)

                click(93, 744)
                capture("branch")
                assert graph_colors("dark")[1] < merge_lane // 2, "Branch filter failed"
                click(92, 597)
                click(112, 571)
                xdo("type", "retry")
                capture("filtered")
                assert graph_colors("dark")[1] >= merge_lane // 2, "All branches failed"
                click(457, 572)
                xdo("type", "Merge")
                xdo("key", "Return")
                capture("search")
                settings["theme"] = "Ferron Studio Light"
                settings_path.write_text(json.dumps(settings))
                time.sleep(1)
                capture("log-light")
                assert min(graph_colors("light", check_edges=True)) > 50, "Missing light graph"
                assert (project / ".git/HEAD").read_text().strip() == "ref: refs/heads/feature/marketplace-admin"
                quit_ferron()
                assert process.wait(timeout=10) == 0
                return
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
            xdo("mousemove", "82", "706", "click", "1")
            capture("folders")
            xdo("key", "Down", "Down", "Return")
            capture("reveal")
            pixel = frame_pixel_reader(Path("/tmp/Xvfb_screen0").read_bytes())
            assert pixel(290, 111) == bytes.fromhex("548af7")[::-1], "Expected focus on api"
            settings["theme"] = "Ferron Studio Light"
            settings_path.write_text(json.dumps(settings))
            time.sleep(0.8)
            xdo("mousemove", "82", "706", "click", "1")
            capture("folders-light")
            pixel = frame_pixel_reader(Path("/tmp/Xvfb_screen0").read_bytes())
            assert pixel(200, 580) == bytes.fromhex("d5d8de")[::-1], "Expected parent menu"
            xdo("key", "Escape")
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
