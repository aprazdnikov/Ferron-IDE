"""Run with ./ferron/tests/f5-desktop.sh ferron/tests/f5-rainbow.py."""

import json
import math
import os
import subprocess
import tempfile
from pathlib import Path

from f5_desktop import quit_ferron, run_desktop, wait_for, xdo


def contrast(color, background):
    def luminance(rgb):
        channels = [v / 255 for v in rgb]
        return sum(
            weight * (v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4)
            for weight, v in zip((0.2126, 0.7152, 0.0722), channels)
        )

    low, high = sorted((luminance(color), luminance(background)))
    return (high + 0.05) / (low + 0.05)


def bracket_colors(background):
    # Xvfb uses BGRX. Skip the gutter and the empty first line with the cursor.
    data = Path("/tmp/Xvfb_screen0").read_bytes()[-1400 * 960 * 4 :]
    columns = {}
    for y in range(160, 420):
        for x in range(180, 900):
            offset = 4 * (1400 * y + x)
            rgb = data[offset : offset + 3][::-1]
            if math.dist(rgb, background) > 70:
                columns.setdefault(x, []).append(rgb)
    groups = []
    previous = -100
    for x, colors in sorted(columns.items()):
        if x - previous > 10:
            groups.append([])
        groups[-1].extend(colors)
        previous = x
    if len(groups) != 12:
        return None
    # Subpixel antialiasing can affect the dominant shade of a thin glyph.
    return [
        bytes(
            max(channel, key=lambda value: abs(value - base))
            for channel, base in zip(zip(*group), background)
        )
        for group in groups
    ]


def match_colors(background, palette):
    colors = bracket_colors(background)
    if not colors:
        return None
    if all(
        math.dist(actual, expected) < 12 for actual, expected in zip(colors, palette)
    ):
        return colors
    return None


def check(theme, style):
    background = bytes.fromhex(style["editor.background"][1:7])
    syntax = style["syntax"]
    bracket = syntax.get("punctuation.bracket", syntax["punctuation"])
    baseline = [bytes.fromhex(bracket["color"][1:7])] * 12
    profile = Path("ferron/profiles/rainbow")
    home = Path(tempfile.mkdtemp())
    config = home / ".config/ferron"
    config.mkdir(parents=True)
    settings = json.loads((profile / "settings.json").read_text())
    settings.update(
        base_keymap="JetBrains",
        theme=theme,
        buffer_font_size=32,
        enable_language_server=False,
        restore_on_startup="none",
        auto_update=False,
        session={"trust_all_worktrees": True},
    )
    settings_path = config / "settings.json"
    disabled = json.dumps(dict(settings, colorize_brackets=False))
    settings_path.write_text(disabled)
    project = home / "rainbow-test"
    project.mkdir()
    file = project / "nested.py"
    file.write_text("\n\n( [ ( [ ( { } ) ] ) ] )\n")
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
                    "search", "--onlyvisible", "--name", "rainbow-test", check=False
                ),
                "Ferron window",
            )
            xdo("windowfocus", window.splitlines()[0].decode())
            # The first frame can use the editor foreground until syntax parsing completes.
            wait_for(
                lambda: match_colors(background, baseline), f"{theme} syntax ready"
            )
            palette = [
                bytes.fromhex(value[1:])
                for value in settings["theme_overrides"][theme]["accents"]
            ]
            if len(palette) != 6 or len(set(palette)) != 6:
                raise ValueError("Expected six distinct accents")
            settings_path.write_text(json.dumps(settings))
            colors = wait_for(
                lambda: match_colors(background, palette + palette[::-1]),
                f"{theme} paired brackets",
            )
            minimum = min(contrast(c, background) for c in colors)
            if minimum < 4.5:
                raise ValueError(f"{theme} contrast {minimum:.2f}")
            settings_path.write_text(disabled)
            wait_for(lambda: match_colors(background, baseline), f"{theme} disabled")
            print(theme, "six pairs PASS", f"minimum contrast {minimum:.2f}:1")
            quit_ferron()
            if process.wait(timeout=6):
                raise RuntimeError("Ferron exit failed")
        except Exception:
            print(bracket_colors(background), log.read_text(errors="replace")[-600:])
            raise
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=4)


def main():
    themes = json.loads(Path("assets/themes/one/one.json").read_text())["themes"]
    themes.extend(
        json.loads(Path("assets/themes/ferron/ferron.json").read_text())["themes"]
    )
    for name in ("One Dark", "One Light", "Ferron Studio Light", "Ferron Studio Dark"):
        theme = next(item for item in themes if item["name"] == name)
        check(name, theme["style"])


if __name__ == "__main__":
    run_desktop(main)
