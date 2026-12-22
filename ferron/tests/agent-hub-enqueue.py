"""Run only in the isolated desktop fixture with a disposable profile."""
import importlib.util
import json
import os
import signal
import socket
import time
import subprocess
import uuid


def identifier():
    return str(uuid.uuid4())


def exercise(root, home, book, mode, restart):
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
    lose_reply = mode in ("lost", "restart") or mode.startswith("lost-")
    transition = mode.removeprefix("lost-")
    def release():
        rpc("approvals.respond", dict(**scope, task_id=blocker["task_id"], operation_id=identifier(),
                                      run_token=pending["run_token"], request_id=pending["request_id"],
                                      expected_revision=pending["revision"], allow=True))

    def runs():
        return next(item for item in json.loads(book.read_bytes())["tasks"] if str(item["id"]) == task["task_id"])["runs"]

    writes = []
    previews = []
    handshake = []
    repository = request["target"]["repository_id"]
    delivered = []
    lookups = []


    def reject(settings, replies, methods):
        data = "".join(json.dumps(item) + "\n" for item in [settings, *replies])
        result = subprocess.run(["/client"], input=data, text=True, capture_output=True, timeout=5)
        assert result.returncode == 1 and "Protocol(" in result.stderr, result.stderr
        assert [frame["method"] for frame in map(json.loads, result.stdout.splitlines()) if "method" in frame] == methods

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

            settings = dict(bind=bind, repository=repository, operation=operation,
                            task=task["task_id"], revision=task["expected_revision"],
                            device=identity.st_dev, inode=identity.st_ino,
                            recover=recover, preview=None if recover else request)
            if recover:
                reject(dict(settings, inode=0), [], [])
                reject(settings, [handshake[0], dict(handshake[1], result=dict(
                    handshake[1]["result"], actions=["tasks.read"]))], ["system.hello", "access.bind"])
            send(settings)
            replies = []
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
                    replies.append(consent)
                    continue
                if "receipt" in frame:
                    observation = frame["observation"]
                    assert observation["status"] == (transition if transition in ("started", "removed", "refresh") else "queued"), observation
                    if observation["status"] == "queued":
                        row = observation["row"]
                        assert row["state"] == ("paused" if mode == "restart" and recover else "waiting")
                        assert row["reason"] == ("stale_result" if mode == "restart" and recover else "workspace_busy")
                    print(json.dumps(frame))
                    assert process.wait(timeout=5) == 0
                    return frame["receipt"]
                method = frame["method"]
                methods.append(method)
                if method in ("tasks.preview", "operations.get"):
                    assert "events.subscribe" in methods
                assert method not in ("tasks.start", "queue.resume")
                if method == "operations.get":
                    assert recover and frame["params"] == dict(project_id=project, operation_id=operation)
                    lookups.append(operation)
                if method == "queue.enqueue":
                    assert consent and frame["params"]["operation_id"] == operation
                    writes.append(frame)
                print(json.dumps(frame if method != "access.bind" else dict(method=method)))
                if method == "queue.list":
                    if transition == "removed":
                        rpc("queue.dequeue", dict(**scope, task_id=task["task_id"], operation_id=identifier(),
                                                  expected_revision=delivered[0]["task"]["revision"]))
                    elif transition == "started":
                        release()
                        stand.until(runs, "target attempt")
                    elif transition == "refresh":
                        process.stdin.close()
                        continue
                channel.sendall(line)
                while True:
                    data = stream.readline()
                    response = json.loads(data)
                    if method != "access.bind":
                        print(json.dumps(response))
                    matched = response.get("id") == frame["id"]
                    if matched and not consent and not recover and method in ("system.hello", "access.bind"):
                        handshake.append(response)
                    if matched and method in ("queue.enqueue", "operations.get"):
                        original = response["result"]
                        for change in (dict(operation_id=identifier()), dict(project_id=identifier()),
                                       dict(task=dict(original["task"], task_id="other")),
                                       dict(task=dict(original["task"], revision=task["expected_revision"]))):
                            reject(settings, [*replies, dict(response, result=dict(original, **change))], methods)
                        print("PASS offline receipt substitutions", method)
                    replies.append(response)
                    if matched and method == "queue.enqueue":
                        delivered.append(response["result"])
                    if matched and method == "queue.enqueue" and lose_reply:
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
    assert len(previews) == 2 and len(writes) == len(delivered) == 1
    assert receipt["operation_id"] == operation and not receipt.get("active")
    assert receipt["task"]["task_id"] == task["task_id"]
    assert int(receipt["task"]["revision"]) == int(task["expected_revision"]) + 1
    assert receipt["project_id"] == project
    def waiting():
        rows = rpc("queue.list", scope)["queue"]
        event = rpc.last_event
        return rows and event and event["queue"] == rows and rows[0]

    if lose_reply or mode == "success":
        row = stand.until(waiting, "waiting row in list and subscription")
        assert row["task_id"] == task["task_id"] and row["state"] == "waiting"
        print(json.dumps(dict(event=rpc.last_event["queue"], listed=row)))
    if mode == "restart":
        restart()
        rpc, current = stand.write_session(root, home, confirm=True)
        resolved = rpc("projects.resolve", dict(root=str(repo)))
        assert resolved["confirmed"] and resolved["actual_root"] == str(repo)
        assert current == resolved["project_id"] != project
        assert resolved["repository_id"] != repository
        print(json.dumps(dict(old_project=project, old_repository=repository, new_project=current,
                              new_repository=resolved["repository_id"], device=identity.st_dev, inode=identity.st_ino)))
        project, repository = current, resolved["repository_id"]
        scope = dict(project_id=project)
    if lose_reply:
        recovered = drive(recover=True)
        assert recovered == dict(receipt, project_id=project)
        assert lookups == [operation]
    else:
        assert not lookups
        assert receipt == delivered[0]
    if transition in ("removed", "started", "refresh"):
        assert rpc("operations.get", dict(**scope, operation_id=operation)) == receipt
        assert len(writes) == 1 and len(runs()) == int(transition == "started")
        print("PASS", mode, operation, "one enqueue, attempts", len(runs()), "client lookups", len(lookups), "observer lookups 1")
        return
    row, = rpc("queue.list", scope)["queue"]
    card = rpc("tasks.get", dict(**scope, task_id=task["task_id"]))["task"]
    target = dict(**scope, task_id=task["task_id"], expected_revision=card["revision"])
    if mode == "restart":
        assert row["state"] == "paused" and row["reason"] == "stale_result"
        rpc("tasks.preview", dict(**target, action="queue.resume"), expected="busy")
        print("PASS queue.resume preview refused: busy")
    removal = rpc("queue.dequeue", dict(**target, operation_id=identifier()))
    print(json.dumps(dict(dequeued=removal)))
    assert not rpc("queue.list", scope)["queue"]
    if mode != "restart":
        rpc("approvals.respond", dict(**scope, task_id=blocker["task_id"], operation_id=identifier(),
                                      run_token=pending["run_token"], request_id=pending["request_id"],
                                      expected_revision=pending["revision"], allow=True))
    assert not next(item for item in json.loads(book.read_bytes())["tasks"] if str(item["id"]) == task["task_id"])["runs"]
    assert len(writes) == 1
    print("PASS", mode, operation, "one enqueue, zero queued attempts, lookups", len(lookups))


