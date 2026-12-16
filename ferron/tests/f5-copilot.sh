#!/bin/sh
set -eu
root=$(CDPATH= cd "$(dirname "$0")/../.." && pwd)
cd "$root"
modules=$(realpath "${1:-$root/target/f5-copilot/node_modules}")
node=$(realpath "$(command -v node)")
test -x "$modules/@github/copilot-language-server-linux-x64/copilot-language-server"
exec ./ferron/tests/f5-desktop.sh ferron/tests/f5-copilot.py \
    -v "$node:/tools/node:ro" -v "$modules:/node_modules:ro"
