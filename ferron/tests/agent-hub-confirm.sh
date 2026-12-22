#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
package=${HUB_PACKAGE:?Set HUB_PACKAGE to the isolated 58eac6f delivery}
(
    cd "$package"
    sha256sum --quiet -c - <<'HASH'
aa1caf1cf7f225fa83133af8bd45d149c44e9a13a549ba19645b7aecc7768ee1  DELIVERY.SHA256SUMS
7777bd49f8dbc38875355beadd26e27c5fd4550ca5d95f7bd5128a00a1fd0116  CLIENT.SHA256SUMS
d52bb3b23dd7c44d67bf5c4541ddd08675a9f61477e388e41a39dab8abdb7b2c  protocol/ferron/v1/SHA256SUMS
HASH
    sha256sum --quiet -c DELIVERY.SHA256SUMS
    sha256sum --quiet -c CLIENT.SHA256SUMS
    cd protocol/ferron/v1
    sha256sum --quiet -c SHA256SUMS
)
mkdir -p target
work=$(mktemp -d "$PWD/target/confirm.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cp -R "$package"/{Cargo.toml,Cargo.lock,crates,protocol} "$work/"
mkdir -p "$work/crates/hub-client/examples"
cp ferron/tests/agent-hub-confirm.rs "$work/crates/hub-client/examples/ferron.rs"
export CARGO_TARGET_DIR="$PWD/target/hub-confirm"
cargo build --manifest-path "$work/Cargo.toml" --locked --offline -p hub-client --example ferron
export FERRON_CONFIRM_CLIENT="$CARGO_TARGET_DIR/debug/examples/ferron"
python3 -I ferron/tests/agent-hub-confirm.py -v
bash "$package/scripts/ferron-g03-check.sh" confirm
deps=()
if [[ -n ${G03_X11_PREFIX:-} ]]; then
    deps+=(--ro-bind "$(realpath "$G03_X11_PREFIX")" /x11)
fi
bwrap --die-with-parent --unshare-net --unshare-pid --clearenv \
    --ro-bind /usr /usr --ro-bind /etc /etc --ro-bind /bin /bin \
    --ro-bind /lib /lib --ro-bind-try /lib64 /lib64 \
    --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix \
    --ro-bind "$(realpath "$package")" /delivery --chdir /delivery "${deps[@]}" \
    --ro-bind "$FERRON_CONFIRM_CLIENT" /client \
    --ro-bind "$PWD/ferron/tests/agent-hub-confirm-live.py" /exercise.py \
    --setenv HOME /tmp --setenv LANG C.UTF-8 --setenv PATH /x11/bin:/usr/bin:/bin \
    --setenv LD_LIBRARY_PATH /x11/lib/x86_64-linux-gnu:/x11/lib \
    /usr/bin/python3 -I -u /exercise.py /delivery/agent-hub
