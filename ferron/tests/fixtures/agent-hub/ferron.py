"""Standalone offline fixture. Run with python3 -I inside a fresh profile/repo."""
import os
from pathlib import Path
import sys
import time

profile = Path(os.environ["FERRON_TEST_PROFILE"]).resolve(strict=True)
repo = profile / "repo"
target = repo / "sample.txt"
if (Path.cwd().resolve(strict=True) != repo or profile != Path.home().resolve()
        or repo.is_symlink() or target.is_symlink()
        or target.stat().st_nlink != 1 or target.read_bytes() != b"before\n"):
    sys.exit("invalid test profile")
code = int(sys.argv[1])
(profile / "started").touch(exist_ok=False)
print("fixture-start", flush=True)
deadline = time.monotonic() + 30
while not (profile / "release").is_file():
    if time.monotonic() >= deadline:
        sys.exit("barrier timeout")
    time.sleep(0.01)
for prompt, expected in [("question: edit?", "yes"), ("permission: sample.txt", "allow")]:
    print(prompt, flush=True)
    if input() != expected:
        code = 3
        break
else:
    target.write_bytes(b"after\n")
(profile / "finished").touch(exist_ok=False)
sys.exit(code)
