#!/usr/bin/python3 -I
"""Local F02.1 transport fixture. Only accepts system.hello in a temporary profile."""

import json
import os
import socket
import sys
import time
from pathlib import Path

home = Path(os.environ["AGENT_HUB_ISOLATED_PROFILE"])
assert home == Path.home() and (home / "hello.jsonl").is_file()
assert "FERRON_FAKE_SECRET" not in os.environ
with (home / "calls").open("a") as log:
    print(sys.argv[1], file=log)
if (home / "slow").exists():
    time.sleep(2.58)
if sys.argv[1:] == ["--help"]:
    print("agent-hub --version --capabilities-json --service")
elif sys.argv[1:] == ["--version"]:
    print("agent-hub 1.6.0")
elif sys.argv[1:] == ["--capabilities-json"]:
    print(json.dumps(dict(app_version="1.6.0", features=["desktop_open"], ipc_versions=["1.0"])))
elif sys.argv[1:] == ["--open-desktop"]:
    assert Path(os.environ["XDG_DATA_HOME"]) == home / "data"
elif sys.argv[1:] == ["--service"]:
    if (home / "lose").exists():
        sys.exit(1)
    request, reply = (home / "hello.jsonl").read_text().splitlines()
    time.sleep(0.1)
    with socket.socket(socket.AF_UNIX) as server:
        server.settimeout(4)
        runtime = home / "data/agent-hub/run"
        runtime.mkdir(mode=0o700, parents=True, exist_ok=True)
        os.umask(0o177)
        server.bind(str(runtime / "ferron.sock"))
        server.listen()
        for _ in range(2):
            stream, _ = server.accept()
            with stream:
                stream.settimeout(2)
                with stream.makefile("rb") as reader:
                    assert json.loads(reader.readline(4096)) == json.loads(request)
                    stream.sendall((reply + "\n").encode())
    (home / "done").touch()
else:
    sys.exit(2)
