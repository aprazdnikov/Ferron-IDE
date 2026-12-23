import json
from pathlib import Path
for mode in ("shared", "isolated"):
    create, made, preview, plan, confirm, receipt = map(json.loads, Path(mode+".jsonl").read_text().splitlines())
    for q, r in [(create, made), (preview, plan), (confirm, receipt)]:
        assert q["id"] == r["id"] and q["params"]["project_id"] == r["result"]["project_id"]
    assert create["params"]["git_mode"] == preview["params"]["target"]["mode"] == mode
    assert confirm["method"] == preview["params"]["confirm_method"]
    assert confirm["params"]["snapshot_sha256"] == plan["result"]["context"]["confirmation"]["snapshot_sha256"]
print("Git 1.5 shared and isolated examples OK")
