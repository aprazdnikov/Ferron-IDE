#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
package=${HUB_PACKAGE:?Set HUB_PACKAGE to the isolated queue delivery}
(
    cd "$package"
    sha256sum --quiet -c - <<'HASH'
aff963d4d78dc50c3a68abc632800040709ed6df9e20c219b651610ac0672587  DELIVERY.SHA256SUMS
616f1ce85f3f582f8c3a648efdfd7dab812f77f85152af2a03db4339e7186c52  CLIENT.SHA256SUMS
10ce640e31c1a09ea443b7e1d0d00e1898e808f5283a09c57ffefe6d18760f50  protocol/ferron/v1/SHA256SUMS
HASH
    sha256sum --quiet -c DELIVERY.SHA256SUMS
    sha256sum --quiet -c CLIENT.SHA256SUMS
    cd protocol/ferron/v1
    sha256sum --quiet -c SHA256SUMS
)
for crate in hub-client hub-protocol; do
    diff -qr "$package/crates/$crate/src" "vendor/agent-hub/crates/$crate/src"
done
diff -qr "$package/protocol/ferron/v1" ferron/tests/fixtures/agent-hub/v1
cargo build --locked --offline -p agent_hub --features context-queue-test --example selection_queue
FERRON_QUEUE_CLIENT="${CARGO_TARGET_DIR:-$PWD/target}/debug/examples/selection_queue"
deps=()
if [[ -n ${G03_X11_PREFIX:-} ]]; then
    deps+=(--ro-bind "$(realpath "$G03_X11_PREFIX")" /x11)
fi
timeout 220s bwrap --die-with-parent --unshare-net --unshare-pid --clearenv \
    --ro-bind /usr /usr --ro-bind /etc /etc --ro-bind /bin /bin \
    --ro-bind /lib /lib --ro-bind-try /lib64 /lib64 \
    --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix \
    --ro-bind "$(realpath "$package")" /delivery --chdir /delivery "${deps[@]}" \
    --ro-bind "$FERRON_QUEUE_CLIENT" /client \
    --ro-bind "$PWD/ferron/tests/agent-hub-enqueue.py" /exercise.py \
    --setenv HOME /tmp --setenv LANG C.UTF-8 --setenv PATH /x11/bin:/usr/bin:/bin \
    --setenv LD_LIBRARY_PATH /x11/lib/x86_64-linux-gnu:/x11/lib \
    /usr/bin/python3 -I -u /exercise.py /delivery/agent-hub-context-queue
