"""Collect notices from the same SDK and checkout used for packaging."""

import os
import sys
from pathlib import Path


def webrtc_license(build):
    custom = os.getenv("LK_CUSTOM_WEBRTC")
    if custom:
        return Path(custom) / "LICENSE.md"
    candidates = list(build.glob("build/webrtc-sys*/**/out/webrtc-*/*/LICENSE.md"))
    if not candidates or len({path.read_bytes() for path in candidates}) != 1:
        raise ValueError("Missing or ambiguous WebRTC notice. Set LK_CUSTOM_WEBRTC.")
    return candidates[0]


ROOT = Path(__file__).resolve().parents[2]
ATTRIBUTIONS = {
    "Agent Hub client SDK": ROOT / "vendor/agent-hub/LICENSE",
    "AccessKit Unix and AT-SPI adapters": ROOT / "vendor/accesskit-unix/LICENSE-MIT",
    "AT-SPI": ROOT / "ferron/release/attribution/atspi-LICENSE",
    "sad-chrono": ROOT / "ferron/release/attribution/sad-chrono-NOTICE",
    "grovedb-bincode": ROOT / "ferron/release/attribution/grovedb-bincode-LICENSE",
    "async-dispatcher": ROOT / "vendor/async-dispatcher/LICENSE",
    "env_logger": ROOT / "vendor/env_logger/LICENSE-MIT",
    "gh-workflow": ROOT / "vendor/gh-workflow/LICENSE",
    "merge_derive": ROOT / "vendor/merge_derive/LICENSE-MIT",
    "zed-reqwest": ROOT / "vendor/zed-reqwest/LICENSE-MIT",
    "zeromq": ROOT / "vendor/zeromq/LICENSE.md",
    "sqlx-sqlite": ROOT / "vendor/sqlx-sqlite/LICENSE-MIT",
}


def verify(directory):
    notice = (directory / "NOTICE.md").read_bytes()
    for name, path in ATTRIBUTIONS.items():
        text = path.read_bytes()
        if not text.strip() or name.encode() + b"\n" + text not in notice:
            raise ValueError(f"Missing attribution for {name}")
    for file in ("LICENSE-GPL", "LICENSE-APACHE"):
        if (directory / file).read_bytes() != (ROOT / file).read_bytes():
            raise ValueError(f"Changed {file}")
    for file in ("licenses.md", "updater-licenses.md"):
        text = (directory / file).read_text(encoding="utf-8")
        if "##### Used by:" not in text or "Permission is hereby granted" not in text:
            raise ValueError(f"Missing dependency notices in {file}")


def main():
    if len(sys.argv) == 3 and sys.argv[1] == "--verify":
        verify(Path(sys.argv[2]))
        return
    directory = Path(__file__).resolve().parent
    root = directory.parents[1]
    build = Path(sys.argv[1])
    output = Path(sys.argv[2])
    sources = [
        root / "ferron/NOTICE.md",
        root / "assets/fonts/ibm-plex-sans/license.txt",
        root / "assets/fonts/lilex/OFL.txt",
        webrtc_license(build),
    ]
    if sys.platform == "win32":
        sources.append(directory / "ConPTY-LICENSE")
    with output.open("wb") as stream:
        for path in sources:
            content = path.read_bytes()
            if not content.strip():
                raise ValueError(f"Empty notice: {path}")
            stream.write(content)
            stream.write(b"\n\n")
        for name, path in ATTRIBUTIONS.items():
            stream.write(name.encode() + b"\n" + path.read_bytes() + b"\n")


if __name__ == "__main__":
    main()
