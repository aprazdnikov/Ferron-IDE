#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${HUB_PACKAGE:?Set HUB_PACKAGE}" "${FERRON_BIN:?Build ferron with agent_hub_ui/git-context-test}"
run_case() {
    local mode=$1 fault=${2:-} change=${3:-} directory
    local -a flags=()
    case "$change" in
        lsp-*) flags+=(-e F04_GIT_STATE=by-type -e "F04_REFRESH=${change#lsp-}") ;;
        stop) flags+=(-e F04_GIT_STATE=by-type -e F04_STOP_LSP=1) ;;
        badack|descriptors) flags+=(-e F04_GIT_STATE="$change") ;;
        expired|wrong_project) flags+=(-e F04_GIT_STATE=refusal -e F04_REFUSAL_KIND="$change") ;;
        deny-again) flags+=(-e F04_GIT_STATE=refusal -e F04_DENY_AGAIN=1) ;;
        origin-denied) flags+=(-e F04_GIT_STATE=receipt-busy -e F04_ORIGIN_ERROR=access_denied) ;;
        done-unknown) flags+=(-e F04_GIT_STATE=done-restart -e F04_LOST_EFFECT=1) ;;
        changed|removed|replaced|late|limit|near|reimport|oversize) flags+=(-e F04_GIT_STATE="$change" -e F04_GIT_FILES=1) ;;
        refusal|capacity|preview-edit|confirm-edit|by-type|inspections|comparison|rules-early|rules-late|status-gone|branch|masked|frames|longline|done-restart|compiler|receipt-busy|mismatch|forged|dequeued|legacy|kill|dirty|evicted|restart|replace|modified|staged) flags+=(-e F04_GIT_STATE="$change") ;;
        build) flags+=(-e F04_BUILD_ONLY=1) ;;
        subset|history) flags+=(-e F04_SUBSET="$change") ;;
    esac
    if [[ $change =~ ^(mixed|descriptors|origin-denied|done-unknown|build|subset|history|branch|masked|frames|longline|done-restart|compiler|receipt-busy|mismatch|forged|dequeued|legacy)$ ]]; then
        flags+=(-e F04_GIT_FILES=1 -e F04_GIT_TESTS=1
            -v "$(rustc --print sysroot):/rust:ro"
            -v /usr/libexec:/usr/libexec:ro -v /usr/include:/usr/include:ro
            -v /etc/alternatives:/etc/alternatives:ro
            -e PATH=/rust/bin:/tools:/deps/bin:/usr/bin:/bin)
    fi
    if [[ $change == edited ]]; then flags+=(-e F04_EDIT_BEFORE_LOOKUP=1); fi
    if [[ $change == revision ]]; then flags+=(-e F04_BAD_REVISION=1); fi
    directory=$(mktemp -d "${FERRON_EVIDENCE_DIR:-$PWD/target}/git-$language-$mode-$fault-$change.XXXXXXXX")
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
        freshness)
            for change in lsp-preview lsp-confirm lsp-unrelated stop descriptors badack refusal expired wrong_project deny-again origin-denied done-unknown compiler; do
                run_case shared "" "$change"
            done
            run_case shared-queue "" lsp-confirm
            run_case shared-queue "" mismatch
            run_case isolated-queue "" badack ;;
        review)
            for change in preview-edit confirm-edit near reimport oversize refusal done-restart receipt-busy compiler changed by-type comparison; do
                run_case shared "" "$change"
            done
            run_case isolated-queue "" done-restart
            for change in confirm-edit capacity forged; do run_case shared-queue "" "$change"; done ;;
        normal) for mode in isolated shared isolated-queue shared-queue; do run_case "$mode"; done ;;
        mixed) for mode in isolated shared isolated-queue shared-queue; do run_case "$mode" "" mixed; done ;;
        origin)
            run_case shared-queue "" dequeued
            run_case isolated-queue "" legacy ;;
        sources)
            for change in inspections comparison changed removed replaced late limit rules-early rules-late status-gone branch masked frames longline; do
                run_case shared "" "$change"
            done
            run_case shared-queue "" late ;;
        failures)
            run_case isolated "" build
            run_case shared "" subset
            run_case isolated "" history ;;
        restart)
            run_case shared "" staged
            run_case shared "" modified
            run_case isolated "" kill
            for fault in tasks.create git.prepare tasks.start; do run_case isolated "$fault" restart; done
            run_case isolated-queue queue.enqueue restart
            run_case shared "" dirty
            run_case isolated tasks.create replace
            run_case isolated tasks.create evicted ;;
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
        *) echo "Usage: $0 [normal|recovery|extended|restart|mixed|failures|sources|review|freshness|origin]" >&2; exit 2 ;;
    esac
done
