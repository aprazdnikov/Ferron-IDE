#!/bin/sh
set -eu

if [ "$#" -eq 2 ] && [ "$1" = --prepare-delve ] && [ -n "$2" ]; then
    if [ "$(uname -sm)" != "Linux x86_64" ]; then
        echo "This archive is for Linux x86_64 only." >&2
        exit 1
    fi
    version=v0.0.4
    checksum=85a09ddb405aa464baf0aca34ae8e756742e4a5328d23689bab3f214937c4981
    directory="$2/debug_adapters/delve-shim-dap/delve-shim-dap_$version"
    mkdir -p "$directory"
    temp=$(mktemp -d "$directory/.download.XXXXXXXX")
    trap 'rm -rf "$temp"' EXIT
    curl -fsSL --proto '=https' --max-time 90 \
        "https://github.com/zed-industries/delve-shim-dap/releases/download/$version/delve-shim-dap-x86_64-unknown-linux-gnu.tar.gz" \
        -o "$temp/archive.tar.gz"
    (cd "$temp" && printf '%s  archive.tar.gz\n' "$checksum" | sha256sum -c -)
    tar -xOzf "$temp/archive.tar.gz" delve-shim-dap > "$temp/adapter"
    chmod 755 "$temp/adapter"
    destination="$directory/delve-shim-dap"
    if [ -e "$destination" ]; then
        cmp "$temp/adapter" "$destination"
        test -x "$destination"
    else
        ln -T "$temp/adapter" "$destination"
    fi
    printf '%s\n' "$destination"
    exit 0
elif [ "$#" -ne 0 ]; then
    echo "Usage: $0 [--prepare-delve FERRON_DATA_DIR]" >&2
    exit 2
fi

for tool in go gopls dlv; do
    if ! command -v "$tool" >/dev/null; then
        echo "Missing $tool in PATH. See ferron/profiles/README.md (Go)." >&2
        exit 1
    fi
done

profile=$(CDPATH= cd "$(dirname "$0")/../profiles/go" && pwd)
project=$(mktemp -d "${TMPDIR:-/tmp}/ferron-go.XXXXXXXX")
cd "$project"
export GOWORK=off GOPROXY=off GOTOOLCHAIN=local
mkdir -p .zed pricing
cp "$profile/settings.json" "$profile/tasks.json" "$profile/debug.json" .zed/
cat > go.mod <<'MOD'
module example.com/ferron

go 1.24
MOD
cat > main.go <<'GO'
package main

import (
	"fmt"

	"example.com/ferron/pricing"
)

func main() {
	fmt.Println(pricing.Total(7, 6))
}
GO
cat > pricing/total.go <<'GO'
package pricing

func Total(price, count int) int {
	amount := price * count
	return amount
}
GO
cat > pricing/total_test.go <<'GO'
package pricing_test

import (
	"testing"

	"example.com/ferron/pricing"
)

func TestTotal(t *testing.T) {
	if got := pricing.Total(7, 6); got != 42 {
		t.Fatalf("got %d, want 42", got)
	}
}

func TestTotalZero(t *testing.T) {
	if got := pricing.Total(7, 0); got != 0 {
		t.Fatalf("got %d, want 0", got)
	}
}
GO
go version
gopls version
dlv version
go vet ./...
go test -count=1 -v ./...
result=$(go run .)
test "$result" = 42
printf '%s\n' "$project"
