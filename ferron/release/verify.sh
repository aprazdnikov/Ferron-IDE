#!/usr/bin/env bash
set -euo pipefail
checks=$(cd "$(dirname "$0")" && pwd)
dist=$(realpath "${1:?Supply the release directory, previous deb and Zed binary}")
previous=$(realpath "$2")
zed=$(realpath "$3")
test -x "$zed" && test -f "$previous" || exit 1
docker build -t ferron-f6-test:local - <"$checks/Dockerfile"
desktop() {
    local extra=()
    if [[ -n ${F6_SHOTS:-} ]]; then extra=(-v "$F6_SHOTS:/shots"); fi
    docker run "${extra[@]}" --rm --tmpfs /tmp:exec,size=5g --network none --user 65534:65534 --cap-drop ALL \
        --security-opt no-new-privileges \
        -v "$checks:/checks:ro" -v "$zed:/Zed:ro" -v "$dist:/dist:ro" \
        -v "$previous:/previous.deb:ro" \
        -e SHELL=/bin/bash -e PATH=/usr/sbin:/usr/bin:/bin \
        -e VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json \
        -e ZED_ALLOW_EMULATED_GPU=1 ferron-f6-test:local "$@"
}
desktop python3 -u /checks/check.py
desktop bash -ec 'tar -xzf /dist/*x86_64.tar.gz -C /tmp; python3 -u /checks/benchmark.py /Zed /tmp/usr/libexec/ferron-editor'
