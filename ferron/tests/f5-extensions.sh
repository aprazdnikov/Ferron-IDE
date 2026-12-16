#!/bin/sh
set -eu
root=$(CDPATH= cd "$(dirname "$0")/../.." && pwd)
cd "$root"
packages=$(realpath "${1:?Pass the directory from fer-06.sh --extensions}")
modules=$(realpath "${2:?Pass node_modules containing the HTML language server}")
node=$(readlink -f "$(command -v node)")
test -x "$modules/.bin/vscode-html-language-server"
staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
mkdir "$staging/packages"
while read -r name version checksum; do
    install -m 644 "$packages/$name-$version.tar.gz" "$staging/packages/"
done < ferron/tests/extensions.lock
./ferron/tests/f5-desktop.sh ferron/tests/f5-extensions.py \
    -v "$node:/tools/node:ro" -v "$staging/packages:/packages:ro" -v "$modules:/node_modules:ro"
