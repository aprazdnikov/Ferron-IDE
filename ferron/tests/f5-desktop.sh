#!/bin/sh
set -eu
root=$(CDPATH= cd "$(dirname "$0")/../.." && pwd)
cd "$root"
deps=${FER_USR:-"$root/target/fer-01/deps/usr"}
binary=${FERRON_BIN:-"$root/target/debug/ferron"}
test -x "$binary"
test -d "$deps"
script=$1
shift
printf 'Ferron %s\n' "$(git rev-parse --short HEAD)"
sha256sum "$binary"
# The debug build resolves assets relative to a checkout marker. Never mount the real .git.
docker run --rm --network none --user 65534:65534 --cap-drop ALL \
    --security-opt no-new-privileges -w /repo \
    -e HOME=/tmp -e ZED_ALLOW_EMULATED_GPU=1 \
    -e PATH=/tools:/deps/bin:/usr/bin:/bin \
    -e LD_LIBRARY_PATH=/deps/lib/x86_64-linux-gnu \
    -e VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json \
    -v /usr/lib:/usr/lib:ro -v /usr/share:/usr/share:ro -v /usr/bin:/usr/bin:ro \
    -v "$deps:/deps:ro" \
    "$@" \
    -v "$binary:/repo/target/debug/ferron:ro" -v /dev/null:/repo/.git:ro \
    -v "$root/vendor/gpui:/repo/vendor/gpui:ro" \
    -v "$root/assets:/repo/assets:ro" -v "$root/crates:/repo/crates:ro" \
    -v "$root/ferron:/repo/ferron:ro" ubuntu:26.04 \
    python3 -u "$script"
