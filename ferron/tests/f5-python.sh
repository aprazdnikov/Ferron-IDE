#!/bin/sh
set -eu

profile=$(CDPATH= cd "$(dirname "$0")/../profiles/python" && pwd)
project=$(mktemp -d "${TMPDIR:-/tmp}/ferron-python.XXXXXXXX")
cd "$project"
mkdir -p .zed pricing tests
uv venv --python "${PYTHON:-python3}" --no-python-downloads .venv
uv pip install --python .venv/bin/python --only-binary :all: -r "$profile/requirements.txt"
cp "$profile/settings.json" "$profile/tasks.json" "$profile/debug.json" .zed/
.venv/bin/python - <<'PY'
import json
from pathlib import Path
import debugpy

adapter = Path(debugpy.__file__).parent / "adapter"
settings_path = Path(".zed/settings.json")
settings = json.loads(settings_path.read_text())
settings["dap"]["Debugpy"]["binary"] = str(adapter.relative_to(Path.cwd()))
settings_path.write_text(json.dumps(settings, indent=2) + "\n")
PY
touch pricing/__init__.py
cat > pricing/total.py <<'PY'
def total(price: int, count: int) -> int:
    amount = price * count
    return amount
PY
cat > tests/test_total.py <<'PY'
import sys
from pathlib import Path

from pricing.total import total


def test_total() -> None:
    assert Path(sys.prefix) == Path(__file__).resolve().parents[1] / ".venv"
    assert total(7, 6) == 42
PY
.venv/bin/ruff check .
.venv/bin/basedpyright --pythonpath .venv/bin/python pricing tests
.venv/bin/python -m pytest -q
printf '%s\n' "$project"
