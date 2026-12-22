"""Validate the shipped IPC 1.3 branch and reject ambiguous confirmations."""
from copy import deepcopy
import json
from pathlib import Path

from jsonschema import Draft202012Validator

v1 = Path(__file__).resolve().parents[2] / "v1"
methods = json.loads((v1 / "schemas.json").read_bytes())["methods"]
frames = list(map(json.loads, (v1 / "confirm.jsonl").read_bytes().splitlines()))


def check(index, method, side, mutations, branch="confirm"):
    schema = methods[method][branch][side]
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

frames = list(map(json.loads, (v1 / "enqueue.jsonl").read_bytes().splitlines()))
check(2, "tasks.preview", "request", [
    ("params.confirm_method", "tasks.start"), ("params.sources", []),
], "enqueue")
check(3, "tasks.preview", "response", [
    ("result.allowed_actions", ["tasks.start"]),
    ("result.context.confirmation.method", "tasks.start"),
    ("result.context.confirmation.snapshot_sha256", None),
], "enqueue")
check(4, "queue.enqueue", "request", [
    ("params.prompt_sha256", None), ("params.snapshot_sha256", "bad"),
    ("params.instructions", "different"), ("params.sources", []),
    ("params.preview_id", "legacy"), ("method", "tasks.start"),
], "enqueue")
check(5, "queue.enqueue", "response", [
    ("result.active", {"task_id": "6", "role": "agent", "run_token": "token"}),
], "enqueue")
print("IPC 1.3 confirmation and enqueue schemas OK")

preview = Draft202012Validator(methods["tasks.preview"]["enqueue"]["response"])
for reason, owner, valid in [
    (None, None, True), ("slots_full", None, True),
    ("workspace_busy", None, True), ("workspace_busy", "5", True),
    (None, "5", False), ("slots_full", "5", False), ("unknown", None, False),
]:
    frame = deepcopy(frames[3])
    frame["result"].update(wait_reason=reason, occupied_by=owner)
    assert preview.is_valid(frame) == valid, (reason, owner)
    if reason is None:
        del frame["result"]["wait_reason"]
        assert preview.is_valid(frame) == valid, ("omitted", owner)
receipt = Draft202012Validator(methods["queue.enqueue"]["enqueue"]["response"])
receipt.validate(frames[5])
receipt.validate(frames[9])
assert frames[5]["result"]["active"] is None and "active" not in frames[9]["result"]
assert frames[5]["result"] == dict(frames[9]["result"], active=None)
print("Queue waiting and receipt variants OK")
