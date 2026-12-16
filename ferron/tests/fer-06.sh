#!/bin/sh
set -eu

case ${1:-} in
    --extensions)
        fixtures=$(CDPATH= cd "$(dirname "$0")" && pwd)
        packages=$(mktemp -d "${TMPDIR:-/tmp}/ferron-packages.XXXXXXXX")
        cd "$packages"
        while read -r name version checksum; do
            archive="$name-$version.tar.gz"
            curl --fail --silent --show-error --location --proto '=https' --max-time 90 \
                "https://api.zed.dev/extensions/$name/$version/download" -o "$archive"
            printf '%s  %s\n' "$checksum" "$archive" | sha256sum --check
        done < "$fixtures/extensions.lock"
        printf '%s\n' "$packages"
        exit 0
        ;;
    ''|--f4) ;;
    *) echo "Usage: $0 [--extensions|--f4]" >&2; exit 2 ;;
esac

fixtures=$(CDPATH= cd "$(dirname "$0")" && pwd)
project=$(mktemp -d "${TMPDIR:-/tmp}/ferron-06.XXXXXXXX")
cd "$project"
mkdir -p math/src app/src .zed
cp "$fixtures/rust-debug.json" .zed/debug.json
cat > .zed/settings.json <<'JSON'
{
  "languages": {
    "Rust": { "debuggers": ["GDB"] }
  }
}
JSON
cat > Cargo.toml <<'TOML'
[workspace]
members = ["math", "app"]
resolver = "3"
TOML
cat > math/Cargo.toml <<'TOML'
[package]
name = "math"
version = "0.1.0"
edition = "2024"
TOML
cat > app/Cargo.toml <<'TOML'
[package]
name = "app"
version = "0.1.0"
edition = "2024"

[dependencies]
math = { path = "../math" }
TOML
cat > math/src/lib.rs <<'RUST'
pub fn double(value: u32) -> u32 {
    value * 2
}

#[test]
fn doubles_input() {
    assert_eq!(double(21), 42);
}
RUST
cat > app/src/main.rs <<'RUST'
fn main() {
    let answer = math::double(21);
    println!("{answer}");
}
RUST
printf '%s\n' '<!doctype html>' '<html><body></body></html>' > index.html
if [ "${1:-}" = --f4 ]; then
    cp "$fixtures/rust-tasks.json" .zed/tasks.json
    printf '/target/\n' > .gitignore
fi
cargo test --workspace --offline
answer=$(cargo run --offline --quiet -p app)
test "$answer" = 42
if [ "${1:-}" = --f4 ]; then
    unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY
    git init -q --initial-branch=main --template=
    git config --local user.name 'Ferron F4'
    git config --local user.email 'f4@example.invalid'
    git -c core.hooksPath=/dev/null add .gitignore .zed Cargo.toml Cargo.lock app math index.html
    git -c core.hooksPath=/dev/null commit -q --no-gpg-sign -m 'Create Rust workspace'
fi
printf '%s\n' "$project"
