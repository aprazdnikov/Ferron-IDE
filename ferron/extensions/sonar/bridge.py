#!/usr/bin/env python3
"""Translate SonarLint's editor-specific requests for open Python buffers."""

import json
import os
import selectors
import subprocess
import sys
from pathlib import Path


def frames(buffer):
    while True:
        header, separator, body = buffer.partition(b"\r\n\r\n")
        if not separator:
            return
        fields = dict(
            line.split(b":", 1) for line in bytes(header).lower().splitlines()
        )
        length = int(fields[b"content-length"])
        if length < 0:
            raise ValueError("Invalid LSP content length")
        if len(body) < length:
            return
        end = len(header) + 4 + length
        yield buffer[:end], json.loads(body[:length])
        del buffer[:end]


def relay(server):
    documents = set()
    with selectors.DefaultSelector() as selector:
        for stream in (sys.stdin.buffer, server.stdout):
            selector.register(stream, selectors.EVENT_READ, bytearray())
        while True:
            for key, _ in selector.select():
                data = os.read(key.fd, 65536)
                if not data:
                    return
                key.data.extend(data)
                for frame, message in frames(key.data):
                    method = message.get("method")
                    if key.fileobj is not server.stdout:
                        if method == "textDocument/didOpen":
                            documents.add(message["params"]["textDocument"]["uri"])
                        elif method == "textDocument/didClose":
                            documents.discard(message["params"]["textDocument"]["uri"])
                        server.stdin.write(frame)
                        server.stdin.flush()
                        continue

                    if method == "sonarlint/listFilesInFolder":
                        # Only didOpen buffers are in scope. Never enumerate the repository.
                        result = {"foundFiles": []}
                    elif method == "sonarlint/filterOutExcludedFiles":
                        result = {
                            "fileUris": [
                                uri
                                for uri in message["params"]["fileUris"]
                                if uri in documents
                            ]
                        }
                    else:
                        sys.stdout.buffer.write(frame)
                        sys.stdout.buffer.flush()
                        continue

                    body = json.dumps(
                        {"jsonrpc": "2.0", "id": message["id"], "result": result}
                    ).encode()
                    server.stdin.write(
                        f"Content-Length: {len(body)}\r\n\r\n".encode() + body
                    )
                    server.stdin.flush()


def main():
    lib = Path(__file__).resolve().parents[1] / "lib"
    with subprocess.Popen(
        [
            "java",
            "-Duser.home=" + str(Path.home()),
            "-jar",
            lib / "server.jar",
            "-stdio",
            "-analyzers",
            lib / "sonarpython.jar",
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    ) as server:
        try:
            relay(server)
        finally:
            server.stdin.close()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
    return server.returncode


if __name__ == "__main__":
    sys.exit(main())
