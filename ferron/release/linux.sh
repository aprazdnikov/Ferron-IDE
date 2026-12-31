#!/usr/bin/env bash
set -euo pipefail
umask 022

cd "$(dirname "$0")/../.."
[[ $(uname -m) == x86_64 && $(uname -s) == Linux ]]
version=${1:?Usage: linux.sh VERSION OUTPUT_DIRECTORY}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*$ ]]
out=$(realpath -m "${2:?Missing output directory}")
if [[ -e .git || -e target || "$out/" == "$PWD/"* ]]; then
    echo "Use a fresh source export without .git or target, and an external output directory." >&2
    exit 1
fi
mkdir -p "$out"
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-1797379200}
export CARGO_TARGET_DIR="${3:-$out/build}"
# The export may live under another checkout. Its HEAD must not become the package identity.
export GIT_CEILING_DIRECTORIES="$PWD"
unset ZED_RELEASE_CHANNEL ZED_COMMIT_SHA
[[ $(cat crates/zed/RELEASE_CHANNEL) == stable ]]
export RELEASE_VERSION="$version"
export CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=256
export CARGO_PROFILE_RELEASE_OPT_LEVEL=${CARGO_PROFILE_RELEASE_OPT_LEVEL:-2}
name=ferron-${version}-linux-x86_64
if [[ -e "$out/$name" ]]; then
    echo "Release directory already exists: $out/$name" >&2
    exit 1
