#!/usr/bin/env bash
set -euo pipefail
checks=$(cd "$(dirname "$0")" && pwd)
if [[ ${1:-} == --compare ]]; then
    baseline=$(realpath "${2:?Supply baseline and candidate executables}")
    candidate=$(realpath "${3:?Supply candidate executable}")
    for binary in "$baseline" "$candidate"; do
        [[ -f $binary && -x $binary ]] || { echo "Invalid executable: $binary" >&2; exit 1; }
    done
    mounts=(-v "$baseline:/baseline:ro" -v "$candidate:/candidate:ro")
    if [[ $# == 4 && ( $4 == --memory || $4 == --memory-lean ) ]]; then
        if [[ $4 == --memory-lean ]]; then
            mounts+=(-v "$checks/../profiles/rust-memory.json:/rust-memory.json:ro" -e FER_LEAN=1)
        fi
        rust=$(rustc --print sysroot)
        test -x "$rust/bin/rust-analyzer" || { echo "Install rust-analyzer in $rust" >&2; exit 1; }
        mounts+=(-v "$rust:/rust:ro" -e FER_MEMORY=1 -e CARGO_NET_OFFLINE=true)
    elif [[ $# != 3 ]]; then
        echo "Expected --compare BASELINE CANDIDATE [--memory|--memory-lean]" >&2
        exit 1
    fi
    docker image inspect ferron-f6-test:local >/dev/null 2>&1 || docker build -t ferron-f6-test:local - <"$checks/Dockerfile"
else
    dist=$(realpath "${1:?Supply the release directory, previous deb and Zed binary}")
    previous=$(realpath "$2")
    zed=$(realpath "$3")
    test -x "$zed" && test -f "$previous" || exit 1
    docker build -t ferron-f6-test:local - <"$checks/Dockerfile"
    mounts=(-v "$zed:/Zed:ro" -v "$dist:/dist:ro" -v "$previous:/previous.deb:ro")
fi
desktop() {
    local extra=()
    if [[ -n ${F6_SHOTS:-} ]]; then extra=(-v "$F6_SHOTS:/shots"); fi
    docker run "${extra[@]}" --rm --tmpfs /tmp:exec,size=5g --network none --user 65534:65534 --cap-drop ALL \
        --security-opt no-new-privileges \
        -v "$checks:/checks:ro" "${mounts[@]}" \
        -e SHELL=/bin/bash -e PATH=/rust/bin:/usr/sbin:/usr/bin:/bin \
        -e VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json \
        -e ZED_ALLOW_EMULATED_GPU=1 ferron-f6-test:local "$@"
}
if [[ $1 == --compare ]]; then
    desktop bash -ec 'cp /baseline /candidate /tmp/; python3 -u /checks/benchmark.py /tmp/baseline /tmp/candidate'
    exit 0
fi
desktop python3 -u /checks/check.py
desktop bash -ec 'tar -xzf /dist/*x86_64.tar.gz -C /tmp; cp /Zed /tmp/Zed; python3 -u /checks/benchmark.py /tmp/Zed /tmp/usr/libexec/ferron-editor'
