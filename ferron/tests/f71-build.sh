#!/usr/bin/env bash
# Run in a clean Linux checkout with cargo-about and the normal packaging dependencies.
set -euo pipefail
cd "$(dirname "$0")/../.."
previous=${1:?Usage: f71-build.sh PREVIOUS_COMMIT [MAIN_COMMIT]}
main=${2:-origin/main}
test -z "$(git status --porcelain)" || { echo "Use a clean checkout" >&2; exit 1; }
mkdir -p target
out=$(mktemp -d "$PWD/target/f71.XXXXXXXX")
echo "Report directory: $out"
export PYTHONDONTWRITEBYTECODE=1 CARGO_INCREMENTAL=0
python3 ferron/tests/f71-upstream.py --previous "$previous" --main "$main" --output "$out/upstream.json"
python3 -m unittest discover -s ferron -p test_build.py
python3 ferron/tests/check_localization.py
mkdir "$out/src"
git archive HEAD | tar -xf - -C "$out/src"
cd "$out/src"
export GIT_CEILING_DIRECTORIES="$PWD" CARGO_TARGET_DIR="$out/build"
unset ZED_RELEASE_CHANNEL ZED_COMMIT_SHA
trial=$(GITHUB_REF=refs/heads/ferron/fer33-native python3 ferron/release/build_profile.py version)
printf '%s\n' "$trial" >ferron/release/VERSION
export GITHUB_REF="refs/tags/v$trial"
RELEASE_VERSION=$(python3 ferron/release/build_profile.py version)
export RELEASE_VERSION
script/generate-licenses
cargo about generate --fail -m ferron/release/updater/Cargo.toml -c script/licenses/zed-licenses.toml script/licenses/template.md.hbs >assets/updater-licenses.md
mkdir -p .git/logs
touch -d @1 .git/logs/HEAD
rustc -Vv >"$out/toolchain"
for step in cold repeat; do
    start=$(date +%s%N)
    python3 ferron/release/build_profile.py 2>&1 | tee "$out/$step.log"
    echo "$step $((($(date +%s%N)-start)/1000000)) ms" | tee -a "$out/times"
done
rm .git/logs/HEAD
rmdir .git/logs .git
bash ferron/release/linux.sh "$RELEASE_VERSION" "$out/trial" "$CARGO_TARGET_DIR"
