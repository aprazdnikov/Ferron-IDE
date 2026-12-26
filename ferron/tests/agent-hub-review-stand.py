"""Offline Linux review acceptance. Run only inside f5-desktop.sh."""

import hashlib
import json
import os
import shutil
import socket
import subprocess as sp
import threading
import time
from pathlib import Path

from f5_desktop import run_desktop, wait_for, xdo

case = os.getenv("F05_CASE", "basic")
out = Path("/screens")
home = Path("/tmp/hub")
root = home / "A/магазин"
work = root / ".agent-hub-worktrees/2"
scripts = Path("/opt/review/scripts")
book = home / "data/agent-hub/topics.tasks.json"


def thread(fn, *args):
    threading.Thread(target=fn, args=args, daemon=True).start()


def trace():
    sub = "data/agent-hub/run/ferron.sock"
    proxy = home / "trace" / sub
    proxy.parent.mkdir(mode=0o700, parents=True)
    (home / "trace").chmod(0o700)
    server = socket.socket(socket.AF_UNIX)
    server.bind(str(proxy))
    proxy.chmod(0o600)
    server.listen()
    dropped = False
    unknown = 2 if case in {"recover", "finish"} else 0

    def handle(client):
        owner = socket.socket(socket.AF_UNIX)
        owner.connect(str(home / sub))
        ids = {}
        files = {}
        previews = 0
        chunks = 0

        def copy(src, dst, req):
            nonlocal dropped, unknown, chunks, previews
            try:
                for line in src.makefile("rb"):
                    obj = json.loads(line)
                    if req:
                        ids[obj["id"]] = obj["method"]
                    method = ids.get(obj.get("id"))
                    if (
                        not req
                        and "result" in obj
                        and method == "operations.get"
                        and unknown
                    ):
                        unknown -= 1
                        obj = {
                            "id": obj["id"],
                            "jsonrpc": "2.0",
                            "error": {
                                "code": -32000,
                                "message": "Request rejected",
                                "data": {"kind": "outcome_unknown"},
                            },
                        }
                        line = (json.dumps(obj) + "\n").encode()
                    if (
                        case == "bounds"
                        and method == "review.preview"
                        and "result" in obj
                    ):
                        previews += 1
                        if previews == 2:
                            obj = {
                                "id": obj["id"],
                                "jsonrpc": "2.0",
                                "error": {
                                    "code": -32000,
                                    "message": "Request rejected",
                                    "data": {"kind": "limit_exceeded"},
                                },
                            }
                            line = (json.dumps(obj) + "\n").encode()
                    if case == "limits":
                        if method == "results.get" and "result" in obj:
                            item = next(
                                i
                                for i in obj["result"]["attachments"]
                                if i["kind"] == "output"
                            )
                            item.update(
                                size=65537,
                                sha256=hashlib.sha256(b"x" * 65537).hexdigest(),
                            )
                            line = (json.dumps(obj) + "\n").encode()
                        if method == "results.file":
                            if req:
                                files[obj["id"]] = obj["params"]
                            else:
                                chunks += 1
                                request = files[obj["id"]]
                                obj = {"id": obj["id"], "jsonrpc": "2.0"}
                                if chunks == 1:
                                    obj["result"] = {
                                        k: request[k]
                                        for k in [
                                            "project_id",
                                            "task_id",
                                            "run",
                                            "snapshot_id",
                                            "artifact_id",
                                            "offset",
                                        ]
                                    }
                                    obj["result"].update(total=65537, hex="78" * 65536)
                                else:
                                    obj["error"] = {
                                        "code": -32000,
                                        "message": "Request rejected",
                                        "data": {
                                            "kind": "unavailable"
                                            if chunks == 2
                                            else "access_denied"
                                        },
                                    }
                                line = (json.dumps(obj) + "\n").encode()
                    for key in ["params", "result"]:
                        data = obj.get(key)
                        if isinstance(data, dict):
                            data.pop("binding_id", None)
                    with (out / "trace.jsonl").open("a") as f:
                        print(json.dumps(obj, ensure_ascii=False), file=f)
                    if req and method != "access.status":
                        print(method)
                    if "error" in obj:
                        print(obj["error"])
                    if (
                        method == "tasks.rework"
                        and not req
                        and "result" in obj
                        and not dropped
                    ):
                        dropped = True
                        if case in {"recover", "finish"}:
                            time.sleep(3)
                        print("DROPPED", obj["result"]["operation_id"])
                        break
                    dst.sendall(line)
            except ConnectionResetError:
                pass
            finally:
                for stream in (src, dst):
                    try:
                        stream.shutdown(socket.SHUT_RDWR)
                    except OSError:
                        pass

        thread(copy, owner, client, False)
        copy(client, owner, True)

    while True:
        thread(handle, server.accept()[0])


