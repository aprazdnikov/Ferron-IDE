"""Probe installed language servers on temporary fixtures without opening user projects."""

import json
import signal
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

CASES = {
    "ruff": ("ruff server", "python", "main.py", "import os\n", "Ruff", "F401"),
    "pyright": ("pyright-langserver --stdio", "python", "main.py", "print(missing)\n", "Pyright", "reportUndefinedVariable"),
    "ts": ("typescript-language-server --stdio", "typescript", "main.ts", "console.log(missing);\n", "typescript", "2304"),
    "go": ("gopls", "go", "main.go", 'package main\nimport "fmt"\nfunc main() {}\n', "compiler", "UnusedImport"),
    "rust": ("rust-analyzer", "rust", "src/main.rs", "use std::io;\nfn main() {}\n", "rustc", "unused_imports"),
}


def probe(command, language, filename, text, source, code):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        file = root / filename
        file.parent.mkdir(exist_ok=True)
        file.write_text(text)
        if language == "typescript":
            (root / "tsconfig.json").write_text('{"compilerOptions":{"strict":true}}')
            package = Path(shutil.which("tsc")).resolve().parents[1]
            (root / "node_modules").mkdir()
            (root / "node_modules/typescript").symlink_to(package, target_is_directory=True)
        if language == "rust":
            (root / "Cargo.toml").write_text('[package]\nname="probe"\nversion="0.1.0"\nedition="2021"\n')
        if language == "go":
            (root / "go.mod").write_text("module example.org/probe\n\ngo 1.22\n")
        document = {"uri": file.as_uri()}
        workspace = {"name": "probe", "uri": root.as_uri()}
        process = subprocess.Popen(command.split(), cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

        def send(**fields):
            body = json.dumps(dict(jsonrpc="2.0", **fields)).encode()
            process.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
            process.stdin.flush()

        seen = set()
        requested = False
        try:
            signal.alarm(40)
            send(id=1, method="initialize", params={
                "processId": None, "rootUri": root.as_uri(), "workspaceFolders": [workspace],
                "capabilities": {"textDocument": {"publishDiagnostics": {"relatedInformation": True}, "codeAction": {"codeActionLiteralSupport": {
                    "codeActionKind": {"valueSet": ["quickfix"]}}}}},
            })
            while True:
                headers = {}
                while line := process.stdout.readline():
                    if not line.strip():
                        break
                    key, value = line.decode().split(":", 1)
                    headers[key.lower()] = value.strip()
                message = json.loads(process.stdout.read(int(headers["content-length"])))
                method = message.get("method")
                params = message.get("params") or {}
                if method and "id" in message:
                    result = None
                    if method == "workspace/configuration":
                        result = [{} for _ in params["items"]]
                    elif method == "workspace/workspaceFolders":
                        result = [workspace]
                    send(id=message["id"], result=result)
                elif method == "textDocument/publishDiagnostics" and params["uri"] == file.as_uri():
                    for diagnostic in params["diagnostics"]:
                        pair = diagnostic.get("source", ""), str(diagnostic.get("code"))
                        seen.add(pair)
                        if not requested and pair == (source, code):
                            requested = True
                            send(id=2, method="textDocument/codeAction", params={
                                "textDocument": document, "range": diagnostic["range"],
                                "context": {"diagnostics": [diagnostic], "only": ["quickfix"]},
                            })
                elif not method and message.get("id") == 1:
                    if "error" in message:
                        raise RuntimeError(message["error"])
                    send(method="initialized", params={})
                    send(method="textDocument/didOpen", params={"textDocument": dict(
                        document, languageId=language, version=1, text=text)})
                elif not method and message.get("id") == 2:
                    if "error" in message:
                        raise RuntimeError(message["error"])
                    print(source, code, [action["title"] for action in message["result"] or []])
                    send(id=3, method="shutdown", params=None)
                elif not method and message.get("id") == 3:
                    send(method="exit", params=None)
                    return
        except TimeoutError:
            raise TimeoutError(f"expected {source}/{code}, received {seen}") from None
        finally:
            signal.alarm(0)
            process.stdin.close()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def timeout(*_):
    raise TimeoutError()


if __name__ == "__main__":
    signal.signal(signal.SIGALRM, timeout)
    failures = []
    for name in sys.argv[1:] or CASES:
        try:
            probe(*CASES[name])
        except Exception as error:
            print(name, error)
            failures.append(name)
    if failures:
        sys.exit(f"Failed: {failures}")
