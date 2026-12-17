#!/usr/bin/env bash
# Exhaust each quota inside a disposable process without changing host limits.
set -euo pipefail
cd "$(dirname "$0")/../.."
directory=$(mktemp -d)
trap 'rm -r "$directory"' EXIT
cc -shared -fPIC -x c -o "$directory/instances.so" - <<'C'
#include <errno.h>
int inotify_init1(int flags) { errno = EMFILE; return -1; }
int inotify_init(void) { errno = EMFILE; return -1; }
C
cc -shared -fPIC -x c -o "$directory/watches.so" - <<'C'
#include <errno.h>
#include <stdint.h>
int inotify_add_watch(int fd, const char *path, uint32_t mask) {
    errno = ENOSPC;
    return -1;
}
C
for quota in instances watches; do
    echo "Testing inotify $quota"
    ./ferron/tests/f5-desktop.sh ferron/tests/localization.py \
        -v "$directory/$quota.so:/limit.so:ro" -e LD_PRELOAD=/limit.so
done
