#!/usr/bin/env bash
# Linux, Ubuntu 26.04 Docker image and the dependencies used by f5-desktop.sh.
# Build Ferron with cargo build --locked -p zed --bin ferron first.
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${FERRON_TEST_HUB:?Set FERRON_TEST_HUB to the isolated Hub delivery binary}"
case "${1:-both}" in
    open|closed) scenarios=("$1") ;;
    both) scenarios=(open closed) ;;
    *) echo "Usage: $0 [open|closed|both]" >&2; exit 2 ;;
esac
test -x "$FERRON_TEST_HUB"
sha256sum "$FERRON_TEST_HUB"
mkdir -p target
artifacts=$(mktemp -d "$PWD/target/g02-resume.XXXXXXXX")
trap 'rm -rf "$artifacts"' EXIT
cargo test --locked -p agent_hub --features ferron-tests --lib --no-run \
    --message-format=json-render-diagnostics >"$artifacts/build.jsonl"
probe=$(python3 - "$artifacts/build.jsonl" <<'PY'
import json
import sys
with open(sys.argv[1]) as output:
    [probe] = [item["executable"] for item in map(json.loads, output)
               if item.get("executable") and item["target"]["name"] == "agent_hub"
               and item["profile"]["test"]]
print(probe)
PY
)
# Keep raw frames (including Desktop grant identifiers) inside the temporary container.
for scenario in "${scenarios[@]}"; do
    echo "G02 Desktop: $scenario"
    ./ferron/tests/f5-desktop.sh ferron/tests/agent-hub-project.py \
        -e "G02_RESUME=$scenario" -v "$probe:/opt/ferron-test:ro" \
        -v "$(realpath "$FERRON_TEST_HUB"):/opt/agent-hub:ro"
done