def run(root, mode):
    home = root / "fixture"
    stand.fixture.prepare(home, "run")
    env = stand.fixture.environment(home, "run")
    del env["AGENT_HUB_FIXTURE"]
    pid = desktop = None

    def close():
        if desktop and desktop.poll() is None:
            stand.click(680, 24)
            desktop.wait(timeout=6)
        if pid and not stand.gone(pid):
            os.kill(pid, signal.SIGKILL)
            stand.until(lambda: stand.gone(pid), "owner exit")

    def restart():
        nonlocal pid, desktop
        close()
        pid = int(subprocess.check_output([stand.binary, "--start-service"], cwd=home, env=env, timeout=10))
        desktop = subprocess.Popen([stand.binary], cwd=home, env=env)
        def window():
            return subprocess.run(["xdotool", "search", "--onlyvisible", "--name", f"isolated {pid}$"],
                                  capture_output=True, timeout=3).stdout.strip()
        window_id = stand.until(window, "owner window").decode()
        assert int(stand.x("getwindowpid", window_id)) == desktop.pid
        stand.x("windowsize", window_id, 960, 880, "windowfocus", window_id)
        time.sleep(0.85)

    try:
        restart()
        exercise(root, home, home / "data/agent-hub/topics.tasks.json", mode, restart)
    finally:
        close()


spec = importlib.util.spec_from_file_location("stand", "/delivery/scripts/ferron-owner-tests.py")
stand = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stand)
stand.run = run
for scenario in ("success", "lost", "restart", "removed", "started", "refresh", "lost-removed", "lost-started", "lost-refresh"):
    stand.isolated(scenario)
