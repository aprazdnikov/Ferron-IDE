#!/bin/sh
# A release is identified by its independently reviewed SHA-256, including for rollback.
set -eu
usage() {
    echo 'release.sh sign packages.json rights.json private.pem output-directory
release.sh fetch base-url sha256 public.pem destination.json' >&2
    exit 2
}
test "$#" = 5 || usage
case "$1" in
sign)
    digest=$(python3 - "$2" "$3" <<'PY'
import hashlib, json, sys
from pathlib import Path

data = Path(sys.argv[1]).read_bytes()
rights = json.loads(Path(sys.argv[2]).read_text())
digest = hashlib.sha256(data).hexdigest()
if rights.get("sha256") != digest:
    sys.exit("Snapshot does not match the rights review")
packages = json.loads(data)
seen = set()
for package in packages:
    manifest = package["manifest"]
    key = manifest["id"] + "@" + manifest["version"]
    evidence = rights["approved"].get(key)
    if key in seen or not isinstance(evidence, str) or not evidence.strip():
        sys.exit("Duplicate or missing distribution approval: " + key)
    seen.add(key)
if not seen or seen != set(rights["approved"]):
    sys.exit("Review does not match release contents")
print(digest)
PY
)
    mkdir -p "$5"
    stage=$(mktemp -d "$5/.prepare.XXXXXXXX")
    trap 'rm -rf "$stage"' EXIT
    cp "$2" "$stage/packages.json"
    printf '%s  %s\n' "$digest" "$stage/packages.json" | sha256sum --check --status
    openssl dgst -sha256 -sign "$4" -out "$stage/packages.sig" "$stage/packages.json"
    chmod 755 "$stage"
    mv -T "$stage" "$5/$digest"
    echo "$digest"
    ;;
fetch)
    test "${#3}" = 64 || usage
    case "$3" in *[!0-9a-f]*) usage ;; esac
    case "$2" in
        https://*) protocol=https ;;
        http://127.0.0.1:*)
            case "${2##*:}" in *[!0-9]*|"") usage ;; esac
            test "$2" = "http://127.0.0.1:${2##*:}" || usage
            protocol=http ;;
        *) usage ;;
    esac
    stage=$(mktemp -d "$(dirname "$5")/.verify.XXXXXXXX")
    trap 'rm -rf "$stage"' EXIT
    for file in packages.json packages.sig; do
        curl -q --proto "=$protocol" --fail --silent --show-error --max-time 30 \
            --max-filesize 8388608 -o "$stage/$file" "${2%/}/$3/$file"
    done
    printf '%s  %s\n' "$3" "$stage/packages.json" | sha256sum --check --status
    openssl dgst -sha256 -verify "$4" -signature "$stage/packages.sig" "$stage/packages.json"
    mv -T "$stage/packages.json" "$5"
    ;;
*) usage ;;
esac
