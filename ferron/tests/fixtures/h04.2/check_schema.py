"""Validate the shipped IPC 1.3 branch and reject ambiguous confirmations."""
from copy import deepcopy
import json
from pathlib import Path

from jsonschema import Draft202012Validator

v1 = Path(__file__).resolve().parents[2] / "v1"
methods = json.loads((v1 / "schemas.json").read_bytes())["methods"]
frames = list(map(json.loads, (v1 / "confirm.jsonl").read_bytes().splitlines()))


def check(index, method, side, mutations):
    schema = methods[method]["confirm"][side]
    Draft202012Validator.check_schema(schema)
    validator = Draft202012Validator(schema)
    validator.validate(frames[index])
    for path, value in mutations:
        frame = deepcopy(frames[index])
        obj = frame
        *keys, field = path.split(".")
        for key in keys:
            obj = obj[key]
        if value is None:
            del obj[field]
        else:
            obj[field] = value
        assert not validator.is_valid(frame), path


check(4, "tasks.preview", "request", [
    ("params.confirm_method", None), ("params.confirm_method", "queue.enqueue"),
    ("params.sources", []),
])
check(5, "tasks.preview", "response", [
    ("result.context.confirmation", None), ("result.context.confirmation.ttl_ms", 0),
    ("result.context.confirmation.snapshot_sha256", None), ("result.context.confirmation.snapshot_sha256", "bad"),
    ("result.allowed_actions", []), ("result.preview_id", "context:old"),
])
check(6, "tasks.start", "request", [
    ("params.prompt_sha256", None), ("params.prompt_sha256", "F" * 64),
    ("params.snapshot_sha256", None), ("params.snapshot_sha256", "a" * 63),
    ("params.preview_id", "legacy"), ("params.sources", []),
])
print("IPC 1.3 confirmation schemas OK")
