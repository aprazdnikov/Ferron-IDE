"""Probe installed language servers on temporary fixtures without opening user projects."""

import json
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

CASES = {
    "eslint": (
        "vscode-eslint-language-server --stdio",
        "javascript",
        "index.js",
        "const unused = 1;\n",
        "eslint",
        "no-unused-vars",
    ),
    "clippy": (
        "rust-analyzer",
        "rust",
        "src/main.rs",
        "fn value() -> i32 { return 1; }\nfn main() { value(); }\n",
        "clippy",
        "needless_return",
    ),
    "java": (
        "jdtls -data ../state",
        "java",
        "src/main/java/Main.java",
        "class Main { MissingType value; }\n",
        "Java",
        "16777218",
    ),
    "kotlin": (
        "kotlin-lsp --stdio",
        "kotlin",
        "src/main/kotlin/Main.kt",
        "fun main() { missingSymbol() }\n",
        "Kotlin",
        "UNRESOLVED_REFERENCE",
    ),
    "ruff": ("ruff server", "python", "main.py", "import os\n", "Ruff", "F401"),
    "pyright": (
        "pyright-langserver --stdio",
        "python",
        "main.py",
        "print(missing)\n",
        "Pyright",
        "reportUndefinedVariable",
    ),
    "ts": (
        "typescript-language-server --stdio",
        "typescript",
        "main.ts",
        "console.log(missing);\n",
        "typescript",
        "2304",
    ),
    "go": (
        "gopls",
        "go",
        "main.go",
        'package main\nimport "fmt"\nfunc main() {}\n',
        "compiler",
        "UnusedImport",
    ),
    "rust": (
        "rust-analyzer",
        "rust",
        "src/main.rs",
        "use std::io;\nfn main() {}\n",
        "rustc",
        "unused_imports",
    ),
}


def probe(command, language, filename, text, source, code):
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory) / "probe"
        file = root / filename
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)
        options = {}
        if source == "clippy":
            options = {"check": {"command": "clippy"}}
        if source == "eslint":
            package = Path(shutil.which("eslint")).resolve().parents[1]
            (root / "node_modules").mkdir()
            (root / "node_modules/eslint").symlink_to(package, target_is_directory=True)
            (root / "eslint.config.js").write_text(
                'module.exports = [{rules: {"no-unused-vars": "error"}}];'
            )
        if language == "java":
            (root / "pom.xml").write_text(
                "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>probe</artifactId><version>1</version><properties><maven.compiler.release>21</maven.compiler.release></properties></project>"
            )
        if language == "kotlin":
            (root / "settings.gradle.kts").write_text('rootProject.name = "probe"')
            (root / "build.gradle.kts").write_text(
                'plugins { kotlin("jvm") version "2.3.20" }\nrepositories { mavenCentral() }'
            )
        if language == "typescript":
            (root / "tsconfig.json").write_text('{"compilerOptions":{"strict":true}}')
            package = Path(shutil.which("tsc")).resolve().parents[1]
            (root / "node_modules").mkdir()
            (root / "node_modules/typescript").symlink_to(
                package, target_is_directory=True
            )
        if language == "rust":
            (root / "Cargo.toml").write_text(
                '[package]\nname="probe"\nversion="0.1.0"\nedition="2021"\n'
            )
        if language == "go":
            (root / "go.mod").write_text("module example.org/probe\n\ngo 1.22\n")
        document = {"uri": file.as_uri()}
        workspace = {"name": "probe", "uri": root.as_uri()}
        process = subprocess.Popen(
            command.split(), cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )

        def send(**fields):
            body = json.dumps(dict(jsonrpc="2.0", **fields)).encode()
            process.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
            process.stdin.flush()

        seen = set()
        requested = False
        try:
            signal.alarm(90 if language in ("java", "kotlin") else 40)
            send(
                id=1,
                method="initialize",
                params={
                    "processId": None,
                    "initializationOptions": options,
                    "rootUri": root.as_uri(),
                    "workspaceFolders": [workspace],
                    "capabilities": {
                        "workspace": {"configuration": source == "eslint"},
                        "textDocument": {
                            **({"diagnostic": {}} if source == "eslint" else {}),
                            "publishDiagnostics": {"relatedInformation": True},
                            "codeAction": {
                                "codeActionLiteralSupport": {
                                    "codeActionKind": {"valueSet": ["quickfix"]}
                                }
                            },
                        },
                    },
                },
            )
            while True:
                headers = {}
                while line := process.stdout.readline():
                    if not line.strip():
                        break
                    key, value = line.decode().split(":", 1)
                    headers[key.lower()] = value.strip()
                message = json.loads(
                    process.stdout.read(int(headers["content-length"]))
                )
                if message.get("id") == 4 and not message.get("method"):
                    if "error" in message:
                        raise RuntimeError(message["error"])
                    items = (message.get("result") or {}).get("items", [])
                    if not items:
                        time.sleep(1)
                        send(
                            id=4,
                            method="textDocument/diagnostic",
                            params={"textDocument": document},
                        )
                        continue
                    message = {
                        "method": "textDocument/publishDiagnostics",
                        "params": dict(document, diagnostics=items),
                    }
                method = message.get("method")
                params = message.get("params") or {}
                if method and "id" in message:
                    result = None
                    if method == "workspace/configuration":
                        config = {}
                        if source == "eslint":
                            config = {
                                "rulesCustomizations": [],
                                "experimental": {"useFlatConfig": False},
                                "nodePath": None,
                                "validate": "on",
                                "run": "onType",
                                "useFlatConfig": True,
                                "workspaceFolder": workspace,
                                "workingDirectory": {"directory": str(root)},
                                "packageManager": "npm",
                                "options": {},
                                "problems": {"shortenToSingleLine": False},
                                "codeAction": {
                                    "disableRuleComment": {
                                        "enable": True,
                                        "location": "separateLine",
                                    },
                                    "showDocumentation": {"enable": True},
                                },
                            }
                        result = [config for _ in params["items"]]
                    elif method == "workspace/workspaceFolders":
                        result = [workspace]
                    send(id=message["id"], result=result)
                elif (
                    method == "textDocument/publishDiagnostics"
                    and params["uri"] == file.as_uri()
                ):
                    for diagnostic in params["diagnostics"]:
                        pair = diagnostic.get("source", ""), str(diagnostic.get("code"))
                        seen.add(pair)
                        if not requested and pair == (source, code):
                            requested = True
                            send(
                                id=2,
                                method="textDocument/codeAction",
                                params={
                                    "textDocument": document,
                                    "range": diagnostic["range"],
                                    "context": {
                                        "diagnostics": [diagnostic],
                                        "only": ["quickfix"],
                                    },
                                },
                            )
                elif not method and message.get("id") == 1:
                    if "error" in message:
                        raise RuntimeError(message["error"])
                    send(method="initialized", params={})
                    send(
                        method="textDocument/didOpen",
                        params={
                            "textDocument": dict(
                                document, languageId=language, version=1, text=text
                            )
                        },
                    )
                    if source == "eslint":
                        send(
                            id=4,
                            method="textDocument/diagnostic",
                            params={"textDocument": document},
                        )
                elif not method and message.get("id") == 2:
                    if "error" in message:
                        raise RuntimeError(message["error"])
                    print(
                        source,
                        code,
                        [action["title"] for action in message["result"] or []],
                    )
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
        except (OSError, ValueError, RuntimeError, KeyError) as error:
            print(name, error)
            failures.append(name)
    if failures:
        sys.exit(f"Failed: {failures}")
