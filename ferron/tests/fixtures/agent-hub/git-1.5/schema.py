"""Generate standalone Git variants from the stable v1 envelopes."""
import json
from pathlib import Path


def generate():
    methods = json.loads(Path("../v1/schemas.json").read_text())["methods"]
    create = methods["tasks.create"]
    draft = create["request"]["$defs"]["Create"]
    draft["additionalProperties"] = False
    mode = {"enum": ["shared", "isolated"]}
    draft["properties"].update(git_mode=mode, rules_revision={"type": "string", "pattern": "^[1-9][0-9]*$"})
    draft["required"] += ["git_mode", "rules_revision"]
    card = create["response"]["$defs"]["Card"]
    card["properties"]["archived"] = {"const": False}
    if "archived" not in card["required"]:
        card["required"].append("archived")
    pairs = {"tasks.create": create, "tasks.start": methods["tasks.start"]["confirm"],
             "queue.enqueue": methods["queue.enqueue"]["enqueue"]}
    for key in ["confirm", "enqueue"]:
        pair = methods["tasks.preview"][key]
        pairs["tasks.preview." + key] = pair
        preview = pair["request"]["$defs"]["ConfirmPreview" if key == "confirm" else "EnqueuePreview"]
        preview.pop("anyOf", None)
        preview["properties"]["sources"]["minItems"] = 1
        target = pair["request"]["$defs"]["Target"]
        target["properties"]["repository_id"]["minLength"] = 1
        target["properties"].update(mode=mode, base={"const": "prepared"})
        result = pair["response"]["$defs"]
        plan = result["ContextPlan"]["properties"]
        result["Context"]["properties"]["access"] = {"const": {"profile": "offline", "network": False, "approval": "ask"}}
        plan["last_run"] = {"type": "null"}
        if key == "confirm":
            plan["wait_reason"] = plan["occupied_by"] = {"type": "null"}
        result["Context"]["properties"]["warnings"]["items"] = {
            "type": "string", "not": {"const": "preview_only"}}
        checkout = result["Checkout"]
        checkout["properties"].update(includes={"type": "null"}, excludes={"const": ["unsaved_buffers"]})
        checkout["required"] += ["branch", "sha", "dirty"]
        checkout["properties"].update(**target["properties"], dirty={"const": False},
                                      branch={"type": "string", "minLength": 1},
                                      sha={"type": "string", "pattern": "^[0-9a-f]{40}([0-9a-f]{24})?$"})
    for pair in pairs.values():
        for part in ["request", "response"]:
            for obj in pair[part]["$defs"].values():
                props = obj.get("properties", {})
                if "run" in props:
                    props["run"]["maximum"] = 2**32 - 1
                if "preview_id" in props:
                    props["preview_id"] = {"type": "string", "pattern": "^context:confirm:git:[0-9a-f-]{36}$"}
                if "task_id" in props:
                    props["task_id"] = {"type": "string", "pattern": "^[1-9][0-9]*$"}
    return {key: {part: item[part] for part in ("request", "response")} for key, item in pairs.items()}


if __name__ == "__main__":
    Path("schemas.json").write_text(json.dumps(generate(), sort_keys=True, indent=2) + "\n")
