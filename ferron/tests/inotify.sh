#!/usr/bin/env bash
# Simulate EMFILE inside the test container without consuming the user's watches.
set -euo pipefail
cd "$(dirname "$0")/../.."
directory=$(mktemp -d)
trap 'rm -r "$directory"' EXIT
cc -shared -fPIC -x c -o "$directory/limit.so" - <<'C'
#include <errno.h>
int inotify_init1(int flags) { errno = EMFILE; return -1; }
int inotify_init(void) { errno = EMFILE; return -1; }
C
./ferron/tests/f5-desktop.sh ferron/tests/localization.py \
    -v "$directory/limit.so:/limit.so:ro" -e LD_PRELOAD=/limit.so
