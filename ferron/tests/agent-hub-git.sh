#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
package=$(realpath "${HUB_PACKAGE:?Set HUB_PACKAGE to the 313d17a delivery}")
(
    cd "$package"
    sha256sum --quiet -c - <<'HASH'
aff963d4d78dc50c3a68abc632800040709ed6df9e20c219b651610ac0672587  DELIVERY.SHA256SUMS
616f1ce85f3f582f8c3a648efdfd7dab812f77f85152af2a03db4339e7186c52  CLIENT.SHA256SUMS
6052376a7ff08da3a2d7a3b3fe8541bc3ea6492fc08f6f49e96a4682b3804733  protocol/ferron/git-1.4/SHA256SUMS
HASH
    sha256sum --quiet -c DELIVERY.SHA256SUMS
    sha256sum --quiet -c CLIENT.SHA256SUMS
)
for crate in hub-client hub-protocol; do
    diff -qr "$package/crates/$crate/src" "vendor/agent-hub/crates/$crate/src"
done
diff -qr "$package/protocol/ferron/git-1.4" ferron/tests/fixtures/agent-hub/git-1.4
cargo build --offline --locked -p agent_hub --features git-ipc-test --example git_preview
client=$(realpath "${CARGO_TARGET_DIR:-target}/debug/examples/git_preview")
stand() {
    bwrap --die-with-parent --unshare-net --unshare-pid --clearenv \
        --ro-bind /usr /usr --ro-bind /etc /etc --ro-bind /bin /bin --ro-bind /lib /lib --ro-bind-try /lib64 /lib64 \
        --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix \
        --ro-bind "$package" /delivery --ro-bind "$client" /client \
        --ro-bind "$PWD/ferron/tests/agent-hub-git.py" /check.py \
        --ro-bind "${G03_X11_PREFIX:-/usr}" /x11 --ro-bind "$1" /owner --chdir /tmp \
        --setenv HOME /tmp --setenv LANG C.UTF-8 --setenv PATH /x11/bin:/usr/bin:/bin \
        --setenv LD_LIBRARY_PATH /x11/lib/x86_64-linux-gnu:/x11/lib \
        /usr/bin/python3 -I -u /check.py /owner "${@:2}"
}
stand "$package/agent-hub-git" shared cancel isolated revoke denied restart early
stand "${OLD_HUB_PACKAGE:-$package}/agent-hub" legacy
