#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
sdk=$(mktemp -d)
trap 'rm -r "$sdk"' EXIT
(cd vendor/agent-hub && sha256sum -c SHA256SUMS)
cp -R vendor/agent-hub/. "$sdk/"
cp Cargo.lock "$sdk/"
# The standalone SDK has fewer members, so Cargo must prune the copied lock.
cargo metadata --manifest-path "$sdk/Cargo.toml" --format-version 1 >/dev/null
cargo deny --locked fetch
result=0
for workspace in . ferron/release/updater ferron/extensions/{kotlin-dap,sonar} vendor/gpui vendor/gpui/crates/gpui_web/examples/hello_web "$sdk"; do
    echo "Checking $workspace"
    cargo fetch --locked --manifest-path "$workspace/Cargo.toml"
    cargo deny --offline --locked --manifest-path "$workspace/Cargo.toml" \
        --config "$root/deny.toml" check --hide-inclusion-graph || result=1
done
exit "$result"
