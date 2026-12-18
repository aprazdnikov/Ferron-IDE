"""Audit committed Ferron changes without modifying the checkout or Git index."""

import argparse
import json
import os
import re
import subprocess
import tempfile
from pathlib import Path


def git(*args, env=None, data=None):
    return subprocess.check_output(["git", *args], env=env, input=data)


def resolve(ref):
    return git("rev-parse", "--verify", "--end-of-options", ref).decode().strip()


def changes(base, candidate):
    return sorted(
        filter(
            None,
            git("diff", "--no-renames", "--name-only", "-z", base, candidate)
            .decode()
            .split("\0"),
        )
    )


def audit_gpui(candidate, expected):
    tree = resolve(candidate + ":vendor/gpui")
    patch = git("show", candidate + ":ferron/gpui-1.33.patch")
    with tempfile.TemporaryDirectory() as directory:
        env = dict(os.environ, GIT_INDEX_FILE=str(Path(directory) / "index"))
        git("read-tree", tree, env=env)
        git("apply", "--cached", "--reverse", env=env, data=patch)
        if git("write-tree", env=env).decode().strip() != expected:
            raise ValueError("GPUI differs from the documented upstream tree")
        git("apply", "--cached", env=env, data=patch)
        if git("write-tree", env=env).decode().strip() != tree:
            raise ValueError("GPUI patch does not reproduce vendor/gpui")
    for source, operation, count in (
        ("gpui_windows/src/util.rs", 'format!("ferron:url={url}")', 1),
        ("gpui_windows/src/platform.rs", "windows_credentials_target_name(url)", 3),
        ("gpui_macos/src/platform.rs", 'format!("ferron:{url}")', 4),
        ("gpui_linux/src/linux/platform.rs", "let url = credential_key(url);", 3),
    ):
        contents = git("show", candidate + ":vendor/gpui/crates/" + source).decode()
        if contents.count(operation) != count:
            raise ValueError(f"Check credential isolation after updating {source}")
    return tree


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", default="HEAD")
    parser.add_argument("--previous", required=True)
    parser.add_argument(
        "--gpui-tree", help="For historical commits without a GPUI tree in UPSTREAM.md"
    )
    parser.add_argument("--main", default="origin/main")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    candidate, previous, mainline = [
        resolve(ref + "^{commit}") for ref in (args.candidate, args.previous, args.main)
    ]
    docs = git("show", candidate + ":ferron/UPSTREAM.md").decode()
    tag = re.search(r"`(ferron-base/zed-v[0-9.]+)`", docs)[1]
    expected = re.search(r"Исходное дерево Git \| `([a-f0-9]{40})`", docs)[1]
    gpui = (
        args.gpui_tree
        or re.search(r"Исходное дерево GPUI \| `([a-f0-9]{40})`", docs)[1]
    )
    if resolve(tag + "^{tree}") != expected:
        raise ValueError("Zed base tag does not match UPSTREAM.md")
    git("merge-base", "--is-ancestor", mainline, candidate)
    git("diff", "--check", previous, candidate)
    shared = set(git("ls-tree", "-r", "--name-only", "-z", tag).decode().split("\0"))
    delta = changes(previous, candidate)
    touched = changes(tag, candidate)
    report = {
        "candidate": candidate,
        "main": mainline,
        "previous": previous,
        "tag": tag,
        "tree": expected,
        "gpui_base": gpui,
        "gpui": audit_gpui(candidate, gpui),
        "since_main": changes(mainline, candidate),
        "since_previous": delta,
        "shared": sorted(shared.intersection(touched)),
        "shared_since_previous": sorted(shared.intersection(delta)),
        "vendor_since_previous": [path for path in delta if path.startswith("vendor/")],
        "total": len(touched),
    }
    result = json.dumps(report, indent=2, ensure_ascii=False) + "\n"
    if args.output:
        args.output.write_text(result, encoding="utf-8")
    else:
        print(result, end="")


if __name__ == "__main__":
    main()
