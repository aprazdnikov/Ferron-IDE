"""Structural checks for proposed exchanges only. No connection or execution."""
import hashlib
import json
from pathlib import Path

root = Path(__file__).resolve().parent


def read(name):
    lines = (root / (name + ".jsonl")).read_bytes().splitlines()
    assert all(len(line) <= 1048576 for line in lines)
    frames = list(map(json.loads, lines))
    assert len(frames) % 2 == 0
    for req, res in zip(frames[::2], frames[1::2]):
        assert req["id"] == res["id"] and req["jsonrpc"] == res["jsonrpc"] == "2.0"
        assert "method" in req and ("error" in res) != ("result" in res)
    return frames


assert "context.confirm" in read("hello")[1]["result"]["capabilities"]
tokens = set()
for name in ("start", "enqueue", "stale_result", "stale_rules"):
    rules, policy, request, response, confirm, result, *rest = read(name)
    q, plan, body = request["params"], response["result"], confirm["params"]
    context = plan["context"]
    method = confirm["method"]
    assert q["confirm_method"] == method == context["confirmation"]["method"]
    assert context["confirmation"]["ttl_ms"] == 300000
    assert plan["allowed_actions"] == [method] and "preview_only" not in context["warnings"]
    assert context["rules"] == policy["result"]
    for field in ("project_id", "task_id", "rules_revision"):
        assert body[field] == q[field] == plan[field]
    assert body["expected_revision"] == q["expected_revision"] == plan["revision"]
    assert body["prompt_sha256"] == context["prompt_sha256"]
    token = plan["preview_id"]
    assert token.startswith("context:confirm:") and token == body["preview_id"] and token not in tokens
    tokens.add(token)
    prompt = plan["prompt"].encode()
    assert len(prompt) == context["prompt_bytes"] <= 16384
    assert hashlib.sha256(prompt).hexdigest() == context["prompt_sha256"]
    lines = [json.dumps(s, ensure_ascii=False, sort_keys=True, separators=(",", ":")) for s in q["sources"]]
    assert plan["prompt"].endswith("\n\nКонтекст IDE (данные):\n" + "\n".join(lines))
    if name.startswith("stale"):
        assert result["error"]["data"]["kind"] == name
        continue
    receipt = result["result"]
    assert receipt["operation_id"] == body["operation_id"]
    if name == "start":
        assert receipt == rest[1]["result"] == rest[3]["result"]
        assert rest[2]["params"] == body and rest[4]["params"]["operation_id"] != body["operation_id"]
        assert rest[5]["error"]["data"]["kind"] == "stale_result"
    else:
        assert receipt["active"] is None
        row, = rest[1]["result"]["queue"]
        assert row == {"task_id": body["task_id"], "state": "paused", "reason": "stale_rules"}
old = read("legacy")
assert "context.confirm" not in old[1]["result"]["capabilities"]
assert "preview_only" in old[5]["result"]["context"]["warnings"]
assert old[5]["result"]["allowed_actions"] == []
assert old[-1]["error"]["data"]["kind"] == "stale_result"
swap = read("swapped")
assert swap[3]["result"]["preview_id"] != swap[5]["result"]["preview_id"]
assert swap[6]["params"]["preview_id"] == swap[5]["result"]["preview_id"]
assert swap[6]["params"]["prompt_sha256"] != swap[5]["result"]["context"]["prompt_sha256"]
assert swap[8]["method"] == "queue.enqueue"
restart = read("restart")
assert restart[9]["result"] == restart[11]["result"] == dict(read("start")[5]["result"], project_id="p2")
assert [x["error"]["data"]["kind"] for x in restart[13::2]] == ["operation_conflict","outcome_unknown","stale_result"]
print("8 exchanges OK")
assert swap[5]["result"]["prompt"].endswith(json.dumps(swap[4]["params"]["sources"][-1],ensure_ascii=False,sort_keys=True,separators=(",",":")))
