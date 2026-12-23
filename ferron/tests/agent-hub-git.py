"""Private X11 and a disposable local remote. Run with agent-hub-git.sh."""
import importlib.util
import json
from pathlib import Path
import select
import socket
import threading
import time
import subprocess
import sys
import uuid

spec = importlib.util.spec_from_file_location("owner", "/delivery/scripts/ferron-owner-tests.py")
owner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(owner)


def drop_first_receipt(channel, operation):
    upstream = channel.with_name("upstream.sock")
    channel.rename(upstream)
    listener = socket.socket(socket.AF_UNIX)
    listener.bind(str(channel))
    channel.chmod(0o600)
    listener.listen(1)

    def serve():
        with listener, listener.accept()[0] as incoming, socket.socket(socket.AF_UNIX) as service:
            service.connect(str(upstream))
            with incoming.makefile("rb") as requests, service.makefile("rb") as replies:
                for line in requests:
                    method = json.loads(line)["method"]
                    service.sendall(line)
                    for reply in replies:
                        payload = json.loads(reply)
                        if "id" not in payload:
                            incoming.sendall(reply)
                            continue
                        if method == "git.prepare":
                            assert payload["result"]["operation_id"] == operation
                            print("Dropped first git.prepare receipt", operation)
                            channel.unlink()
                            upstream.rename(channel)
                            incoming.shutdown(socket.SHUT_RDWR)
                            return
                        incoming.sendall(reply)
                        break

    threading.Thread(target=serve, daemon=True).start()


