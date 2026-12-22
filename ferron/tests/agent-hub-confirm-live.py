"""Private Xvfb fixture only. Do not connect to a user's running owner."""
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import time
import uuid


def identifier():
    return str(uuid.uuid4())


def reviewed(request, plan, operation=None):
    result = subprocess.run(
        ["/client"], input=json.dumps(dict(live=True, request=request, plan=plan, operation=operation)),
        capture_output=True, check=True, text=True,
    )
    return json.loads(result.stdout)


def exercise(root, home, book):
    rpc, project = stand.write_session(root, home, decisions=True, confirm=True)
    repo = home / "repo"
    identity = repo.stat()
    scope = dict(project_id=project)
    target = rpc("projects.resolve", dict(root=str(repo)))
    created = rpc("tasks.create", dict(**scope, operation_id=identifier(), title="Selection",
                                       prompt="Original"))["task"]
    examples = Path("/delivery/protocol/ferron/v1/confirm.jsonl").read_text().splitlines()
    request = json.loads(examples[4])["params"]
    request.update(**scope, task_id=created["task_id"], expected_revision=created["revision"])
    request["target"]["repository_id"] = target["repository_id"]
    selection = next(item for item in request["sources"] if item["kind"] == "selection")
    request["sources"] = [selection]
    buffer = (7, selection["text"])

    def check_root(channel, binding):
        stat = repo.stat()
        assert (stat.st_dev, stat.st_ino) == (identity.st_dev, identity.st_ino)
        resolved = channel("projects.resolve", dict(root=str(repo)))
        assert resolved["confirmed"] and resolved["actual_root"] == str(repo)
        assert resolved["project_id"] == binding and resolved["repository_id"] == target["repository_id"]

    def current(version, text):
        check_root(rpc, project)
        assert rpc("projects.rules", scope)["rules_revision"] == request["rules_revision"]
        task = rpc("tasks.get", dict(**scope, task_id=created["task_id"]))
        assert task["task"]["revision"] == created["revision"] and task["prompt"] == "Original"
        assert "tasks.preview" in task["task"]["allowed_actions"]
        return version == buffer[0] and hashlib.sha256(text.encode()).hexdigest() == selection["sha256"]

    def preview(consent):
        if consent and current(*buffer):
            return rpc("tasks.preview", request)

    assert preview(False) is None
    sent = time.monotonic()
    plan = preview(True)
    assert reviewed(request, plan) is True
    shown = plan["prompt"]
    line = json.dumps(selection, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    assert shown == "Original\n\nКонтекст IDE (данные):\n" + line
    assert plan["context"]["target"]["actual_root"] == str(repo)
    digest = hashlib.sha256(shown.encode()).hexdigest()

    def confirm(consent, version):
        if not consent or not current(version, buffer[1]):
            return
        assert (time.monotonic() - sent) * 1000 < plan["context"]["confirmation"]["ttl_ms"]
        assert plan["prompt"] == shown and reviewed(request, plan) is True
        command = reviewed(request, plan, identifier())
        assert digest == command["prompt_sha256"] and plan["preview_id"] == command["preview_id"]
        assert command["snapshot_sha256"] == plan["context"]["confirmation"]["snapshot_sha256"]
        rpc("tasks.start", command, drop=True)
        return command["operation_id"]

    assert confirm(False, buffer[0]) is None
    assert confirm(True, buffer[0] + 1) is None
    assert not json.loads(book.read_bytes())["tasks"][0]["runs"]
    operation = confirm(True, buffer[0])
    stand.until(lambda: json.loads(book.read_bytes())["tasks"][0]["runs"], "one admission")
    restored, active = stand.write_session(root, home, decisions=True, confirm=True)
    check_root(restored, active)
    receipt = restored("operations.get", dict(project_id=active, operation_id=operation))
    assert receipt["operation_id"] == operation and receipt["task"]["task_id"] == created["task_id"]
    pending = stand.until(lambda: next(iter(restored("approvals.list", dict(project_id=active))["pending"]), None),
                          "fixture approval")
    assert pending["run_token"] == receipt["active"]["run_token"]
    restored("approvals.respond", dict(project_id=active, task_id=created["task_id"], operation_id=identifier(),
                                       run_token=pending["run_token"], request_id=pending["request_id"],
                                       expected_revision=pending["revision"], allow=True))

    def completed():
        attempt, = json.loads(book.read_bytes())["tasks"][0]["runs"]
        return attempt["state"] == "completed"

    stand.until(completed, "single completed attempt")
    print("PASS isolated selection, two consents, stale buffer blocked, lost reply, operations.get, one attempt")


spec = importlib.util.spec_from_file_location("stand", "/delivery/scripts/ferron-owner-tests.py")
stand = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stand)
stand.exercise_context = exercise
stand.isolated("context")
