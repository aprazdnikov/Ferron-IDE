"""Offline Ferron confirmation flows against the proposed IPC 1.3 transcripts."""

import hashlib
import json
import os
import subprocess
import unittest
from copy import deepcopy
from pathlib import Path


def transcript(name):
    path = Path(__file__).parent / "fixtures" / "h04.2" / (name + ".jsonl")
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def digest(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def rust_check(request, plan, operation=None, busy=None, hello=None):
    process = subprocess.run(
        [os.environ["FERRON_CONFIRM_CLIENT"]],
        input=json.dumps(dict(request=request, plan=plan, operation=operation, busy=busy, hello=hello)),
        capture_output=True, check=True, text=True,
    )
    return json.loads(process.stdout)


def identical(left, right):
    try:
        return json.dumps(left, sort_keys=True, allow_nan=False) == json.dumps(right, sort_keys=True, allow_nan=False)
    except (TypeError, ValueError):
        return False


def recorded_pair(request, plan):
    # Without the Rust adapter this is strictly a transcript replay, never a protocol validator.
    for name in ("start", "swapped", "disk", "stale_rules", "stale_result"):
        frames = transcript(name)
        for query, reply in zip(frames, frames[1:]):
            if (query.get("method") == "tasks.preview" and identical(query["params"], request)
                    and identical(reply.get("result"), plan)):
                return True
    return False


class Review:
    def __init__(self):
        self.pending = None
        self.sent = []

    def preview(self, hello, request, binding, consent, now):
        self.pending = None
        required = {"tasks.read", "tasks.write", "context", "context.confirm", "context.snapshot"}
        if (not consent or hello["version"] != "1.3"
                or not required.issubset(hello["capabilities"])
                or request.get("confirm_method") != "tasks.start"
                or request["action"] != "start"):
            return
        self.sent.append("tasks.preview")
        self.pending = (deepcopy(request), binding, now)
        return deepcopy(request)

    def display(self, plan):
        request, binding, now = self.pending
        self.pending = None
        if plan is None or plan.get("error", {}).get("data", {}).get("kind") == "busy":
            return
        if "FERRON_CONFIRM_CLIENT" in os.environ and rust_check(request, plan) is not True:
            return
        if not recorded_pair(request, plan) or plan["context"]["target"]["actual_root"] != binding[0]:
            return
        self.pending = (request, binding, now, deepcopy(plan))
        return deepcopy(plan)

    def confirm(self, current, binding, displayed, consent, now, operation):
        pending, self.pending = self.pending, None
        if not pending or len(pending) != 4:
            return
        request, original, sent, plan = pending
        if (not consent or binding != original or not identical(current, request) or not identical(displayed, plan)
                or not 0 <= now - sent < plan["context"]["confirmation"]["ttl_ms"]):
            return
        command = dict(project_id=plan["project_id"], task_id=plan["task_id"],
                    expected_revision=plan["revision"], rules_revision=plan["rules_revision"],
                    preview_id=plan["preview_id"], operation_id=operation,
                    prompt_sha256=digest(plan["prompt"]),
                    snapshot_sha256=plan["context"]["confirmation"]["snapshot_sha256"])

        if "FERRON_CONFIRM_CLIENT" in os.environ and not identical(rust_check(current, displayed, operation), command):
            return
        self.sent.append("tasks.start")
        return command

    def recover(self, command, grant, project, same_copy):
        if (not same_copy or not project["confirmed"] or grant["state"] != "granted"
                or grant["project_id"] != project["project_id"]
                or not {"tasks.read", "tasks.write"}.issubset(grant["actions"])):
            return
        self.sent.append("operations.get")
        return dict(project_id=project["project_id"], operation_id=command["operation_id"])


class Confirmation(unittest.TestCase):
    def setUp(self):
        self.hello = transcript("hello")[1]["result"]
        self.start = transcript("start")
        self.request = self.start[2]["params"]
        self.binding = ("/a/demo", "grant1", "buffer1")
        self.operation = self.start[4]["params"]["operation_id"]

    def review(self, frames, index=2):
        client = Review()
        request = frames[index]["params"]
        self.assertEqual(client.preview(self.hello, request, self.binding, True, 10), request)
        display = client.display(frames[index + 1]["result"])
        self.assertIsNotNone(display)
        return client, display

    def test_two_consents_and_no_fallback(self):
        client = Review()
        for hello, request, consent in [(self.hello, self.request, False),
                                        (transcript("legacy")[1]["result"], self.request, True),
                                        (self.hello, transcript("enqueue")[2]["params"], True)]:
            self.assertIsNone(client.preview(hello, request, self.binding, consent, 10))
        self.assertEqual(client.sent, [])
        client, display = self.review(self.start)
        self.assertIsNone(client.confirm(self.request, self.binding, display, False, 11, self.operation))
        self.assertEqual(client.sent, ["tasks.preview"])

    def test_altered_policy_or_command_never_reaches_start(self):
        for mutation in ("network", "command"):
            client = Review()
            plan = deepcopy(self.start[3]["result"])
            if mutation == "network":
                plan["context"]["access"]["network"] = True
            else:
                plan["prompt"] = plan["prompt"].replace("cargo test", "cargo docs")
                plan["context"]["prompt_sha256"] = digest(plan["prompt"])
                plan["context"]["prompt_bytes"] = len(plan["prompt"].encode())
            self.assertNotEqual(plan, self.start[3]["result"])
            if "FERRON_CONFIRM_CLIENT" in os.environ:
                self.assertEqual(rust_check(self.request, plan), "stale_result")
            client.preview(self.hello, self.request, self.binding, True, 10)
            self.assertIsNone(client.display(plan))
            self.assertIsNone(client.confirm(self.request, self.binding, plan, True, 11, self.operation))
            self.assertEqual(client.sent, ["tasks.preview"])

    def test_boolean_and_numeric_substitutions(self):
        for field in ("network", "index", "unsaved"):
            request = deepcopy(self.request)
            plan = deepcopy(self.start[3]["result"])
            if field == "network":
                plan["context"]["access"]["network"] = 0
            elif field == "index":
                plan["context"]["sources"][0]["index"] = False
            else:
                request["sources"][1]["unsaved"] = 1
            if "FERRON_CONFIRM_CLIENT" in os.environ:
                self.assertEqual(rust_check(request, plan, self.operation), "stale_result")
            client = Review()
            client.preview(self.hello, request, self.binding, True, 10)
            self.assertIsNone(client.display(plan))
            self.assertEqual(client.sent, ["tasks.preview"])
            client, original = self.review(self.start)
            self.assertIsNone(client.confirm(request, self.binding, plan, True, 11, self.operation))
            self.assertIsNone(client.confirm(self.request, self.binding, original, True, 12, self.operation))
            self.assertEqual(client.sent, ["tasks.preview"])

    def test_legacy_and_missing_capability(self):
        client = Review()
        for version in ("1.0", "1.1", "1.2"):
            hello = dict(self.hello, version=version)
            self.assertIsNone(client.preview(hello, self.request, self.binding, True, 10))
            if "FERRON_CONFIRM_CLIENT" in os.environ:
                self.assertEqual(rust_check(self.request, None, hello=hello), "unsupported")
        for capability in ("context.confirm", "context.snapshot"):
            hello = deepcopy(self.hello)
            hello["capabilities"].remove(capability)
            self.assertIsNone(client.preview(hello, self.request, self.binding, True, 10))
            if "FERRON_CONFIRM_CLIENT" in os.environ:
                self.assertEqual(rust_check(self.request, None, hello=hello), "unsupported")
        self.assertEqual(client.sent, [])

    def test_busy_before_and_after_display(self):
        client = Review()
        client.preview(self.hello, self.request, self.binding, True, 10)
        self.assertIsNone(client.display({"error": {"data": {"kind": "busy"}}}))
        if "FERRON_CONFIRM_CLIENT" in os.environ:
            self.assertEqual(rust_check(self.request, None, busy="preview"), "busy")
        self.assertEqual(client.sent, ["tasks.preview"])
        client, plan = self.review(self.start)
        args = (self.request, self.binding, plan, True, 12, self.operation)
        command = client.confirm(*args)
        self.assertEqual(command["operation_id"], self.operation)
        if "FERRON_CONFIRM_CLIENT" in os.environ:
            self.assertEqual(rust_check(self.request, plan, self.operation, busy="start"), "busy")
        self.assertIsNone(client.confirm(*args))
        self.assertEqual(client.sent, ["tasks.preview", "tasks.start"])

    def test_expiry_edits_and_rebinding(self):
        edited = deepcopy(self.request)
        edited["sources"][0]["text"] += "!"
        for now, request, binding in [(300010, self.request, self.binding),
                                      (11, edited, self.binding),
                                      (11, self.request, ("/a/demo", "grant2", "buffer1")),
                                      (11, self.request, ("/a/demo", "grant1", "buffer2"))]:
            client, display = self.review(self.start)
            self.assertIsNone(client.confirm(request, binding, display, True, now, self.operation))
            self.assertEqual(client.sent, ["tasks.preview"])

    def test_concurrent_reviews(self):
        frames = transcript("swapped")
        first, left = self.review(frames)
        second, right = self.review(frames, 4)
        self.assertNotEqual(left["preview_id"], right["preview_id"])
        self.assertNotEqual(digest(left["prompt"]), digest(right["prompt"]))
        left["preview_id"] = right["preview_id"]
        self.assertIsNone(first.confirm(frames[2]["params"], self.binding, left, True, 11, self.operation))
        self.assertEqual(second.confirm(frames[4]["params"], self.binding, right, True, 11,
                                        self.operation)["prompt_sha256"], digest(right["prompt"]))
        for index in (7, 9):
            self.assertEqual(frames[index]["error"]["data"]["kind"], "stale_result")

    def test_equal_prompts_with_distinct_disk_states(self):
        frames = transcript("disk")
        for index, other in [(0, 2), (2, 0)]:
            request = frames[index]["params"]
            client, plan = self.review(frames, index)
            alternate = frames[other + 1]["result"]
            self.assertEqual(plan["prompt"], alternate["prompt"])
            self.assertNotEqual(plan["context"]["sources"], alternate["context"]["sources"])
            self.assertNotEqual(plan["context"]["confirmation"]["snapshot_sha256"],
                                alternate["context"]["confirmation"]["snapshot_sha256"])
            for tampered in (dict(plan, preview_id=alternate["preview_id"]),
                             dict(plan, context=dict(plan["context"], sources=alternate["context"]["sources"]))):
                if "FERRON_CONFIRM_CLIENT" in os.environ:
                    self.assertEqual(rust_check(request, tampered), "stale_result")
                client, _ = self.review(frames, index)
                self.assertIsNone(client.confirm(request, self.binding, tampered, True, 11, self.operation))
                self.assertEqual(client.sent, ["tasks.preview"])
            self.assertEqual(client.sent, ["tasks.preview"])
            self.assertEqual(frames[5 + index]["error"]["data"]["kind"], "stale_result")

    def test_stale_is_terminal(self):
        for kind in ("stale_rules", "stale_result"):
            frames = transcript(kind)
            client, display = self.review(frames)
            command = frames[4]["params"]
            args = (frames[2]["params"], self.binding, display, True, 11, command["operation_id"])
            self.assertEqual(client.confirm(*args), command)
            self.assertEqual(frames[5]["error"]["data"]["kind"], kind)
            self.assertIsNone(client.confirm(*args))

    def test_lost_reply_and_restart(self):
        client, display = self.review(self.start)
        command = client.confirm(self.request, self.binding, display, True, 300009, self.operation)
        self.assertEqual(command, self.start[4]["params"])
        frames = transcript("restart")
        grant, project = frames[5]["result"], frames[7]["result"]
        self.assertIsNone(client.recover(command, grant, project, False))
        self.assertEqual(client.recover(command, grant, project, True), frames[8]["params"])
        receipt = frames[9]["result"]
        self.assertEqual(receipt["operation_id"], self.operation)
        self.assertEqual(receipt["active"], self.start[5]["result"]["active"])
        self.assertEqual(client.sent, ["tasks.preview", "tasks.start", "operations.get"])


if __name__ == "__main__":
    unittest.main()
