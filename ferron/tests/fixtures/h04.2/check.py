"""Structural checks for proposed exchanges only. No connection or execution."""
import hashlib
import json
from pathlib import Path

root = Path(__file__).resolve().parent


entries = (root / "SHA256SUMS").read_text().splitlines()
listed = [line.split("  ", 1)[1] for line in entries]
expected = {p.name for p in root.iterdir() if p.suffix in {".jsonl", ".md", ".py", ".json"}}
assert len(listed) == len(expected) and set(listed) == expected, "incomplete draft manifest"
for line in entries:
    digest, filename = line.split("  ", 1)
    assert hashlib.sha256((root / filename).read_bytes()).hexdigest() == digest, filename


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
assert swap[5]["result"]["prompt"].endswith(json.dumps(swap[4]["params"]["sources"][-1],ensure_ascii=False,sort_keys=True,separators=(",",":")))


def snapshot(q, plan):
    ctx = plan["context"]
    binding = ["hub.snapshot.v1", plan["preview_id"], ctx["confirmation"]["method"],
               q["project_id"], q["task_id"], q["expected_revision"], q["rules_revision"],
               q["action"], q["agent"], *[q["options"].get(k) for k in ("model", "mode", "effort")],
               *[q["target"][k] for k in ("repository_id", "mode", "base")],
               ctx["target"]["actual_root"], ctx["prompt_sha256"],
               [[s[k] for k in ("index", "kind", "sha256", "disk")] for s in ctx["sources"]]]
    return hashlib.sha256(json.dumps(binding, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()


for name in ("start", "enqueue", "stale_result", "stale_rules", "swapped", "disk"):
    frames = read(name)
    for req, res in zip(frames[::2], frames[1::2]):
        reply = res.get("result", {})
        if "confirmation" in reply.get("context", {}):
            assert snapshot(req["params"], reply) == reply["context"]["confirmation"]["snapshot_sha256"]
disk = read("disk")
assert disk[1]["result"]["prompt"] == disk[3]["result"]["prompt"]
for i, status in enumerate(("matches", "differs")):
    shown, other = disk[1 + i * 2]["result"], disk[3 - i * 2]["result"]
    body = disk[4 + i * 2]["params"]
    assert shown["context"]["sources"][0]["disk"] == status
    assert body["preview_id"] == other["preview_id"]
    assert body["snapshot_sha256"] == shown["context"]["confirmation"]["snapshot_sha256"]
    assert body["snapshot_sha256"] != other["context"]["confirmation"]["snapshot_sha256"]
    assert disk[5 + i * 2]["error"]["data"]["kind"] == "stale_result"
flow = read("queue-lifecycle")
assert {"context.enqueue", "context.snapshot", "context.confirm"} <= set(flow[1]["result"]["capabilities"])
assert flow[2:6] == read("enqueue")[2:6]
assert flow[4]["params"] == flow[8]["params"]
assert flow[5]["result"] == flow[9]["result"]
assert flow[7]["result"]["queue"][0]["state"] == "waiting"
assert flow[11]["result"] == read("enqueue")[7]["result"]
plan = flow[3]["result"]
proof = plan["context"]["confirmation"]
assert proof["snapshot_sha256"] == flow[4]["params"]["snapshot_sha256"]
proof["method"] = "tasks.start"
assert snapshot(flow[2]["params"], plan) != proof["snapshot_sha256"]
print("10 exchanges OK")
