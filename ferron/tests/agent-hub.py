"""Verify pinned IPC fixtures and optionally exercise a real Hub ACP adapter."""

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from jsonschema import Draft202012Validator


def verify_manifest(directory, expected, extra=()):
    manifest = (directory / "SHA256SUMS").read_bytes()
    if hashlib.sha256(manifest).hexdigest() != expected:
        raise ValueError(f"Unexpected manifest for {directory}")
    files = {"SHA256SUMS", *extra}
    for entry in manifest.decode().splitlines():
        digest, name = entry.split()
        if hashlib.sha256((directory / name).read_bytes()).hexdigest() != digest:
            raise ValueError(f"Incorrect SHA-256 for {name}")
        files.add(name)
    if files != {path.relative_to(directory).as_posix()
                 for path in directory.rglob("*") if path.is_file()}:
        raise ValueError(f"Unexpected contents in {directory}")


def verify_effective_pairs(package):
    schemas = json.loads((package / "schemas.json").read_bytes())
    if schemas["version"] != "1.9" or not {"context.effective", "context.isolated.source_readonly"}.issubset(schemas["extensions"]):
        raise ValueError("Missing execution policy extensions")
    frames = [json.loads(line) for line in (package / "examples.jsonl").read_bytes().splitlines()]
    pairs = list(zip(frames[::2], frames[1::2], strict=True))
    for request, reply in pairs:
        method = schemas["methods"][request["method"]]
        Draft202012Validator(method["request"]).validate(request)
        Draft202012Validator(schemas["error"] if "error" in reply else method["response"]).validate(reply)
        if request["id"] != reply["id"]:
            raise ValueError("Unexpected response ID")
    preview, start, opinion, workspace, stale, legacy = pairs
    operation = start[0]["params"]["operation_id"]
    if not (preview[1]["result"]["preview_id"] == start[0]["params"]["preview_id"]
            and start[1]["result"]["operation_id"] == operation == opinion[1]["result"]["attempts"][-1]["operation_id"]
            and opinion[1]["result"]["opinion_result"]
            and workspace[1]["result"]["workspace_result"]
            and stale[1]["error"]["data"]["kind"] == "stale_revision"
            and not {"workspace_result", "opinion_result"}.intersection(legacy[1]["result"])):
        raise ValueError("Inconsistent execution examples")


def verify_package(package):
    source = json.loads((package / "SOURCE.json").read_bytes())
    version = package / "v1"
    verify_manifest(version, source["manifest_sha256"])
    git = package / "git-1.4"
    verify_manifest(git, source["git_manifest_sha256"])
    prepared = package / "git-1.5"
    verify_manifest(prepared, source["prepared_manifest_sha256"])
    verify_manifest(package / "g06", source["g06_manifest_sha256"])
    verify_manifest(package / "g07", source["g07_manifest_sha256"])
    verify_manifest(package / "g08", source["g08_manifest_sha256"])
    verify_manifest(package / "g096", source["g096_manifest_sha256"])
    verify_manifest(package / "h116", source["h116_manifest_sha256"])
    verify_effective_pairs(package / "h116")
    subprocess.run([sys.executable, "-I", "check.py"], cwd=prepared, check=True)
    subprocess.run([sys.executable, "-I", "check.py"], cwd=git, check=True)
    client = package.parents[3] / "vendor/agent-hub"
    snapshot = json.loads((client / "SOURCE.json").read_bytes())
    if snapshot["commit"] != source["commit"]:
        raise ValueError("Client and fixtures use different Hub revisions")
    if snapshot["ipc"] != source["version"]:
        raise ValueError("Client and fixtures use different IPC versions")
    verify_manifest(client, snapshot["manifest_sha256"], {"SOURCE.json"})
    schemas = json.loads((version / "schemas.json").read_bytes())
    if schemas["version"] != source["version"]:
        raise ValueError("Unexpected IPC version")
    count = 0
    for path in sorted(version.glob("*.jsonl")):
        pending = {}
        for line in path.read_bytes().splitlines():
            message = json.loads(line)
            method = message.get("method")
            if method == "events.changed":
                schema = schemas[method]
            elif method:
                catalog = schemas["review"] if path.name == "review.jsonl" else schemas
                definition = catalog["methods"][method]
                params = message["params"]
                if ((method == "tasks.preview" and params.get("confirm_method") == "queue.enqueue")
                        or (method == "queue.enqueue" and "prompt_sha256" in params)):
                    definition = definition["enqueue"]
                elif ((method == "tasks.preview" and "confirm_method" in params)
                        or (method == "tasks.start" and "prompt_sha256" in params)):
                    definition = definition["confirm"]
                elif method == "tasks.preview" and "sources" in params:
                    definition = definition["context"]
                pending[message["id"]] = definition
                schema = definition["request"]
            elif "error" in message:
                if path.name != "errors.jsonl":
                    pending.pop(message["id"])
                schema = schemas["error"]
            else:
                schema = pending.pop(message["id"])["response"]
            Draft202012Validator.check_schema(schema)
            Draft202012Validator(schema).validate(message)
            count += 1
        if pending:
            raise ValueError(f"Unanswered request in {path}")
    print(f"H00 IPC {source['version']}: {count} frames validated", flush=True)
    script = package / "ferron.py"
    if hashlib.sha256(script.read_bytes()).hexdigest() != source["executor_sha256"]:
        raise ValueError("Unexpected executor")
    return script


