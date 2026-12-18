#!/usr/bin/env bash
# Run from a checkout with the offline F5/F9 fixtures, optionally against FERRON_BIN.
set -euo pipefail
cd "$(dirname "$0")/../.."
qa=${FER_QA:-"$PWD/target/fer22/qa-tools"}
desktop=ferron/tests/f5-desktop.sh
node=$(dirname "$(dirname "$(readlink -f /usr/local/bin/node)")")
rust=$(rustc --print sysroot)
java_extension=${FER_JAVA_EXTENSION:-"$PWD/target/junit-languages/java"}
for fixture in "$qa/js-debug" "$node/bin/node" "$qa/java-lsp-proxy" "$qa/java-debug.jar" \
    "$java_extension/extension.toml" "$qa/jdtls/bin/jdtls" "$rust/bin/rustc" \
    "$qa/local/usr/lib/go-1.26/bin/go" "$qa/local/usr/share/go-1.26/src" \
    /etc/java-25-openjdk /usr/lib/jvm/java-25-openjdk-amd64/bin/javac; do
    if [[ ! -e "$fixture" ]]; then
        printf 'Missing Linux test fixture: %s\n' "$fixture" >&2
        exit 1
    fi
done

"$desktop" ferron/tests/f34-detection.py -e FER_BRANCH=1
"$desktop" ferron/tests/f5-toml.py
"$desktop" ferron/tests/f8-dap.py -v "$qa/js-debug:/js-debug:ro" -v "$node:/node:ro" \
    -e PATH=/node/bin:/tools:/deps/bin:/usr/bin:/bin
# The unprivileged container user has no writable home for the Eclipse launcher.
"$desktop" ferron/tests/f8-dap.py -e FER_JAVA=1 -e JAVA_TOOL_OPTIONS=-Duser.home=/tmp \
    -e JAVA_HOME=/usr/lib/jvm/java-25-openjdk-amd64 -e JDTLS_HOME=/jdtls \
    -e PATH=/jdtls/bin:/tools:/deps/bin:/usr/bin:/bin \
    -v /etc/java-25-openjdk:/etc/java-25-openjdk:ro -v /etc/alternatives:/etc/alternatives:ro \
    -v "$qa/java-lsp-proxy:/tools/java-lsp-proxy:ro" -v "$qa/java-debug.jar:/tools/java-debug.jar:ro" \
    -v "$java_extension:/java-extension:ro" -v "$qa/jdtls:/jdtls:ro"
"$desktop" ferron/tests/f9-sdk.py -v "$qa/local/usr/lib/go-1.26:/sdk/go:ro" \
    -v "$qa/local/usr/share/go-1.26:/share/go-1.26:ro" \
    -v /etc/ssl/certs/ca-certificates.crt:/etc/ssl/certs/ca-certificates.crt:ro \
    -v /usr/local/bin:/usr/local/bin:ro -v "$node:$node:ro" -v "$rust:/sdk/rust:ro"
