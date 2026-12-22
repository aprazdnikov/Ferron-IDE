#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${HUB_CHECKOUT:?Set HUB_CHECKOUT to a read-only Hub checkout}"
revision=$(python3 -c 'import json;print(json.load(open("vendor/agent-hub/SOURCE.json"))["commit"])')
mkdir -p target
work=$(mktemp -d "$PWD/target/executor.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
git -C "$HUB_CHECKOUT" archive "$revision" | tar -xf - -C "$work"
cp ferron/tests/agent-hub-executor.rs "$work/crates/hub-app/tests/ferron_selection.rs"
# Desktop and its owner must run from the same inode.
tail -n +2 "$work/crates/hub-app/src/main.rs" >"$work/crates/hub-app/tests/desktop_entry.inc"
cat >>"$work/crates/hub-app/Cargo.toml" <<'TOML'

[[test]]
name = "ferron_selection"
path = "tests/ferron_selection.rs"
harness = false
TOML
export CARGO_TARGET_DIR="$PWD/target/executor-test" CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0
cargo test --manifest-path "$work/Cargo.toml" --locked --offline -j 8 -p hub-app --test ferron_selection --no-run --message-format=json-render-diagnostics >"$work/build.jsonl"
python3 - "$work/build.jsonl" <<'PY'
import json,sys,shutil
with open(sys.argv[1]) as output:
    messages = [json.loads(line) for line in output]
binary, = [entry["executable"] for entry in messages if entry.get("executable")
           and entry["target"]["name"] == "ferron_selection"]
shutil.copy2(binary, "target/ferron-selection-owner")
PY
