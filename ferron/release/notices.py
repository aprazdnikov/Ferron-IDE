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


def main():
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


if __name__ == "__main__":
    main()
