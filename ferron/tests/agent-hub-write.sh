#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${FERRON_TEST_HUB:?Set FERRON_TEST_HUB to the isolated Hub delivery binary}"
test -x "$FERRON_TEST_HUB"
sha256sum "$FERRON_TEST_HUB"
case "${1:-all}" in
    run42)
        shift
        if (( $# == 0 )); then echo 'Provide at least one editor scenario' >&2; exit 2; fi
        scenarios=()
        for mode in "$@"; do
            case "$mode" in
                create-newer|create-identical-recovered|create-race-recovered|refactor-create-resubmit|refactor-create-scope)
                    scenarios+=("explain-$mode") ;;
                *) echo "Unknown editor scenario $mode" >&2; exit 2 ;;
            esac
        done ;;
    editor-import) scenarios=(explain-closed-files explain-alt-enter) ;;
    editor-creation) scenarios=(explain-create-race-recovered explain-create-identical-recovered explain-create-race explain-create-identical explain-create-newer explain-refactor-create-resubmit explain-create-existing explain-create-equal explain-create-lookup
        explain-refactor-create-changed explain-refactor-create-untouched explain-refactor-create-scope explain-edit-primary
        explain-restart explain-restart-{denied,replaced,unknown,drop,stale}) ;;
    editor-targets) scenarios=(explain-choose explain-create explain-create-lost explain-create-busy
        explain-create-cancel explain-edit-busy-list explain-edit-busy-newer explain-edit-busy-options
        explain-edit-busy-mixed explain-edit-busy-external) ;;
    editor-actions) scenarios=(explain-{refactor,tests,documentation,review}-{menu,palette}
        explain-find-same explain-same) ;;
    editor-repeat-confirm) scenarios=(explain-{same,find-same}-{start,queue}) ;;
    explain-selection) scenarios=(explain-saved explain-palette explain-stale explain-dirty
        explain-switch explain-cancel explain-revoke explain-root) ;;
    editor-recovery) scenarios=(explain-restore explain-same explain-edit-ok explain-edit-busy
        explain-edit-unavailable-twice explain-edit-outcome_unknown explain-edit-revision
        explain-edit-task_id explain-edit-busy-root explain-edit-busy-revoke explain-edit-busy-finish
        explain-edit-refused explain-edit-busy-newer) ;;
    find-errors) scenarios=(explain-find-saved explain-find-palette) ;;
    find-errors-confirm) scenarios=(explain-find-start explain-find-queue) ;;
    panel-resend) scenarios=(panel-enqueue-live-error-busy-resend-found panel-enqueue-live-error-busy-resend-finish) ;;
    explain-confirm) scenarios=(explain-start explain-queue) ;;
    panel-receipts) scenarios=(panel-direct-found panel-direct-unknown panel-direct-foreign panel-direct panel-direct-denied panel-direct-swap) ;;
    step-drafts) scenarios=(step-retry step-resume step-drop-retry step-drop-resume step-unknown-retry step-unknown-resume step-switch-retry step-switch-resume step-edited-retry step-edited-resume step-edited-drop-retry step-edited-drop-resume step-edited-unknown-retry step-edited-unknown-resume step-escape-unknown-retry step-escape-unknown-resume
        step-options-unknown-retry step-options-unknown-resume
        step-options-text-unknown-retry step-options-text-unknown-resume) ;;
    panel-revisions) scenarios=(panel-renewed panel-dirty-resaved-escape panel-dirty-resaved-options-escape panel-direct panel-direct-denied panel-direct-swap) ;;
    panel-drafts) scenarios=(panel-dirty-open panel-dirty-escape panel-dirty-options panel-dirty-options-escape panel-dirty-panel panel-dirty-panel-escape panel-dirty-panel-options panel-dirty-panel-options-escape) ;;
    panel-options) scenarios=(panel-options-model panel-options-mode panel-options-effort panel-options-empty) ;;
    panel-regrant) scenarios=(panel-restart-again panel-restart-refuse panel-restart-drop panel-restart-swap) ;;
    panel-restart) scenarios=(panel-restart panel-restart-denied panel-restart-replaced panel-restart-unknown) ;;
    panel-preview) scenarios=(panel-rules panel-legacy panel-without-confirm panel-without-snapshot) ;;
    panel-enqueue)
        scenarios=(panel-enqueue panel-enqueue-restricted panel-enqueue-without-enqueue
            panel-enqueue-revoked-action panel-enqueue-changed panel-enqueue-live
            panel-enqueue-manual panel-enqueue-foreign panel-enqueue-bad-revision
            panel-enqueue-restart panel-enqueue-restart-again panel-enqueue-restart-denied
            panel-enqueue-restart-replaced panel-enqueue-fast panel-enqueue-removed
            panel-enqueue-edit-same panel-enqueue-edit-live-same panel-enqueue-edit-other
            panel-enqueue-edit-live-other panel-enqueue-edit-removed panel-enqueue-edit-live-removed
            panel-enqueue-receipt-task panel-enqueue-receipt-revision panel-enqueue-receipt-twice
            panel-enqueue-receipt-project panel-enqueue-receipt-project-denied
            panel-enqueue-live-error-busy panel-enqueue-live-error-unavailable
            panel-enqueue-live-error-outcome_unknown panel-enqueue-live-error-busy-twice
            panel-enqueue-live-error-unavailable-twice
            panel-enqueue-live-bad-task panel-enqueue-live-bad-revision
            panel-enqueue-live-bad-task-twice panel-enqueue-live-bad-revision-twice
            panel-enqueue-manual-bad-task panel-enqueue-manual-bad-revision
            panel-enqueue-manual-bad-task-twice panel-enqueue-manual-bad-revision-twice
            panel-enqueue-receipt-project-replaced panel-enqueue-stale)
        ;;
    panel-editor|panel-normal) scenarios=("$1") ;;
    panel-refusals) scenarios=(panel-busy panel-undo panel-outcome_unknown) ;;
    panel-confirm) scenarios=(panel-confirm) ;;
    selection-length) scenarios=(length-16384 length-16385 menu-16384 menu-16385) ;;
    selection-checks) scenarios=(context-selection-saved context-selection-part context-selection-line context-selection-multi context-selection-ru context-selection-form context-selection-dirty context-selection-private context-selection-ignored context-selection-change context-selection-edit context-selection-neighbor context-selection-remove context-selection-cancel) ;;
    context-checks) scenarios=(context context-rules context-policy context-isolate context-late context-stale_rules context-1.0 context-1.1 context-revoke context-ascii context-utf8 context-limit_exceeded context-source context-options context-checkout context-preview-wrong context-rules-wrong context-rules-project context-final-rules context-replace-root context-instructions context-rules-instructions context-rules-ascii context-rules-utf8 context-access-extra context-verification context-workflow) ;;
    all) scenarios=(context queues archive-receipt pause preflight allow deny decision-receipt questions windows answer-revision race cycle conflict started legacy partial dual-draft short-lease lease-aba lease-denied lease-reverse lease-restricted claim message-claim message-late reservation review-status queue-edge edge limit31 limit32 step visit replace stale_revision outcome_unknown operation_conflict) ;;
    legacy-owner|context|telegram|ide-first|telegram-race|slots|queues|archive-receipt|pause|preflight|allow|deny|decision-receipt|questions|windows|answer-revision|race|cycle|conflict|started|legacy|partial|dual-draft|short-lease|lease-aba|lease-denied|lease-reverse|lease-restricted|claim|message-claim|message-late|reservation|review-status|queue-edge|edge|limit31|limit32|step|visit|replace|stale_revision|outcome_unknown|operation_conflict) scenarios=("$1") ;;
    *) echo "Usage: $0 [run42|editor-import|editor-creation|editor-targets|editor-actions|editor-repeat-confirm|explain-selection|explain-confirm|legacy-owner|context|telegram|ide-first|telegram-race|slots|queues|archive-receipt|pause|preflight|allow|deny|decision-receipt|questions|windows|answer-revision|race|cycle|conflict|started|legacy|partial|dual-draft|short-lease|lease-aba|lease-denied|lease-reverse|lease-restricted|claim|message-claim|message-late|reservation|review-status|queue-edge|edge|limit31|limit32|step|visit|replace|stale_revision|outcome_unknown|operation_conflict|context-checks|selection-length|selection-checks|panel-confirm|panel-refusals|panel-receipts|step-drafts|panel-revisions|panel-drafts|panel-options|panel-regrant|panel-restart|panel-preview|panel-editor|panel-enqueue|panel-normal|all]" >&2; exit 2 ;;
