#!/usr/bin/env bash
set -euo pipefail
old=$(realpath "${1:?published deb}")
new=$(realpath "${2:?candidate deb}")
for package in "$old" "$new"; do
    test "$(dpkg-deb -f "$package" Package)" = ferron
done
dpkg --compare-versions "$(dpkg-deb -f "$old" Version)" lt "$(dpkg-deb -f "$new" Version)"
docker run --rm -i --network none -v "$old:/old.deb:ro" -v "$new:/new.deb:ro" \
    "${FER_TEST_IMAGE:-ferron-f6-test:local}" bash -seu <<'CONTAINER'
export PATH=/usr/sbin:/sbin:$PATH
export HOME=/home/ubuntu
cd "$HOME"
mkdir -p .config/{ferron,zed} sample
echo '{"auto_update":false,"buffer_font_size":16}' > .config/ferron/settings.json
echo '{"buffer_font_size":17}' > .config/zed/settings.json
echo 'print("Ferron")' > sample/main.py
for dir in .local/share/{zed,ferron}/{db,extensions,history,sessions,logs} .local/state/{zed,ferron} .cache/{zed,ferron}; do
    mkdir -p "$dir"
    head -c 16 /dev/urandom > "$dir/fer72-marker"
done
chown -R ubuntu:ubuntu .config .local .cache sample
sha256sum .local/share/*/*/fer72-marker .local/state/*/fer72-marker .cache/*/fer72-marker .config/{ferron,zed}/settings.json sample/main.py > /tmp/expected
for file in /old.deb /new.deb /old.deb; do
    dpkg -i "$file"
    version=$(dpkg-deb -f "$file" Version)
    test "$(dpkg-query -W -f='${Version}' ferron)" = "$version"
    su -s /bin/bash ubuntu -c 'ferron --version' | grep -F "$version"
    su -s /bin/bash ubuntu -c 'ZED_ALLOW_EMULATED_GPU=1 xvfb-run -a bash -ec "
        /usr/libexec/ferron-editor /home/ubuntu/sample /home/ubuntu/sample/main.py &
        editor=\$!
        window=\$(timeout 45 xdotool search --sync --onlyvisible --name main.py | head -1)
        test -n \"\$window\"
        xdotool windowfocus \"\$window\" key ctrl+shift+w
        for attempt in {1..50}; do kill -0 \$editor 2>/dev/null || break; sleep .2; done
        kill -0 \$editor 2>/dev/null && exit 1
        wait \$editor
    "'
    sha256sum -c /tmp/expected
done
dpkg -r ferron
test ! -e /usr/libexec/ferron-editor
sha256sum -c /tmp/expected
CONTAINER
