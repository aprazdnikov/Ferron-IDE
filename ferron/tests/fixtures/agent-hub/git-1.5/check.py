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
    require(create["operation_id"] == saved["operation_id"] != cmd["operation_id"] == ack["operation_id"])
    require(saved["task"]["revision"] == str(revision) and saved["active"] is None)
    require(q["expected_revision"] == plan["revision"] == cmd["expected_revision"] == str(revision+2))
    require(ack["task"]["revision"] == str(revision+3))
    require(all(x["rules_revision"] == create["rules_revision"] for x in (q, plan, rules, cmd)))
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
    require(ctx["access"] == dict(profile="offline", network=False, approval="ask"))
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
    binding = ["hub.snapshot.v1", plan["preview_id"], method, project, task, plan["revision"],
               rules["rules_revision"], q["action"], q["agent"], "scripted", "offline", None,
               target["repository_id"], mode, "prepared", target["actual_root"], digest(prompt),
               meta, target["branch"], target["sha"]]
    require(proof["snapshot_sha256"] == cmd["snapshot_sha256"] == digest(compact(binding)))
    if method == "tasks.start":
        require(ack["active"] and ack["active"]["task_id"] == task)
    else:
        require(ack.get("active") is None)


negative = json.loads(Path("negative.json").read_text())
for mode in ("shared", "isolated"):
    rows = list(map(json.loads, Path(mode+".jsonl").read_text().splitlines()))
    check(rows, mode)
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
        try:
            check(mutated, mode)
        except (ValidationError, ValueError):
            continue
        raise AssertionError(change)
print("Git 1.5 schemas, examples and negative checks OK")
