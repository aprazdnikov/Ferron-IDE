import json
from pathlib import Path
from jsonschema import Draft202012Validator as Validator
schema = json.loads(Path("schemas.json").read_text())
for method in schema.values():
    for part in method.values():
        Validator.check_schema(part)
rows = list(map(json.loads, Path("shared.jsonl").read_text().splitlines()))
for req, rep in zip(rows[::2], rows[1::2], strict=True):
    assert req["id"] == rep["id"]
    for part, frame in (("params", req), ("result", rep)):
        Validator(schema[req["method"]][part]).validate(frame[part])
for bad in json.loads(Path("negative.json").read_text()):
    assert not Validator(schema[bad["method"]]["params"]).is_valid(bad["params"])
print("Git 1.4 schemas and examples OK")