fi
stage=$(mktemp -d "$out/.stage.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
dist="$stage/dist"
mkdir "$dist"
runtime=${APPIMAGE_RUNTIME:-$stage/runtime}
runtime_hash=617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46
if [[ ! -f $runtime ]]; then
    curl -fsSL --proto '=https' --proto-redir '=https' \
        https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64 -o "$stage/download"
    printf '%s  %s\n' "$runtime_hash" "$stage/download" | sha256sum -c -
    mv "$stage/download" "$runtime"
fi
printf '%s  %s\n' "$runtime_hash" "$runtime" | sha256sum -c -
if [[ -z ${3:-} ]]; then
    export -n FERRON_HUB_PUBLIC_KEY_HEX
    script/generate-licenses
    FERRON_HUB_PUBLIC_KEY_HEX="${FERRON_HUB_PUBLIC_KEY_HEX:-}" cargo build --locked --release -p zed -p cli -p remote_server --bin ferron --bin cli --bin remote-server
    cargo build --manifest-path ferron/release/updater/Cargo.toml --locked --release
fi
grep -q '### All license texts:' assets/licenses.md
tarball() {
    tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
        -C "$1" -cf - "$2" | gzip -n -1 >"$3"
}
tarball "$PWD" . "$dist/$name-source.tar.gz"
app="$stage/AppDir"
prefix="$app/usr"
id=io.github.aprazdnikov.Ferron
doc="$prefix/share/doc/ferron"
mkdir -p "$prefix/bin" "$prefix/libexec" "$doc"
for binary in cli ferron; do
    dest="$prefix/bin/ferron"
    if [[ $binary == ferron ]]; then dest="$prefix/libexec/ferron-editor"; fi
    strip --strip-unneeded -o "$dest" "$CARGO_TARGET_DIR/release/$binary"
    patchelf --remove-rpath "$dest"
done
strip --strip-unneeded -o "$stage/remote-server" "$CARGO_TARGET_DIR/release/remote-server"
patchelf --remove-rpath "$stage/remote-server"
[[ $("$stage/remote-server" version) == "${version%-*}" ]]
gzip -n -1 -c "$stage/remote-server" >"$prefix/libexec/ferron-remote-server.gz"
install -m755 "$CARGO_TARGET_DIR/release/ferron-update" "$prefix/bin/ferron-update"
strip --strip-unneeded "$prefix/bin/ferron-update"
"$prefix/bin/ferron" --version | grep -F "$version"
install -Dm644 "ferron/$id.desktop" "$prefix/share/applications/$id.desktop"
install -Dm644 "ferron/$id.svg" "$prefix/share/icons/hicolor/scalable/apps/$id.svg"
install -Dm644 ferron/ferron.png "$prefix/share/icons/hicolor/256x256/apps/$id.png"
cp LICENSE-APACHE LICENSE-GPL assets/licenses.md ferron/{UPSTREAM,RELEASE,DISTRIBUTION}.md ferron/release/AppImage-LICENSE "$doc/"
python3 ferron/release/notices.py "$CARGO_TARGET_DIR/release" "$doc/NOTICE.md"
cp LICENSE-GPL "$doc/copyright"
if [[ -n ${3:-} ]]; then
    cp assets/updater-licenses.md "$doc/"
else
    cargo about generate --fail -m ferron/release/updater/Cargo.toml -c script/licenses/zed-licenses.toml script/licenses/template.md.hbs >"$doc/updater-licenses.md"
fi
cp ferron/release/updater/public.der "$doc/update-key.der"
cp assets/fonts/ibm-plex-sans/license.txt "$doc/IBM-Plex.txt"
cp assets/fonts/lilex/OFL.txt "$doc/Lilex.txt"
printf 'Ferron IDE %s\n%s\nopt-level=%s\n' "$version" "$(rustc --version)" "$CARGO_PROFILE_RELEASE_OPT_LEVEL" >"$doc/build.txt"
# strip and cp may preserve source permissions even with a restrictive umask.
find "$app" -type d -exec chmod 0755 {} +
find "$prefix" -type f -exec chmod 0644 {} +
chmod 0755 "$prefix/bin/ferron" "$prefix/bin/ferron-update" "$prefix/libexec/ferron-editor"
python3 ferron/release/notices.py --verify "$doc"
cp -r "$doc" "$dist/notices"
tarball "$app" usr "$dist/$name.tar.gz"
install -m0644 /dev/null "$doc/installed-by-dpkg"
binaries=("$prefix/bin/ferron" "$prefix/bin/ferron-update" "$prefix/libexec/ferron-editor" "$stage/remote-server")
for binary in "${binaries[@]}"; do
    # Older glibc can report missing symbol versions on stderr and still return zero.
    if ! /lib64/ld-linux-x86-64.so.2 --inhibit-cache --list "$binary" 2>"$stage/loader.err" ||
        [[ -s "$stage/loader.err" ]]; then
        cat "$stage/loader.err" >&2
        echo "Cannot load $binary on the build system" >&2
        exit 1
    fi
done
glibc_minimum=$(
    LC_ALL=C readelf --version-info --wide "${binaries[@]}" |
        sed -nE 's/.*Name: GLIBC_([0-9]+(\.[0-9]+)+)[[:space:]].*/\1/p' |
        sort -V | tail -n 1
)
[[ -n $glibc_minimum ]] || { echo "Cannot determine required GLIBC version" >&2; exit 1; }
if [[ -n ${FERRON_MAX_GLIBC:-} ]] && ! dpkg --compare-versions "$glibc_minimum" le "$FERRON_MAX_GLIBC"; then
    echo "Package requires glibc $glibc_minimum, above the release baseline $FERRON_MAX_GLIBC" >&2
    exit 1
fi
mkdir -m0755 "$app/DEBIAN"
cat >"$app/DEBIAN/control" <<EOF
Package: ferron
Version: $version
Architecture: amd64
Maintainer: Ferron IDE <aprazdnikov@users.noreply.github.com>
Section: devel
Priority: optional
Depends: curl, ca-certificates, libc6 (>= $glibc_minimum), libgcc-s1, libstdc++6 (>= 11), libasound2t64 | libasound2, libglib2.0-0t64 | libglib2.0-0, libx11-xcb1, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libvulkan1, libfontconfig1
Recommends: mesa-vulkan-drivers, git
Description: Ferron IDE based on Zed
EOF
chmod 0644 "$app/DEBIAN/control"
dpkg-deb --root-owner-group -Zgzip -z1 --build "$app" "$dist/ferron_${version}_amd64.deb"
rm -r "$app/DEBIAN"
rm "$doc/installed-by-dpkg"
install -m0644 "ferron/$id.desktop" "$app/$id.desktop"
install -m0644 ferron/ferron.png "$app/$id.png"
cat >"$app/AppRun" <<'EOF'
#!/bin/sh
set -eu
case "${1:-}" in
    --check-update|--update) exec "$APPDIR/usr/bin/ferron-update" "$@" --appimage ;;
esac
exec "$APPDIR/usr/libexec/ferron-editor" "$@"
EOF
chmod 755 "$app/AppRun"
image="$dist/$name.AppImage"
cp "$runtime" "$image"
mksquashfs "$app" "$stage/image" -noappend -all-root -processors 2 -comp zstd -no-progress
cat "$stage/image" >>"$image"
chmod 755 "$image"
(cd "$dist" && sha256sum ./*.tar.gz ./*.deb ./*.AppImage notices/* >SHA256SUMS && sha256sum -c SHA256SUMS)
mv -T "$dist" "$out/$name"
