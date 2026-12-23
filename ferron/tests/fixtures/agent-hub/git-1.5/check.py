"""Check both wire envelopes and correlations across each prepared exchange."""
import copy
import hashlib
import json
from pathlib import Path
import runpy
import uuid

from jsonschema import Draft202012Validator as Validator, FormatChecker, ValidationError


def require(condition):
    if not condition:
        raise ValueError("Inconsistent Git exchange")


def counter(value):
    # Counter is serialized as decimal text but decoded into a Rust u64.
    require(value.isascii() and value.isdecimal() and int(value) < 2**64)
    return int(value)


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def compact(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


schemas = json.loads(Path("schemas.json").read_text())
require(schemas == runpy.run_path("schema.py")["generate"]())
for pair in schemas.values():
    for schema in pair.values():
        Validator.check_schema(schema)


def check(rows, mode):
    method = "tasks.start" if mode == "shared" else "queue.enqueue"
    preview = "tasks.preview.confirm" if method == "tasks.start" else "tasks.preview.enqueue"
    for index, name in enumerate(["tasks.create", preview, method]):
        req, rep = rows[2*index:2*index+2]
        for part, frame in (("request", req), ("response", rep)):
            Validator(schemas[name][part], format_checker=FormatChecker()).validate(frame)
        require(req["id"] == rep["id"])
    create, q, cmd = [row["params"] for row in rows[::2]]
    saved, plan, ack = [row["result"] for row in rows[1::2]]
    project = create["project_id"]
    task = saved["task"]["task_id"]
    ctx = plan["context"]
    proof = ctx["confirmation"]
    rules, target = ctx["rules"], ctx["target"]
    revision = 1 if mode == "shared" else 2
    require(project and all(x["project_id"] == project for x in (saved, q, plan, cmd, ack, rules)))
    require(all(x["task_id"] == task for x in (q, plan, cmd, ack["task"])))
    created, stored, confirmed, received = (
        uuid.UUID(frame["operation_id"]) for frame in (create, saved, cmd, ack))
    require(created == stored != confirmed == received)
    require(not saved["task"]["archived"])
    require(target.get("includes") is None and target["excludes"] == ["unsaved_buffers"])
    require("preview_only" not in ctx["warnings"] and plan.get("last_run") is None)
    reason, owner = plan.get("wait_reason"), plan.get("occupied_by")
    require((reason is None and owner is None) or
            (method == "queue.enqueue" and
             (reason == "workspace_busy" or (reason == "slots_full" and owner is None))))
    require(counter(saved["task"]["revision"]) == revision and saved["active"] is None)
    require(counter(q["expected_revision"]) == counter(plan["revision"]) == counter(cmd["expected_revision"]) == revision+2)
    require(counter(ack["task"]["revision"]) == revision+3)
    require(all(counter(x["rules_revision"]) == counter(create["rules_revision"]) for x in (q, plan, rules, cmd)))
    require(q["confirm_method"] == proof["method"] == method and plan["allowed_actions"] == [method])
    require(cmd["preview_id"] == plan["preview_id"])
    uuid.UUID(cmd["preview_id"].split(":")[-1])
    require(create["git_mode"] == q["target"]["mode"] == target["mode"] == mode)
    require(q["target"]["repository_id"] == target["repository_id"])
    require(target["actual_root"] == "/tmp/demo/repo" + ("/.agent-hub-worktrees/" + task if mode == "isolated" else ""))
    require(target["branch"] == "review/task-" + task and plan["base"] == "prepared")
    require(rules["git"] == {"remote": "origin", "base": "main"} and not rules["enabled"]
            and not rules["isolate_new_tasks"] and rules["workflow"] is None)
    require(q["agent"] == plan["agent"] == "fixture" and q["action"] == "start")
    require(q["options"] == ctx["options"] == dict(model="scripted", mode="offline", effort=None))
    require(plan["model"] == "scripted" and plan["policy"] == "offline" and plan["provider"] is None)
    require(ctx["access"]["network"] is False)
    require(ctx["verification"] == dict(mode="disabled", checks=[], reviewer=None))
    require("unsaved_context" in ctx["warnings"] and any(src["unsaved"] for src in q["sources"]))
    meta = []
    for i, (src, info) in enumerate(zip(q["sources"], ctx["sources"], strict=True)):
        require(info["index"] == i and info["kind"] == src["kind"])
        require(info["sha256"] == src["sha256"] == digest(src["text"]))
        meta.append([i, src["kind"], src["sha256"], info["disk"]])
    require(ctx["sources_bytes"] == sum(len(s["text"].encode()) for s in q["sources"]))
    prompt = (f'Правила проекта · редакция {rules["rules_revision"]}: выключены\n'
              'Подготовка Git обязательна: origin/main\n\n' + create["prompt"] +
              '\n\nКонтекст IDE (данные):\n' + '\n'.join(map(compact, q["sources"])))
    require(plan["prompt"] == prompt and ctx["prompt_bytes"] == len(prompt.encode()))
    require(cmd["prompt_sha256"] == ctx["prompt_sha256"] == digest(prompt))
    binding = ["hub.snapshot.v1", plan["preview_id"], method, project, task, str(counter(q["expected_revision"])),
               str(counter(q["rules_revision"])), q["action"], q["agent"], "scripted", "offline", None,
               target["repository_id"], mode, "prepared", target["actual_root"], digest(prompt),
               meta, target["branch"], target["sha"]]
    require(proof["snapshot_sha256"] == cmd["snapshot_sha256"] == digest(compact(binding)))
    if method == "tasks.start":
        require(ack["active"] and ack["active"]["task_id"] == task)
    else:
        require(ack.get("active") is None)


def reject(rows, mode, label):
    try:
        check(rows, mode)
    except (ValidationError, ValueError):
        return
    raise AssertionError(label)


require(counter(str(2**64 - 1)) == 2**64 - 1)
try:
    counter(str(2**64))
except ValueError:
    pass
else:
    raise AssertionError("overflow")


negative = json.loads(Path("negative.json").read_text())
for mode in ("shared", "isolated"):
    rows = list(map(json.loads, Path(mode+".jsonl").read_text().splitlines()))
    check(rows, mode)
    padded = copy.deepcopy(rows)
    padded[3]["result"]["revision"] = "0" + rows[3]["result"]["revision"]
    check(padded, mode)
    if mode == "shared":
        overflow = copy.deepcopy(rows)
        overflow[5]["result"]["active"]["run"] = 2**32
        reject(overflow, mode, "run overflow")
    for change in negative:
        mutated = copy.deepcopy(rows)
        path = change["path"].split(".")
        obj = mutated[int(path[0])]
        for field in path[1:-1]:
            obj = obj[field]
        if "value" in change:
            obj[path[-1]] = change["value"]
        else:
            del obj[path[-1]]
        reject(mutated, mode, change)

    changed = copy.deepcopy(rows)
    op = "00000000-0000-4000-8000-0000000000ab"
    changed[0]["params"]["operation_id"] = changed[1]["result"]["operation_id"] = op
    changed[4]["params"]["operation_id"] = changed[5]["result"]["operation_id"] = op.upper()
    reject(changed, mode, "duplicate operation UUID")

    for reason, owner in [("workspace_busy", None), ("workspace_busy", "3"),
                          ("slots_full", None), ("slots_full", "3"), (None, "3")]:
        changed = copy.deepcopy(rows)
        changed[3]["result"].update(wait_reason=reason, occupied_by=owner)
        if mode == "isolated" and (reason == "workspace_busy" or (reason == "slots_full" and not owner)):
            check(changed, mode)
        else:
            reject(changed, mode, (reason, owner))
print("Git 1.5 schemas, examples and negative checks OK")
