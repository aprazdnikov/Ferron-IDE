#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${HUB_PACKAGE:?Set HUB_PACKAGE}" "${FERRON_BIN:?Build ferron with agent_hub_ui/git-context-test}"
run_case() {
    local mode=$1 fault=${2:-} change=${3:-} directory
    local -a flags=()
    if [[ $change == kill || $change == dirty || $change == replace ]]; then flags+=(-e F04_GIT_STATE="$change"); fi
    if [[ $change == edited ]]; then flags+=(-e F04_EDIT_BEFORE_LOOKUP=1); fi
    if [[ $change == revision ]]; then flags+=(-e F04_BAD_REVISION=1); fi
    directory=$(mktemp -d "$PWD/target/git-$language-$mode-$fault-$change.XXXXXXXX")
    echo "$directory"
    chmod 777 "$directory"
    bash ferron/tests/f5-desktop.sh ferron/tests/agent-hub-project.py \
        -e LP_NUM_THREADS=2 -e G02_LANGUAGE="$language" -e F03_WRITE=1 \
        -e FERRON_TEST_CONTEXT_CONFIRM=1 -e F04_EXPLAIN=create \
        -e F04_PROBE=selection-confirm -e FERRON_TEST_GIT_TRACE=1 -e F04_GIT="$mode" \
        -e F04_GIT_FAULT="$fault" "${flags[@]}" \
        -v "$directory:/screens" -v "$HUB_PACKAGE/agent-hub-prepared:/opt/agent-hub:ro" \
        -v "$HUB_PACKAGE/scripts:/opt/scripts:ro" 2>&1 | tee "$directory/log"
    grep -q '^PASS ' "$directory/log"
}
for language in ru-RU en-US; do
    case ${1:-normal} in
        normal) for mode in isolated shared isolated-queue shared-queue; do run_case "$mode"; done ;;
        restart)
            run_case isolated "" kill
            run_case shared "" dirty
            run_case isolated tasks.create replace ;;
        recovery)
            for fault in tasks.create git.prepare tasks.start absent-action; do run_case isolated "$fault"; done
            run_case isolated-queue queue.enqueue
            run_case shared moved ;;
        extended)
            run_case isolated tasks.create edited
            run_case isolated tasks.start edited
            run_case isolated-queue queue.enqueue revision
            run_case isolated stale-start
            run_case isolated fetch-failed ;;
        *) echo "Usage: $0 [normal|recovery|extended|restart]" >&2; exit 2 ;;
    esac
done
