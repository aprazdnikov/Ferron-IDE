#!/bin/sh
set -eu
extension=$(CDPATH= cd "$(dirname "$0")" && pwd)
root=$(CDPATH= cd "$extension/../../.." && pwd)
output="$root/target/ferron-sonar"
mkdir -p "$output/bin" "$output/lib" "$output/ferron-sonar"
cd "$output"
work=$(mktemp -d "$output/download.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
fetch() {
    if [ ! -f "lib/$1" ]; then
        curl --fail --location --retry 2 --proto '=https' -o "$work/$1" \
            "https://repo.maven.apache.org/maven2/org/sonarsource/$2"
        printf '%s  %s\n' "$3" "$work/$1" | sha256sum --check
        mv "$work/$1" "lib/$1"
    fi
    printf '%s  %s\n' "$3" "lib/$1" | sha256sum --check
}
fetch server.jar sonarlint/ls/sonarlint-language-server/3.9.0.75429/sonarlint-language-server-3.9.0.75429.jar \
    fcb3f948c7abe692bfbf514c9ec1f1d3f21405fb3645201d359c4833032ac86f
fetch sonarpython.jar python/sonar-python-plugin/4.23.0.17664/sonar-python-plugin-4.23.0.17664.jar \
    2e748da2bbd8551f4182885a4d3d93bff618575014110d3fdaba132efd4e9692
cargo build --manifest-path "$extension/Cargo.toml" --locked --release \
    --target wasm32-wasip2 --target-dir "$output/cargo"
cp "$extension/extension.toml" ferron-sonar/
cp cargo/wasm32-wasip2/release/ferron_sonar.wasm ferron-sonar/extension.wasm
install -m 755 "$extension/bridge.py" bin/ferron-sonar
