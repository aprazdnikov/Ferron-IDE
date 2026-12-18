#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
export FERRON_BIN="${FERRON_BIN:-$PWD/target/ferron-compact/release/ferron}"
ruff=${FER_RUFF:-$(command -v ruff || true)}
if ! test -x "$ruff"; then
    echo 'Set FER_RUFF to the Ruff executable' >&2
    exit 1
fi
run_ruff() {
    ferron/tests/f5-desktop.sh ferron/tests/f64-ruff.py -v "$(realpath "$ruff"):/tools/ruff:ro" "$@"
}
run_inspections() {
    ferron/tests/f5-desktop.sh ferron/tests/f3-studio.py -e FER_SCAN=1 -e FER_INSPECTIONS="Ferron Studio Dark" "$@"
}
run_ruff
run_ruff -e FER_PARTIAL=1
run_ruff -e FER_STALE=1
run_inspections
run_inspections -e FER_STALE=1
run_inspections -e FER_OLD_VERSION=1
run_inspections -e FER_SCAN_PAGES=1
