"""Offline Linux acceptance: python3 test_update.py DIST OLDER_UPDATER."""

import filecmp
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def main():
    dist = Path(sys.argv[1]).resolve()
    version = Path(__file__).with_name("VERSION").read_text().strip()
    package = f"ferron-{version}-linux-x86_64.tar.gz"
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        subprocess.run(["tar", "-xzf", dist / package, "-C", root], check=True)
        cli = root / "usr/bin/ferron"
        mock = root / "curl"
        mock.write_text("""#!/bin/bash
set -eu
while [[ $1 != --output ]]; do shift; done
base=https://github.com/aprazdnikov/Ferron-IDE/releases
case "$3" in
    "$base/latest/download/ferron-update.json"|"$base/latest/download/ferron-update.sig") ;;
    "$base/download/v$VERSION/$PACKAGE") test "$ALLOW" = yes ;;
    *) exit 1 ;;
esac
cp "$DIST/${3##*/}" "$2"
if [[ "${3##*/}" == "$CORRUPT" ]]; then
    printf '\\000' | dd of="$2" conv=notrunc status=none
fi
""")
        mock.chmod(0o755)

        def run(flag, expected, corrupt=""):
            result = subprocess.run(
                [cli, flag],
                check=False,
                env=dict(
                    os.environ,
                    HOME=directory,
                    PATH=f"{root}:/usr/bin:/bin",
                    DIST=str(dist),
                    PACKAGE=package,
                    VERSION=version,
                    ALLOW="yes" if flag == "--update" else "no",
                    CORRUPT=corrupt,
                ),
                capture_output=True,
                text=True,
            )
            output = result.stdout + result.stderr
            if (result.returncode != 0) != bool(corrupt) or expected not in output:
                raise RuntimeError(output)
            print(expected)

        run("--update", "no newer version")
        shutil.copy2(sys.argv[2], cli.with_name("ferron-update"))
        run("--check-update", f"-> {version}")
        run("--update", "Invalid Ferron update signature", "ferron-update.json")
        run("--update", "Wrong installer checksum", package)
        run("--update", "Verified:")
        if not filecmp.cmp(dist / package, root / "Downloads" / package, shallow=False):
            raise RuntimeError("Downloaded archive differs")


if __name__ == "__main__":
    main()
