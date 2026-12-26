"""Create only the disposable local project for the ordinary Ferron / Hub check."""

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workspace", action="store_true", help="omit Git entirely")
    parser.add_argument("--name", default="Заказ с пробелами")
    options = parser.parse_args()
    if (
        not options.name
        or Path(options.name).name != options.name
        or options.name == ".."
    ):
        parser.error("Choose a single project directory name")

    profile = Path(tempfile.mkdtemp(prefix="ferron-working-"))
    root = profile / "A" / options.name
    neighbor = profile / "B" / options.name
    for directory in (root, neighbor):
        directory.mkdir(parents=True)
    (neighbor / "marker").write_text("B\n")
    (root / "quote.py").write_text(
        'from pathlib import Path\namount = int(Path("unit.txt").read_text())\n'
    )
    (root / "unit.txt").write_text("41\n")
    (root / "label.txt").write_text("sum\n")
    (root / "verify_total.py").write_text(
        "from quote import amount\nassert amount == 42\n"
    )
    (root / "notes.txt").write_text("original\n")
    if not options.workspace:

        def git(*arguments):
            subprocess.run(
                [
                    "git",
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "protocol.allow=never",
                    "-c",
                    "protocol.file.allow=always",
                    *arguments,
                ],
                cwd=root,
                check=True,
            )

        git("init", "-q", "-b", "main")
        git("add", ".")
        git(
            "-c",
            "user.name=Local",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Synthetic project",
        )
        git("clone", "-q", "--bare", ".", str(profile / "remote"))
        git("remote", "add", "origin", str(profile / "remote"))
        git("fetch", "-q", "origin")
    (root / "notes.txt").write_text("independent local change\n")
    result = subprocess.run(
        [sys.executable, "-B", "verify_total.py"],
        check=False,
        cwd=root,
        capture_output=True,
    )
    if result.returncode != 1 or not result.stderr.rstrip().endswith(b"AssertionError"):
        raise RuntimeError("Expected the local test to fail its assertion")
    print(root)


if __name__ == "__main__":
    main()