def run_executor(script, decision, code, expected):
    with tempfile.TemporaryDirectory(prefix="ferron-executor-") as directory:
        profile = Path(directory)
        repo = profile / "repo"
        repo.mkdir()
        target = repo / "sample.txt"
        target.write_bytes(b"before\n")
        (profile / "release").touch()
        result = subprocess.run(
            [sys.executable, "-I", str(script), str(code)],
            cwd=repo, env={"HOME": directory, "FERRON_TEST_PROFILE": directory},
            input=f"yes\n{decision}\n", text=True, capture_output=True, timeout=10,
        )
        expected_text = b"after\n" if decision == "allow" else b"before\n"
        if (result.returncode != expected or target.read_bytes() != expected_text
                or not all((profile / marker).is_file() for marker in ("started", "finished"))
                or result.stdout.splitlines() != ["fixture-start", "question: edit?", "permission: sample.txt"]):
            raise RuntimeError(f"Unexpected fixture outcome: {result}")


def verify_adapter(binary):
    """Use disposable roots only. A missing grant must never start a task."""
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="ferron-acp-") as home:
        root = Path(home, "A", "Мой проект")
        root.mkdir(parents=True)
        env = {"HOME": home, "LANG": "C.UTF-8"}
        for name in ("DATA_HOME", "CONFIG_HOME", "CACHE_HOME", "RUNTIME_DIR"):
            path = Path(home, name)
            path.mkdir(mode=0o700)
            env["XDG_" + name] = str(path)
        fixture = Path(__file__).parent / "fixtures/agent-hub/g06/acp.jsonl"
        requests = [json.loads(line) for line in fixture.read_bytes().splitlines()]
        for method in ("session/new", "session/load"):
            frames = [
                next(row for row in requests if row.get("method") == name)
                for name in ("initialize", method)
            ]
            params = frames[1]["params"]
            params["cwd"] = str(root)
            if params["mcpServers"] != []:
                raise ValueError("Unexpected MCP defaults")
            params["_meta"]["hub"]["binding_id"] = "unbound-local-test"
            payload = "".join(json.dumps(frame) + "\n" for frame in frames)
            result = subprocess.run(
                [binary, "--acp"], input=payload, cwd=home, env=env,
                capture_output=True, text=True, timeout=10, check=True,
            )
            if "unbound-local-test" in result.stdout + result.stderr:
                raise ValueError("Adapter disclosed private metadata")
            hello, refusal = map(json.loads, result.stdout.splitlines())
            if (hello["id"] != frames[0]["id"]
                    or hello["result"]["protocolVersion"] != 1
                    or hello["result"]["agentCapabilities"]["loadSession"] is not True
                    or refusal["id"] != frames[1]["id"] or "error" not in refusal
                    or "result" in refusal):
                raise ValueError("ACP did not reject unbound session")
            print(f"Real ACP v1 {method} without access denied")
    print("Agent Hub SHA-256", hashlib.file_digest(binary.open("rb"), "sha256").hexdigest())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ferron", action="store_true", help="Include the GPUI project policy test")
    parser.add_argument("--adapter", type=Path, help="Optional verified Hub binary for isolated ACP checks")
    args = parser.parse_args()
    if args.adapter:
        verify_adapter(args.adapter)
    features = ["--features", "ferron,ferron-tests"] if args.ferron else []
    root = Path(__file__).resolve().parents[2]
    script = verify_package(root / "ferron/tests/fixtures/agent-hub")
    run_executor(script, "allow", 0, 0)
    run_executor(script, "allow", 7, 7)
    run_executor(script, "deny", 0, 3)
    print("Executor: 3 scenarios passed", flush=True)
    # The offline F5 container has no Cargo registry. Require a pinned test binary there.
    if expected := os.environ.get("FERRON_HUB_LIB_TESTS_SHA256"):
        executable = Path("/repo/target/debug/agent-hub-tests")
        with executable.open("rb") as binary:
            if hashlib.file_digest(binary, "sha256").hexdigest() != expected:
                raise ValueError("Unexpected Agent Hub test binary")
    else:
        build = subprocess.run(
            [
                "cargo", "test", "--locked", "--offline", "-p", "agent_hub",
                *features, "--lib", "--no-run", "--message-format=json-render-diagnostics",
            ],
            cwd=root,
            text=True,
            stdout=subprocess.PIPE,
            check=True,
        )
        executable, = (
            message["executable"]
            for message in map(json.loads, build.stdout.splitlines())
            if message.get("executable") and message["target"]["name"] == "agent_hub"
        )
    with tempfile.TemporaryDirectory(prefix="ferron-hub-") as directory:
        env = {"HOME": directory, "ZED_HEADLESS": "1"}
        for name in ("CONFIG_HOME", "DATA_HOME", "CACHE_HOME", "STATE_HOME", "RUNTIME_DIR"):
            path = Path(directory, name)
            path.mkdir(mode=0o700)
            env["XDG_" + name] = str(path)
        result = subprocess.run(
            [executable, "--format=pretty", "--color=never"],
            cwd=directory, env=env, text=True, stdout=subprocess.PIPE, check=False,
        )
        print(result.stdout, end="")
        result.check_returncode()
        for case in (
            "disabled_never_spawns", "forbidden_project_never_probes",
            "late_reply_ignored", "trust_revoked_while_pending", "simulated_stream",
            "hub_not_installed", "contract::replay_through_window",
            "contract::old_duplicate_keeps_latest_snapshot",
            "contract::required_error_fields", "contract::required_welcome_fields",
            "remote_conflicts_invalidate_until_resync",
            *(["real_policy_revocation"] if args.ferron else []),
            "contract::stable_errors", "contract::shared_replay_keeps_other_window_connected",
        ):
            if f"test test_support::{case} ... ok" not in result.stdout.splitlines():
                raise SystemExit(f"Missing F00 case: {case}")


if __name__ == "__main__":
    main()
