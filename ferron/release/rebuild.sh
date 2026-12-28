#!/usr/bin/env bash
# Use a fresh build directory and only the dependency cache from the host.
set -euo pipefail
checks=$(cd "$(dirname "$0")" && pwd)
source_archive=$(realpath "${1:?Supply source tarball, package version and new output directory}")
version=${2:?Missing version}
workspace=$(realpath -m "${3:?Missing output directory}")
runtime=$(realpath "${APPIMAGE_RUNTIME:?Set APPIMAGE_RUNTIME}")
rtc=$(realpath "${LK_CUSTOM_WEBRTC:?Set LK_CUSTOM_WEBRTC}")
cache=${CARGO_HOME:-$HOME/.cargo}
mkdir "$workspace"
mkdir "$workspace"/{src,cache,tools}
tar -xzf "$source_archive" -C "$workspace/src"
cp -a "$cache/registry" "$cache/git" "$workspace/cache/"
cp "$(command -v cargo-about)" "$workspace/tools/"
toolchain=$(cd "$workspace/src" && rustc --print sysroot)
docker build -t ferron-f6-test:local - <"$checks/Dockerfile"
docker run --rm --network none --user "$(id -u):$(id -g)" --cap-drop ALL \
    --security-opt no-new-privileges -v "$toolchain:/rust:ro" -v "$workspace:/work" \
    -v "$workspace/tools:/tools:ro" -v "$rtc:/rtc:ro" -v "$runtime:/runtime:ro" \
    -e APPIMAGE_RUNTIME=/runtime -e LK_CUSTOM_WEBRTC=/rtc -e CARGO_NET_OFFLINE=true \
    -e FERRON_HUB_PUBLIC_KEY_HEX ferron-f6-test:local /work/src/ferron/release/linux.sh "$version" /work/out
