"""Publish a verified draft as stable only in the final request."""
import hashlib
import json
from pathlib import Path
import subprocess


def api(endpoint, method="GET", body=None):
    command = ["gh", "api", endpoint, "--method", method]
    if body is not None:
        command.extend(["--input", "-"])
    return json.loads(subprocess.check_output(
        command, input=json.dumps(body).encode() if body is not None else None
    ))


def require(condition):
    if not condition:
        raise ValueError("Unexpected release, tag, latest version or asset inventory")


def publish(repo, tag, revision, previous, title, notes, files):
    root = "repos/" + repo
    releases = root + "/releases"
    policy = {"prerelease": True, "make_latest": "false"}
    expected = {}
    for path in files:
        require(path.is_file() and not path.is_symlink() and path.name not in expected)
        with path.open("rb") as stream:
            expected[path.name] = ("sha256:" + hashlib.file_digest(stream, "sha256").hexdigest(),
                                   path.stat().st_size)
    require(expected and notes.strip())

    def check_refs():
        require(api(root + "/commits/refs/tags/" + tag)["sha"] == revision)
        require(api(releases + "/latest")["tag_name"] == previous)

    def check_release(data, draft):
        require(data["tag_name"] == tag and data["prerelease"] is draft
                and data["draft"] is draft and data["id"] == number)
        require(len(data["assets"]) == len(expected))
        for asset in data["assets"]:
            require(asset["state"] == "uploaded")
        require({a["name"]: (a["digest"], a["size"]) for a in data["assets"]} == expected)

    check_refs()
    page = 1
    while True:
        entries = api(f"{releases}?per_page=100&page={page}")
        require(isinstance(entries, list) and all(r["tag_name"] != tag for r in entries))
        if len(entries) < 100:
            break
        page += 1
    draft = api(releases, "POST", dict(policy, draft=True, tag_name=tag,
                target_commitish=revision, name=title, body=notes))
    number = draft["id"]
    require(type(number) is int and number > 0 and draft["draft"] is True
            and draft["prerelease"] is True and draft["tag_name"] == tag and not draft["assets"])
    endpoint = releases + "/" + str(number)
    subprocess.run(["gh", "release", "upload", tag, "--repo", repo, *files], check=True)
    check_release(api(endpoint), True)
    check_refs()
    result = api(endpoint, "PATCH", dict(prerelease=False, make_latest="true", draft=False))
    check_release(result, False)
    require(api(root + "/commits/refs/tags/" + tag)["sha"] == revision)
    latest = api(releases + "/latest")
    require(latest["id"] == number)
    check_release(latest, False)
    print(result["html_url"])
