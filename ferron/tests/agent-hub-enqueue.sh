#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
package=${HUB_PACKAGE:?Set HUB_PACKAGE to the isolated queue delivery}
(
    cd "$package"
    case "$(sha256sum DELIVERY.SHA256SUMS | cut -d' ' -f1)" in
        25dd89f520df8aaebb90b65fc7339bff9741fe60c8954e366398a5ffdf6f3287)
            client=328e8ed71befd57e1f1cf10afa799dbae59b60eb6959531c5f440a2df95deb92
            protocol=e93506390f92c2ae2e46de11566d9b17890644a56fc3ea4d96182e1c6aab2447 ;;
        5d3a0d15015c933accc3d1646008fc2761a1ae6c0cd9e4753aa7e74da3ad065c)
            client=d49e65be4d7141528bbf25116b62d074ec97074e36f0875f029d094a7f1325f0
            protocol=445bb82f6dbc472dbdf91dddd1992f3ff1b27408ce09f3bc72865183b5ea7ead ;;
        *) echo "Unexpected Hub delivery" >&2; exit 1 ;;
    esac
    printf '%s  CLIENT.SHA256SUMS\n%s  protocol/ferron/v1/SHA256SUMS\n' "$client" "$protocol" | sha256sum --quiet -c -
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
cp ferron/tests/agent-hub-enqueue.rs "$work/crates/hub-client/examples/ferron.rs"
export CARGO_TARGET_DIR="$PWD/target/hub-enqueue"
cargo build --manifest-path "$work/Cargo.toml" --locked --offline -p hub-client --example ferron
export FERRON_QUEUE_CLIENT="$CARGO_TARGET_DIR/debug/examples/ferron"
deps=()
if [[ -n ${G03_X11_PREFIX:-} ]]; then
    deps+=(--ro-bind "$(realpath "$G03_X11_PREFIX")" /x11)
fi
timeout 90s bwrap --die-with-parent --unshare-net --unshare-pid --clearenv \
    --ro-bind /usr /usr --ro-bind /etc /etc --ro-bind /bin /bin \
    --ro-bind /lib /lib --ro-bind-try /lib64 /lib64 \
    --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix \
    --ro-bind "$(realpath "$package")" /delivery --chdir /delivery "${deps[@]}" \
    --ro-bind "$FERRON_QUEUE_CLIENT" /client \
    --ro-bind "$PWD/ferron/tests/agent-hub-enqueue.py" /exercise.py \
    --setenv HOME /tmp --setenv LANG C.UTF-8 --setenv PATH /x11/bin:/usr/bin:/bin \
    --setenv LD_LIBRARY_PATH /x11/lib/x86_64-linux-gnu:/x11/lib \
    /usr/bin/python3 -I -u /exercise.py /delivery/agent-hub-context-queue
