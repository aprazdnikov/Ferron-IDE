"""Run only in the isolated desktop fixture with a disposable profile."""
import importlib.util
import json
import os
import socket
import subprocess
import uuid


def identifier():
    return str(uuid.uuid4())


def exercise(root, home, book):
    rpc, project = stand.write_session(root, home, decisions=True, confirm=True)
    assert rpc.enqueue
    scope = dict(project_id=project)
    repo = home / "repo"
    identity = repo.stat()

    def create(title):
        task = rpc("tasks.create", dict(**scope, operation_id=identifier(), title=title, prompt="Original"))["task"]
        return dict(**scope, task_id=task["task_id"], expected_revision=task["revision"])

    blocker = create("Blocker")
    plan = rpc("tasks.preview", blocker)
    rpc("tasks.start", dict(**blocker, operation_id=identifier(), preview_id=plan["preview_id"],
                            rules_revision=plan["rules_revision"]))
    pending = stand.until(lambda: next(iter(rpc("approvals.list", scope)["pending"]), None), "occupied")
    task = create("Queued")
    request = stand.confirmation_query(rpc, home, task)
    selection = next(item for item in request["sources"] if item["kind"] == "selection")
    request["sources"] = [selection]
    rpc("tasks.preview", request, expected="busy")
    assert not rpc("queue.list", scope)["queue"]
    del request["confirm_method"]
    operation = identifier()
    writes = []
    previews = []
    handshake = []

    def reject(settings, replies, methods):
        data = "".join(json.dumps(item) + "\n" for item in [settings, *replies])
        result = subprocess.run(["/client"], input=data, text=True, capture_output=True, timeout=5)
        assert result.returncode == 1 and "Protocol(" in result.stderr, result.stderr
        assert [json.loads(row)["method"] for row in result.stdout.splitlines()] == methods

    def drive(consent=False, recover=False):
        assert repo.resolve() == repo and os.path.samestat(identity, repo.stat())
        bind = dict(root=str(repo), binding_id=rpc.binding, operation_id=identifier())
        with socket.socket(socket.AF_UNIX) as channel, subprocess.Popen(
            ["/client"], stdin=subprocess.PIPE, stdout=subprocess.PIPE
        ) as process:
            channel.settimeout(8)
            channel.connect(str(home / "data/agent-hub/run/ferron.sock"))
            stream = channel.makefile("rb")

            def send(payload):
                process.stdin.write(json.dumps(payload).encode() + b"\n")
                process.stdin.flush()

            settings = dict(bind=bind, repository=request["target"]["repository_id"], operation=operation,
                            device=identity.st_dev, inode=identity.st_ino,
                            recover=recover, preview=None if recover else request)
            send(settings)
            methods = []
            for line in process.stdout:
                frame = json.loads(line)
                if "review" in frame:
                    plan = frame["review"]
                    assert plan["preview_id"] not in previews
                    previews.append(plan["preview_id"])
                    assert plan["allowed_actions"] == ["queue.enqueue"]
                    assert plan["wait_reason"] == "workspace_busy"
                    assert plan.get("occupied_by") in (None, blocker["task_id"])
                    text = json.dumps(selection, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
                    assert plan["prompt"] == "Original\n\nКонтекст IDE (данные):\n" + text
                    assert plan["context"]["target"]["actual_root"] == str(repo)
                    send(consent)
                    continue
                if "receipt" in frame:
                    assert recover and methods[-1] == "operations.get"
                    assert process.wait(timeout=5) == 0
                    return frame["receipt"]
                method = frame["method"]
                methods.append(method)
                if method in ("tasks.preview", "operations.get"):
                    assert "events.subscribe" in methods
                assert method != "tasks.start"
                if method == "queue.enqueue":
                    assert consent and frame["params"]["operation_id"] == operation
                    writes.append(frame)
                print(json.dumps(frame if method != "access.bind" else dict(method=method)))
                channel.sendall(line)
                while True:
                    data = stream.readline()
                    response = json.loads(data)
                    if method != "access.bind":
                        print(json.dumps(response))
                    matched = response.get("id") == frame["id"]
                    if matched and not consent and not recover and method in ("system.hello", "access.bind"):
                        handshake.append(response)
                    if matched and method == "queue.enqueue":
                        process.stdin.close()
                        assert json.loads(process.stdout.readline()) == {"lost": True}
                        assert process.wait(timeout=5) == 0
                        return response["result"]
                    process.stdin.write(data)
                    process.stdin.flush()
                    if matched:
                        break
            assert not consent and not recover and process.wait(timeout=5) == 0

            return settings

    settings = drive()
    hello, grant = handshake
    reject(dict(settings, inode=0), [], [])
    for missing in ("context", "context.snapshot", "context.confirm", "context.enqueue", "tasks.write", "tasks.read"):
        capabilities = [name for name in hello["result"]["capabilities"] if name != missing]
        reject(settings, [dict(hello, result=dict(hello["result"], capabilities=capabilities))], ["system.hello"])
    reject(settings, [hello, dict(grant, result=dict(grant["result"], actions=["tasks.read"]))],
           ["system.hello", "access.bind"])
    print("PASS simulated mismatched directory, missing capabilities and read-only grant")
    assert len(previews) == 1 and not writes and not rpc("queue.list", scope)["queue"]
    receipt = drive(consent=True)
    recovered = drive(recover=True)
    assert len(previews) == 2 and len(writes) == 1
    assert receipt["operation_id"] == recovered["operation_id"] == operation
    assert receipt["task"] == recovered["task"] and receipt["task"]["task_id"] == task["task_id"]
    assert not receipt.get("active") and not recovered.get("active")
    row, = rpc("queue.list", scope)["queue"]
    print(json.dumps(row))
    assert row["task_id"] == task["task_id"] and row["state"] == "waiting"
    rpc("queue.dequeue", dict(**scope, task_id=task["task_id"], operation_id=identifier(),
                              expected_revision=receipt["task"]["revision"]))
    rpc("approvals.respond", dict(**scope, task_id=blocker["task_id"], operation_id=identifier(),
                                  run_token=pending["run_token"], request_id=pending["request_id"],
                                  expected_revision=pending["revision"], allow=True))
    assert not next(item for item in json.loads(book.read_bytes())["tasks"] if str(item["id"]) == task["task_id"])["runs"]
    print("PASS busy, cancel, method swap, one enqueue, lost reply, operations.get, zero queued attempts")


spec = importlib.util.spec_from_file_location("stand", "/delivery/scripts/ferron-owner-tests.py")
stand = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stand)
stand.exercise_context = exercise
stand.isolated("context")