esac
jobs_limit=${FERRON_TEST_JOBS:-1}
workers=()
failed=0
wait_batch() {
    for worker in "${workers[@]}"; do
        wait "$worker" || failed=1
    done
    workers=()
}
for scenario in "${scenarios[@]}"; do
    flags=()
    case "$scenario" in
        explain-*)
            flags=(-e F03_LIVE_QUEUE=context -e F04_PROBE=selection-confirm -e FERRON_TEST_CONTEXT_CONFIRM=1)
            case $scenario in
                explain-*-same-start|explain-same-start|explain-*-same-queue|explain-same-queue)
                    action=${scenario#explain-}
                    panel=editor
                    if [[ $action == *-queue ]]; then panel=enqueue-live; fi
                    flags+=(-e "F04_EXPLAIN=${action%-*}" -e "F04_PANEL_CASE=$panel") ;;
                explain-alt-enter) flags+=(-e F04_ALT_LSP=1 -e F04_ALT_ENTER=1 -e F04_EXPLAIN=create -e F04_PANEL_CASE=normal) ;;
                explain-closed-files) flags+=(-e F04_CLOSED_FILES=1 -e F04_EXPLAIN=create -e F04_PANEL_CASE=normal) ;;
                explain-restart*) flags+=(-e F04_EXPLAIN=create-lost -e "F04_PANEL_CASE=${scenario#explain-}") ;;
                explain-find-start) flags+=(-e F04_EXPLAIN=find-palette -e F04_PANEL_CASE=editor) ;;
                explain-find-queue) flags+=(-e F04_EXPLAIN=find-menu -e F04_PANEL_CASE=enqueue-live) ;;
                explain-start) flags+=(-e F04_EXPLAIN=palette -e F04_PANEL_CASE=editor) ;;
                explain-queue) flags+=(-e F04_EXPLAIN=menu -e F04_PANEL_CASE=enqueue-live) ;;
                *) flags+=(-e "F04_EXPLAIN=${scenario#explain-}" -e F04_PANEL_CASE=normal) ;;
            esac ;;
        panel-*)
            flags=(-e F03_LIVE_QUEUE=context -e F04_PROBE=selection-confirm -e FERRON_TEST_CONTEXT_CONFIRM=1)
            if [[ $scenario == panel-direct* ]]; then flags+=(-e F04_REFUSAL=outcome_unknown); fi
            if [[ $scenario == panel-busy || $scenario == panel-undo || $scenario == panel-outcome_unknown ]]; then
                flags+=(-e "F04_REFUSAL=${scenario#panel-}")
            elif [[ $scenario != panel-confirm ]]; then
                flags+=(-e "F04_PANEL_CASE=${scenario#panel-}")
            elif [[ -n ${FERRON_FIXTURE_OWNER:-} ]]; then
                flags+=(-v "$(realpath "$FERRON_FIXTURE_OWNER"):/opt/fixture-owner:ro")
            fi ;;
        length-*|menu-*)
            flags=(-e F03_LIVE_QUEUE=context -e F04_PROBE=selection-saved -e F04_EXPLAIN=create -e F04_PANEL_CASE=normal -e "F04_LENGTH=${scenario#*-}")
            if [[ $scenario == menu-* ]]; then flags+=(-e F04_LENGTH_MENU=1); fi ;;
        step-*) flags=(-e F03_LIVE_QUEUE=step -e "F03_STEP=${scenario#step-}") ;;
        cycle) ;;
        context-*) flags=(-e F03_LIVE_QUEUE=context -e "F04_PROBE=${scenario#context-}") ;;
        context|telegram|ide-first|telegram-race|slots|queues|archive-receipt|pause|preflight|allow|deny|decision-receipt|questions|windows|answer-revision|race) flags=(-e "F03_LIVE_QUEUE=$scenario") ;;
        legacy-owner) flags=(-e F03_LEGACY_OWNER=1 -e F03_CONFLICT=1) ;;
        started) flags=(-e F03_STARTED=1 -e F03_CONFLICT=1) ;;
        conflict) flags=(-e F03_CONFLICT=1) ;;
        *) flags=(-e "F03_RECOVERY=$scenario") ;;
    esac
    for language in ru-RU en-US; do
        echo "F03.2 $scenario $language"
        ./ferron/tests/f5-desktop.sh ferron/tests/agent-hub-project.py \
            -e "G02_LANGUAGE=$language" -e F03_WRITE=1 "${flags[@]}" \
            -v "$(realpath "$FERRON_TEST_HUB"):/opt/agent-hub:ro" &
        workers+=("$!")
        if (( ${#workers[@]} >= jobs_limit )); then wait_batch; fi
    done
done
wait_batch
exit "$failed"