def run(root, case):
    home = root / "fixture"
    repo = home / "repo"
    owner.fixture.prepare(home, "run")
    home.chmod(0o700)
    env = owner.fixture.environment(home, "run")
    del env["AGENT_HUB_FIXTURE"]
    env["GIT_ALLOW_PROTOCOL"] = "file"
    (home / "git-stand").touch()

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=repo, env=env, text=True, timeout=8).strip()

    git("branch", "-M", "main")
    git("clone", "--bare", "-q", ".", root / "origin.git")
    git("remote", "add", "origin", root / "origin.git")
    git("fetch", "-q", "origin")
    head = git("rev-parse", "HEAD")
    (repo / "local").touch()
    before = git("status", "--porcelain")
    task = "1" if case == "shared" else "2"
    command = ["/client", home, str(uuid.uuid4()), str(uuid.uuid4()), task, "1", "review/isolated"]
    if case == "restart":
        marker = root / "fetching"
        delay = root / "slow"
        delay.write_text(f'#!/bin/sh\ntouch "{marker}"\nsleep 4\nexec git-upload-pack "$@"\n')
        delay.chmod(0o700)
        git("config", "remote.origin.uploadpack", delay)
    if case == "isolated":
        command.append(str(uuid.uuid4()))
    with subprocess.Popen([owner.binary, "--service"], cwd=home, env=env) as process:
        try:
            owner.until(lambda: (home / "data/agent-hub/run/ferron.sock").is_socket(), "socket")
            if case == "legacy":
                old = subprocess.run(command, env=env, capture_output=True, text=True, timeout=10)
                assert old.returncode and "Incompatible" in old.stderr, old
                print("PASS old owner, Git disabled")
                return
            with subprocess.Popen([owner.binary], cwd=home, env=env) as desktop:
                try:
                    owner.until(lambda: subprocess.run(["xdotool", "search", "--onlyvisible", "--name",
                                f"isolated {process.pid}$"], capture_output=True).returncode == 0, "Desktop")
                    if case == "early":
                        drop_first_receipt(home / "data/agent-hub/run/ferron.sock", command[3])
                    with subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                          text=True) as client:
                        def line():
                            assert select.select([client.stdout], [], [], 12)[0]
                            return client.stdout.readline().strip()
                        assert line() == "pending"
                        if case == "denied":
                            original = owner.click
                            owner.click = lambda x, y: original(60, y)
                            try:
                                owner.approve(root)
                            finally:
                                owner.click = original
                            output, _ = client.communicate(timeout=10)
                            assert client.returncode != 0 and not output
                            print("PASS denied, no preview")
                            return
                        owner.approve(root)
                        plan = json.loads(line())
                        print(plan)
                        assert plan["head"] == head and plan["base"]["cached_sha"] == head
                        assert plan["changes"]["total"] and plan["actual_root"] == str(repo)
                        if case == "shared":
                            assert plan["mode"] == "shared" and not plan["allowed_actions"]
                        else:
                            assert plan["mode"] == "isolated"
                        if case == "early":
                            client.stdin.write("prepare\n")
                            client.stdin.flush()
                            assert line() == "disconnected"
                            client.stdin.write("reconnect\n")
                            client.stdin.flush()
                            assert line() == "pending"
                            time.sleep(1)
                            window = subprocess.check_output(["xdotool", "search", "--onlyvisible", "--name",
                                f"isolated {process.pid}$"]).splitlines()[0]
                            owner.x("windowsize", window.decode(), 1200, 900)
                            owner.approve(root)
                            status = json.loads(line())
                            print(status)
                            assert status["operation_id"] == command[3] and status["state"] == "Ready"
                            assert client.wait(timeout=8) == 0
                            assert not any(t.get("runs") for t in json.loads(
                                (home / "data/agent-hub/topics.tasks.json").read_bytes())["tasks"])
                            print("PASS first receipt lost, one preparation, no run")
                            return
                        if case == "restart":
                            client.stdin.write("prepare\n")
                            client.stdin.flush()
                            owner.until(marker.exists, "fetch started")
                            data = home / "data/agent-hub/topics.tasks.json"
                            assert command[3] in data.read_text()
                            process.kill()
                            process.wait(timeout=6)
                            desktop.terminate()
                            desktop.wait(timeout=6)
                            assert line() == "disconnected"
                            with subprocess.Popen([owner.binary, "--service"], cwd=home, env=env) as replacement:
                                try:
                                    owner.until(lambda: "interrupted" in data.read_text().lower(), "interrupted")
                                    with subprocess.Popen([owner.binary], cwd=home, env=env) as second:
                                        try:
                                            owner.until(lambda: subprocess.run(["xdotool", "search", "--onlyvisible",
                                                "--name", f"isolated {replacement.pid}$"], capture_output=True).returncode == 0, "Desktop")
                                            client.stdin.write("reconnect\n")
                                            client.stdin.flush()
                                            assert line() == "pending"
                                            owner.approve(root)
                                            status = json.loads(line())
                                            print(status)
                                            assert status["operation_id"] == command[3] and status["state"] == "Interrupted"
                                            assert status["project_id"] != plan["project_id"]
                                            assert client.wait(timeout=5) == 0
                                            assert not any(t.get("runs") for t in json.loads(data.read_bytes())["tasks"])
                                            print("PASS restart after fetch, same UUID, no run")
                                            return
                                        finally:
                                            second.terminate()
                                finally:
                                    replacement.terminate()
                        choice = {"isolated": "prepare", "revoke": "revoke"}.get(case, "cancel")
                        output, _ = client.communicate(choice + "\n",
                                                       timeout=18)
                        assert client.returncode == 0
                        if case == "isolated":
                            status = json.loads(output)
                            print(status)
                            assert status["state"] == "Ready" and status["prepared_sha"] == head
                            assert status["operation_id"] == command[3]
                            assert git("-C", plan["execution_dir"], "rev-parse", "HEAD") == head
                            assert not (Path(plan["execution_dir"]) / "local").exists()
                        else:
                            assert output.strip() == ("revoked" if case == "revoke" else "")
                            assert not (repo / ".agent-hub-worktrees/2").exists()
                    assert git("branch", "--show-current") == "main" and git("status", "--porcelain") == before
                    assert not any(task.get("runs") for task in json.loads(
                        (home / "data/agent-hub/topics.tasks.json").read_bytes())["tasks"])
                    print("PASS", case, "no automatic start")
                finally:
                    desktop.terminate()
        finally:
            process.terminate()


for scenario in sys.argv[2:]:
    owner.isolated(scenario, run)
