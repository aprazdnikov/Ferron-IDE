#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
export ZED_HEADLESS=1
results=$(mktemp)
trap 'rm -f "$results"' EXIT
# Cargo exits successfully even when an upstream rename removes every matching test.
run_tests() {
    cargo test --locked "$@" >"$results" || { cat "$results"; exit 1; }
    cat "$results"
    for name in "$@"; do
        case "$name" in
            test_*) grep -Fq "::$name ... ok" "$results" || {
                echo "Missing passing test: $name" >&2
                exit 1
            } ;;
        esac
    done
}
run_tests -p settings --lib test_ai_opt_in_respects_project_restrictions
run_tests -p agent -p agent_servers -p remote_server --lib -- \
    test_read_file_with_line_range test_native_e2e_helper_waits_for_turn \
    test_native_cancel_withdraws_pending_acceptance \
    test_permission_rpc_cancellation_does_not_cancel_successor \
    test_load_session_replays_notifications_sent_before_response \
    test_remote_external_agent_server test_remote_external_agent_receives_env_over_stdin
run_tests -p collab --features test-support --test collab_tests test_collaborating_with_renames
./ferron/tests/f5-desktop.sh ferron/tests/f5-agent.py
