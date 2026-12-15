#!/bin/sh
set -eu

extension=$(CDPATH= cd "$(dirname "$0")" && pwd)
root=$(CDPATH= cd "$extension/../../.." && pwd)
output="$root/target/ferron-kotlin-dap"
: "${GRADLE_HOME:?Set GRADLE_HOME to the Gradle 9.2.1 distribution}"
gradle_home=$(CDPATH= cd "$GRADLE_HOME" && pwd)
mkdir -p "$output"
cd "$output"
work=$(mktemp -d "$output/build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT

fetch() {
    if [ ! -f "$1" ]; then
        curl --fail --location --retry 2 --output "$work/$1" "$2"
        mv "$work/$1" "$1"
    fi
    printf '%s  %s\n' "$3" "$1" | sha256sum --check
}

fetch adapter.zip https://github.com/fwcd/kotlin-debug-adapter/releases/download/0.4.4/adapter.zip \
    3874cbaded0fdb8229a381167895b0a6caf88b7adffabc690fcf5a6fb65d11b6
fetch source.tar.gz https://codeload.github.com/fwcd/kotlin-debug-adapter/tar.gz/refs/tags/0.4.4 \
    67158aa0bb8b0e00990895a53193c44aee9291828fe7c426df631975299cdae6

unzip -q adapter.zip -d "$work"
tar -xzf source.tar.gz -C "$work"
upstream="$work/kotlin-debug-adapter-0.4.4"
sources="$upstream/adapter/src/main/kotlin"
patch -l --batch --fuzz=0 -d "$sources" -p1 < "$extension/fwcd-0.4.4.patch"
libraries="$work/adapter/lib"
classpath=$(printf '%s:' "$libraries"/*.jar)
java -cp "$gradle_home/lib/*" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler \
    -no-stdlib -no-reflect -jvm-target 17 -classpath "${classpath%:}" \
    -d "$work/adapter-0.4.4.jar" "$sources"
jar uf "$work/adapter-0.4.4.jar" -C "$upstream/adapter/src/main/resources" .
cargo build --manifest-path "$extension/Cargo.toml" --locked --release \
    --target wasm32-wasip2 --target-dir "$output/cargo"
mkdir -p bin lib ferron-kotlin-dap
cp "$upstream/LICENSE" .
cp "$libraries"/*.jar lib/
cp "$work/adapter-0.4.4.jar" lib/
cp "$work/adapter/bin/kotlin-debug-adapter" bin/
chmod +x bin/kotlin-debug-adapter
cp "$extension/extension.toml" ferron-kotlin-dap/
cp -R "$extension/debug_adapter_schemas" ferron-kotlin-dap/
cp cargo/wasm32-wasip2/release/ferron_kotlin_dap.wasm ferron-kotlin-dap/extension.wasm
printf 'Kotlin DAP ready in %s\n' "$output"
