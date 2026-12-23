#!/usr/bin/env bash
set -euo pipefail
: "${HUB_PACKAGE:?Set HUB_PACKAGE}" "${FERRON_BIN:?Build ferron with agent_hub_ui/git-context-test}"
for language in ru-RU en-US; do
    for mode in isolated shared isolated-queue shared-queue; do
        directory=$(mktemp -d "$PWD/target/git-$language-$mode.XXXXXXXX")
        echo "$directory"
        chmod 777 "$directory"
        bash ferron/tests/f5-desktop.sh ferron/tests/agent-hub-project.py \
            -e LP_NUM_THREADS=2 -e G02_LANGUAGE="$language" -e F03_WRITE=1 \
            -e FERRON_TEST_CONTEXT_CONFIRM=1 -e F04_EXPLAIN=create \
            -e F04_PROBE=selection-confirm -e FERRON_TEST_GIT_TRACE=1 -e F04_GIT="$mode" \
            -v "$directory:/screens" -v "$HUB_PACKAGE/agent-hub-prepared:/opt/agent-hub:ro" \
            -v "$HUB_PACKAGE/scripts:/opt/scripts:ro" 2>&1 | tee "$directory/log"
        grep -Fx "PASS prepared $mode" "$directory/log"
    done
done
