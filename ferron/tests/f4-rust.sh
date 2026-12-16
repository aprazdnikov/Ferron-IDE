#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
toolchain=$(rustc --print sysroot)
test -x "$toolchain/bin/rust-analyzer" || {
    echo 'Install rust-analyzer for the repository toolchain with rustup component add rust-analyzer' >&2
    exit 1
}
exec ./ferron/tests/f5-desktop.sh ferron/tests/f4-rust.py \
    -v "$toolchain:/rust:ro" -v /usr/libexec/gcc:/usr/libexec/gcc:ro \
    -e RUSTFLAGS=-Clinker=gcc -e CARGO_NET_OFFLINE=true -e RUSTC=/rust/bin/rustc "$@"