def x(*args):
    return xdo(*map(str, args))


def focus(w):
    x("windowraise", w, "windowfocus", w)
    time.sleep(0.35)


def cap(name):
    time.sleep(0.45)
    shutil.copyfile("/tmp/Xvfb_screen0", out / (name + ".xwd"))


def click(a, b):
    x("mousemove", a, b, "click", 1)
    time.sleep(0.35)


def approve():
    focus(desktop)
    x("mousemove", 10, 10)
    time.sleep(0.9)
    pixels = Path("/tmp/Xvfb_screen0").read_bytes()[-1200 * 1400 * 4 :]
    edges = set()
    for y in range(200, 1370):
        row = pixels[y * 4800 : (y + 1) * 4800]
        if row[480:1080] == row[600:604] * 150 and row[:4] != row[600:604]:
            edges.add(y)
    tops = sorted(y for y in edges if y + 31 in edges)
    assert tops and tops[-1] - tops[0] < 16, tops
    click(180, (tops[0] + tops[-1]) // 2 + 16)
    time.sleep(0.65)
    if proc.poll() == None:
        focus(win)


def owner(*args):
    return [scripts / "ferron-review.sh", home, *args]


def start():
    global desktop, gui
    pid = int(sp.check_output(owner("start"), timeout=10))
    gui = sp.Popen(owner("desktop"))
    desktop = (
        wait_for(
            lambda: xdo(
                "search", "--onlyvisible", "--name", f"isolated {pid}$", check=False
            ),
            "desktop",
        )
        .splitlines()[0]
        .decode()
    )
    x("windowsize", desktop, 1100, 1320, "windowmove", desktop, 0, 0)


def stop():
    gui.terminate()
    gui.wait(5)
    sp.run(owner("stop"), timeout=10, check=True)
    time.sleep(0.8)


def ide():
    global win, proc
    proc = sp.Popen(["target/debug/ferron", root, root / "sample.txt"])
    win = (
        wait_for(
            lambda: xdo("search", "--onlyvisible", "--name", "sample.txt", check=False),
            "sample",
            timeout=40,
        )
        .splitlines()[0]
        .decode()
    )
    x("windowsize", win, 1200, 1400, "windowmove", win, 0, 0)
    focus(win)
    time.sleep(1.4)


def allow(n):
    other = sp.Popen(owner("allow", str(n)), stdout=sp.PIPE, text=True)
    print(other.stdout.readline())
    approve()
    print(other.communicate(timeout=14))
    assert other.returncode == 0
    time.sleep(1)


def remove_copy():
    assert (
        home == Path("/tmp/hub")
        and work.resolve() == work
        and (home / "review-stand").exists()
    )
    shutil.rmtree(work)


def close():
    proc.terminate()
    proc.wait(8)


def state(name):
    results = {}
    for folder in (root, work):
        if not folder.exists():
            continue

        def git(*args, folder=folder):
            return sp.check_output(
                ["git", "--no-optional-locks", *args], cwd=folder
            ).decode()

        results[str(folder)] = {
            "head": git("rev-parse", "HEAD"),
            "status": git("status", "--porcelain"),
            "index": git("ls-files", "--stage"),
            "files": {
                f.name: hashlib.sha256(f.read_bytes()).hexdigest()
                for f in folder.glob("*.txt")
            },
            "test": sp.run(
                ["python3", "-I", "-B", "test.py"],
                cwd=folder,
                capture_output=True,
                check=False,
            ).returncode,
        }
    results["marker"] = (home / "B/магазин/marker").read_text()
    results["runs"] = [
        (run["state"], run.get("rework_of"))
        for run in json.loads(book.read_bytes())["tasks"][1].get("runs", [])
    ]
    print(name, results["runs"])
    (out / (name + ".json")).write_text(json.dumps(results, indent=2))


def main():
    config = Path("/tmp/.config/ferron")
    config.mkdir(parents=True, exist_ok=True)
    (config / "settings.json").write_text(
        json.dumps(
            {
                "ui_language": os.environ["LANGUAGE_CASE"],
                "auto_update": False,
                "disable_ai": False,
                "enable_language_server": False,
                "theme": "Ferron Studio Dark",
                "session": {"trust_all_worktrees": True},
            }
        )
    )
    (config / "keymap.json").write_text(
        json.dumps([{"bindings": {"ctrl-alt-j": "agent_hub::OpenReview"}}])
    )
    sp.run([scripts / "ferron-review-stand.sh", home], check=True)
    start()
    thread(trace)
    ide()
    state("before")
    x("key", "ctrl+end")
    x("type", "unsaved")
    cap("sample")
    x("key", "ctrl+alt+j")
    cap("access")
    click(120, 111)
    approve()
    cap("granted")
    for name in ["plan", "readygit", "failure", "preview", "launched"]:
        click(120, 140)
        if name == "readygit":
            time.sleep(1)
        cap(name)
    state("started")
    close()
    allow(1)
    state("one")
    restart()
    click(100, 141)
    cap("oneview")
    click(325, 233)
    cap("checks")
    click(124, 265)
    cap("repeat")
    click(219, 264)
    cap("delta")
    click(155, 294)
    cap("all")
    click(75, 294)
    click(143, 727)
    click(116, 817)
    cap("inputs")
    click(155, 883)
    if case == "bounds":

        def frames():
            return [
                json.loads(line)
                for line in (out / "trace.jsonl").read_text().splitlines()
            ]

        def fill(text):
            sp.run(
                ["xclip", "-selection", "clipboard"], input=text.encode(), check=True
            )
            click(155, 883)
            x("key", "ctrl+a")
            x("key", "ctrl+v")
            time.sleep(0.6)
            click(111, 998)

        exact = "Я" * 8154

        def size(text):
            comments = [
                {
                    "path": "label.txt",
                    "side": "old",
                    "line": 1,
                    "fragment": "subtotal",
                    "text": text,
                }
            ]
            return len(
                json.dumps(comments, ensure_ascii=False, separators=(",", ":")).encode()
            )

        assert (size(exact), size(exact + "x")) == (16384, 16385)
        fill(exact + "x")
        cap("local-limit")
        assert not any(row.get("method") == "review.preview" for row in frames())
        fill(exact)
        cap("exact")
        click(111, 998)
        cap("remote-limit")
        fill("Corrected")
        cap("corrected")
        close()
        stop()
        records = frames()
        # Request IDs restart when the IDE reconnects after the first run.
        review_records = records[
            next(
                index
                for index, row in enumerate(records)
                if row.get("method") == "review.preview"
            ) :
        ]
        previews = [
            row for row in review_records if row.get("method") == "review.preview"
        ]
        assert [row["params"]["comments"][0]["text"] for row in previews] == [
            exact,
            exact,
            "Corrected",
        ]
        for row in previews:
            comments = row["params"]["comments"]
            assert len(
                json.dumps(comments, ensure_ascii=False, separators=(",", ":")).encode()
            ) == size(comments[0]["text"])
        assert [
            row.get("error", {}).get("data", {}).get("kind", "ok")
            for row in review_records
            if "method" not in row
            and row.get("id") in {request["id"] for request in previews}
        ] == ["ok", "limit_exceeded", "ok"]
        assert sum(row.get("method") == "access.request" for row in records) == 2
        assert not any(row.get("method") == "tasks.rework" for row in records)
        print("PASS 16385 local rejection, 16384 accepted, remote limit and correction")
        return
    if case == "limits":
        sp.run(
            ["xclip", "-selection", "clipboard"],
            input=("я" * 8192 + "x").encode(),
            check=True,
        )
        x("key", "ctrl+v")
        time.sleep(0.6)
        click(111, 998)
        cap("too-long")
        assert all(
            json.loads(frame).get("method") != "review.preview"
            for frame in (out / "trace.jsonl").read_text().splitlines()
        )
        click(155, 883)
        x("key", "ctrl+a")
        x("type", "Corrected")
        click(111, 998)
        cap("corrected")
        click(411, 265)
        cap("before-file")
        click(125, 569)
        cap("partial")
        click(125, 569)
        cap("denied")
        close()
        stop()
        frames = [
            json.loads(line) for line in (out / "trace.jsonl").read_text().splitlines()
        ]
        methods = [row.get("method") for row in frames]
        assert (
            methods.count("access.request") == 2
            and methods.count("review.preview") == 1
        )
        assert [
            row["params"]["offset"]
            for row in frames
            if row.get("method") == "results.file"
        ] == [0, 65536, 0]
        assert "tasks.rework" not in methods
        print("PASS limits, partial, denied")
        return
    x("type", "Capitalize")
    click(155, 959)
    x("type", "Pad price")
    click(111, 998)
    cap("review")
    bottom()
    cap("consent")
    click(112, 1309)
    if case in {"recover", "finish"}:
        click(145, 883)
        x("key", "ctrl+a")
        x("type", "New local text")
        cap("new-input")
        time.sleep(3)
    time.sleep(1)
    cap("dropped")
    state("afterdrop")
    click(120, 111)
    approve()
    cap("regrant")
    if case in {"recover", "finish"}:
        for index in range(2):
            click(88, 140)
            cap(f"unknown-{index}")
        click(96, 264)
        cap("pending-history")
        if case == "finish":
            click(112, 170)
            cap("manual-finish")
            click(96, 140)
            click(218, 265)
            cap("unsent")
            allow(2)
            close()
            stop()
            frames = [
                json.loads(line)
                for line in (out / "trace.jsonl").read_text().splitlines()
            ]
            writes = [
                row["params"]["operation_id"]
                for row in frames
                if row.get("method") == "tasks.rework"
            ]
            assert (
                len(writes) == 1
                and [
                    row["params"]["operation_id"]
                    for row in frames
                    if row.get("method") == "operations.get"
                ]
                == writes * 2
            )
            assert len([r for r in frames if r.get("method") == "access.request"]) == 3
            print("PASS unknown manual", writes)
            return
    click(88, 140)
    cap("receipt")
    allow(2)
    state("two")
    click(110, 140)
    cap("firstagain")
    if case == "recover":
        click(216, 265)
        cap("retained")
    click(107, 171)
    cap("second")
    click(214, 264)
    cap("changes")
    click(126, 323)
    cap("compare")
    click(112, 264)
    state("preaccept")
    click(110, 354)
    cap("accept")
    state("postaccept")
    click(104, 171)
    click(211, 264)
    cap("last")
    note = work / "note.txt"
    original = note.read_bytes()
    note.write_text("external edit\n")
    click(126, 726)
    cap("changed")
    note.write_bytes(original)
    click(126, 726)
    bottom()
    cap("blocks")
    click(70, 1091)
    cap("selected")
    click(120, 1340)
    time.sleep(1)
    cap("applied")
    state("after")
    click(404, 265)
    cap("files")
    click(151, 569)
    cap("attachment")
    click(255 if os.environ["LANGUAGE_CASE"] == "en-US" else 303, 112)
    cap("revoked")
    close()
    remove_copy()
    if os.getenv("F05_REPLACE_COPY"):
        sp.run(["git", "-C", root, "worktree", "prune", "--expire", "now"], check=True)
        sp.run(
            [
                "git",
                "clone",
                "-q",
                "--no-local",
                "--branch",
                "review/task-2",
                root,
                work,
            ],
            check=True,
        )
        assert str(work) not in sp.check_output(
            ["git", "-C", root, "worktree", "list", "--porcelain"], text=True
        )
        assert sp.check_output(
            ["git", "-C", work, "rev-parse", "HEAD"]
        ) == sp.check_output(["git", "-C", root, "rev-parse", "HEAD"])
        (work / "price.txt").write_text("47\n")
    restart()
    click(110, 171)
    click(404, 265)
    cap("gone")
    click(150, 506)
    cap("recovered")
    if case == "recover":
        stored = next((home / "data/agent-hub/task-files").glob("*/check-*.txt"))
        for candidate in (home / "data/agent-hub/task-files").glob("*/check-*.txt"):
            if (
                candidate.name
                in (out / "trace.jsonl")
                .read_text()
                .split('"method": "access.revoke"')[-1]
            ):
                stored = candidate
                break
        assert stored.read_bytes() == b"price OK\n"
        stored.write_bytes(b"price KO\n")
        click(150, 506)
        cap("corrupt")
        stored.write_bytes(b"price OK\n")
        click(150, 506)
        cap("restored")
        manifest = stored.parent.parent / ".review-sha256" / stored.parent.name
        manifest.rename(home / "digest-backup")
        click(150, 506)
        cap("stale")
        click(100, 171)
        click(405, 265)
        cap("unverified")
        click(150, 506)
        cap("no-download")
    click(314, 265)
    cap("unavailable-test")
    click(219, 265)
    cap("unavailable-transfer")
    assert (root / "price.txt").read_text() == "042\n"
    close()
    stop()
    verify()


def restart():
    stop()
    start()
    ide()
    x("key", "ctrl+alt+j")
    cap("reopened")
    click(120, 111)
    approve()
    cap("history")


def bottom():
    x("mousemove", 410, 690, "click", "--repeat", 24, 5)


def verify():
    frames = [
        json.loads(line) for line in (out / "trace.jsonl").read_text().splitlines()
    ]

    def requests(method):
        return [row["params"] for row in frames if row.get("method") == method]

    def only(method):
        rows = requests(method)
        assert len(rows) == 1, (method, len(rows))
        return rows[0]

    for grant in requests("access.request"):
        assert grant["actions"] == [
            "tasks.read",
            "tasks.write",
            "messages",
            "interactions",
            "git.prepare",
            "review",
        ]
    preview = only("tasks.preview")
    sample, failed = preview["sources"]
    assert (
        sample["unsaved"]
        and "unsaved" in sample["text"]
        and "expected 42, got 41" in failed["text"]
    )
    assert hashlib.sha256(sample["text"].encode()).hexdigest() == sample["sha256"]
    assert preview["task_id"] == "2" and preview["target"]["mode"] == "isolated"
    rework = only("tasks.rework")
    assert only("review.preview")["comments"] == rework["comments"]
    assert [
        (item["path"], item["side"], item["fragment"], item["text"])
        for item in rework["comments"]
    ] == [
        ("label.txt", "old", "subtotal", "Capitalize"),
        ("price.txt", "new", "42", "Pad price"),
    ]
    assert [row["operation_id"] for row in requests("operations.get")] == [
        rework["operation_id"]
    ] * (3 if case == "recover" else 1)
    assert len(requests("access.request")) == 4
    assert (
        len(
            {
                only(method)["operation_id"]
                for method in (
                    "tasks.start",
                    "git.prepare",
                    "tasks.rework",
                    "tasks.accept",
                )
            }
        )
        == 4
    )
    only("access.revoke")
    replies = [row["result"] for row in frames if "result" in row]
    snapshots = [row for row in replies if "attachments" in row and row["run"] == 2]
    assert len({row["snapshot_id"] for row in snapshots}) == (
        2 if case == "recover" else 1
    )
    assert all(row["attempt"]["rework_of"] == 1 for row in snapshots)
    output = next(
        item for item in snapshots[0]["attachments"] if item["kind"] == "output"
    )
    assert (
        output["size"] == 9
        and output["sha256"] == hashlib.sha256(b"price OK\n").hexdigest()
    )
    assert len(requests("results.file")) == (5 if case == "recover" else 2) and all(
        r["artifact_id"] == output["id"] for r in requests("results.file")
    )
    assert [bytes.fromhex(r["hex"]) for r in replies if "hex" in r] == [
        b"price OK\n"
    ] * (3 if case == "recover" else 2)
    if case == "recover":
        assert [row["error"]["data"]["kind"] for row in frames if "error" in row] == [
            "outcome_unknown",
            "outcome_unknown",
            "unavailable",
            "stale_result",
        ]
        assert any(
            item["kind"] == "output_unavailable" and not item["sha256"]
            for item in snapshots[-1]["attachments"]
        )
    delta, all_changes = [
        next(r for r in replies if r.get("scope") == scope and r["run"] == 1)["text"]
        for scope in ["run_delta", "all_changes"]
    ]
    assert (
        "-subtotal" in delta
        and "-sum\n" in all_changes
        and "note.txt" not in delta
        and "note.txt" in all_changes
    )

    def status(name):
        return json.loads((out / (name + ".json")).read_text())

    assert status("preaccept") == status("postaccept")
    assert (
        status("one")[str(work)]["test"] == 0 and status("one")[str(root)]["test"] == 1
    )
    assert status("after")["runs"] == [["completed", None], ["completed", 1]]
    before = status("before")[str(root)]
    after = status("after")[str(root)]
    assert (
        before["test"] == 1
        and after["test"] == 0
        and before["head"] == after["head"]
        and before["index"] == after["index"]
    )
    assert [
        name for name, value in before["files"].items() if value != after["files"][name]
    ] == ["price.txt"]
    assert status("after")["marker"] == status("before")["marker"]
    print(
        "PASS",
        os.environ["LANGUAGE_CASE"],
        len(frames),
        "frames",
        rework["operation_id"],
    )


run_desktop(main)
