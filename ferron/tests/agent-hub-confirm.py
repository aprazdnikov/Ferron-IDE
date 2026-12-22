"""Offline Ferron confirmation flows against the proposed IPC 1.3 transcripts."""

import hashlib
import json
import unittest
from copy import deepcopy
from pathlib import Path


def transcript(name):
    path = Path(__file__).parent / "fixtures" / "h04.2" / (name + ".jsonl")
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def digest(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


class Review:
    def __init__(self):
        self.pending = None
        self.sent = []

    def preview(self, hello, request, binding, consent, now):
        self.pending = None
        required = {"tasks.read", "tasks.write", "context", "context.confirm"}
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
        context = plan["context"]
        prompt = plan["prompt"]
        if (plan["allowed_actions"] != ["tasks.start"] or plan["wait_reason"]
                or "preview_only" in context["warnings"]
                or context.get("confirmation") != {"method": "tasks.start", "ttl_ms": 300000}
                or not plan["preview_id"].removeprefix("context:confirm:")
                or not plan["preview_id"].startswith("context:confirm:")
                or digest(prompt) != context["prompt_sha256"]
                or len(prompt.encode()) != context["prompt_bytes"]
                or plan["revision"] != request["expected_revision"]
                or any(plan[key] != request[key] for key in ("project_id", "task_id", "rules_revision"))
                or any(context["target"][key] != value for key, value in request["target"].items())
                or context["target"]["actual_root"] != binding[0]
                or context["options"] != request["options"]
                or [digest(source["text"]) for source in request["sources"]]
                != [source["sha256"] for source in context["sources"]]):
            return
        self.pending = (request, binding, now, deepcopy(plan))
        return deepcopy(plan)

    def confirm(self, current, binding, displayed, consent, now, operation):
        pending, self.pending = self.pending, None
        if not pending or len(pending) != 4:
            return
        request, original, sent, plan = pending
        if (not consent or binding != original or current != request or displayed != plan
                or not 0 <= now - sent < plan["context"]["confirmation"]["ttl_ms"]):
            return
        self.sent.append("tasks.start")
        return dict(project_id=plan["project_id"], task_id=plan["task_id"],
                    expected_revision=plan["revision"], rules_revision=plan["rules_revision"],
                    preview_id=plan["preview_id"], operation_id=operation,
                    prompt_sha256=digest(plan["prompt"]))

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
