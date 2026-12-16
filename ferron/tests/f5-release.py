"""Test signed catalog updates with disposable approvals and a loopback server."""

import hashlib
import json
import subprocess
import tempfile
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread

catalog = Path(__file__).resolve().parents[1] / "catalog"
release = catalog / "release.sh"


def run(*command, success=True):
    result = subprocess.run(command, check=False, capture_output=True, text=True)
    assert (result.returncode == 0) == success, result
    return result.stdout.strip()


def test(directory):
    private = directory / "key"
    public = directory / "public"
    run("openssl", "genrsa", "-out", private, "2048")
    run("openssl", "pkey", "-in", private, "-pubout", "-out", public)
    output = directory / "publications"
    source = directory / "source"
    rights = directory / "review"
    active = directory / "active"
    data = json.loads((catalog / "packages.json").read_bytes())
    versions = []
    for packages in [data[:1], data]:
        source.write_text(json.dumps(packages))
        digest = hashlib.sha256(source.read_bytes()).hexdigest()
        review = {"sha256": digest, "approved": {}}
        rights.write_text(json.dumps(review))
        run(release, "sign", source, rights, private, output, success=False)
        for package in packages:
            manifest = package["manifest"]
            review["approved"][manifest["id"] + "@" + manifest["version"]] = (
                "fixture only"
            )
        rights.write_text(json.dumps(review))
        assert run(release, "sign", source, rights, private, output) == digest
        versions.append(digest)
    old, new = versions
    with ThreadingHTTPServer(
        ("127.0.0.1", 0), partial(SimpleHTTPRequestHandler, directory=output)
    ) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:

            def fetch(version, success=True):
                run(
                    release,
                    "fetch",
                    f"http://127.0.0.1:{server.server_port}",
                    version,
                    public,
                    active,
                    success=success,
                )
                assert hashlib.sha256(active.read_bytes()).hexdigest() == (
                    version if success else old
                )

            fetch(old)
            snapshot = output / new / "packages.json"
            snapshot.write_bytes(b"[]")
            fetch(new, False)
            snapshot.write_bytes(source.read_bytes())
            signature = output / new / "packages.sig"
            original = signature.read_bytes()
            signature.write_bytes((output / old / "packages.sig").read_bytes())
            fetch(new, False)
            signature.write_bytes(original)
            fetch(new)
            fetch(old)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        test(Path(directory))
    print("Catalog approval, signature, update and rollback PASS")
