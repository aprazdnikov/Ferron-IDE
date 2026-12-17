#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -f ferron/.local-build.sh ]]; then
    source ferron/.local-build.sh
fi
if [[ ${OS:-} == Windows_NT ]]; then
    exec python ferron/build.py "$@"
fi
exec python3 ferron/build.py "$@"
