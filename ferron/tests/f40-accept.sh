#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
output=$(mktemp -d "$PWD/target/fer40.XXXXXXXX")
echo "$output"
for percent in 100 125 150 200; do
    for width in 960 1400; do
        height=960
        if [ "$width" = 960 ]; then height=720; fi
        for mode in dark light; do
            name="$percent-$width-$mode"
            directory="$output/$name"
            mkdir -m 777 "$directory"
            echo "$name"
            ./ferron/tests/f5-desktop.sh ferron/tests/f40-studio.py \
                -e "FER_ACCEPT=$mode" \
                -e "GPUI_X11_SCALE_FACTOR=$(printf '%d.%02d' "$((percent / 100))" "$((percent % 100))")" \
                -e "FER_SCREEN=$((width * percent / 100))x$((height * percent / 100))x24" \
                -v "$directory:/screens" >"$directory/log" 2>&1 || {
                    cat "$directory/log"
                    exit 1
                }
            tail -1 "$directory/log"
        done
    done
done
