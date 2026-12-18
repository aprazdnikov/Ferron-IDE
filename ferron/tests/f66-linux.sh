#!/usr/bin/env bash
# Run in the offline Ferron desktop with two distinct Node distributions.
set -euo pipefail
cd "$(dirname "$0")/../.."
qa=${FER_QA:-"$PWD/target/fer22/qa-tools"}
node=${FER_NODE:-$(dirname "$(dirname "$(readlink -f /usr/local/bin/node)")")}
next=${FER_OTHER_NODE:-"$qa/node_modules/node-linux-x64"}
for fixture in "$qa/js-debug" "$node/bin/node" "$node/bin/npm" "$next/bin/node"; do
    if [[ ! -e "$fixture" ]]; then
        printf 'Missing SDK fixture: %s\n' "$fixture" >&2
        exit 1
    fi
done
desktop=ferron/tests/f5-desktop.sh
options=(-v "$node:/node:ro" -v "$next:/next:ro" -e PATH=/node/bin:/tools:/deps/bin:/usr/bin:/bin)
roots=(-v "$node:/frontend:ro" -v "$next:/backend:ro" -e FER_ROOTS=1)
"$desktop" ferron/tests/f23-roots.py "${options[@]}" "${roots[@]}"
"$desktop" ferron/tests/f23-roots.py "${options[@]}" "${roots[@]}" -e FER_RESTART_BUILD=1
"$desktop" ferron/tests/f66-restart.py "${options[@]}"
"$desktop" ferron/tests/f66-restart.py "${options[@]}" -v "$qa/js-debug:/js-debug:ro" -e FER_DAP=1
