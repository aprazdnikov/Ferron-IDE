#!/bin/sh
set -eu
root=$(CDPATH= cd "$(dirname "$0")/../.." && pwd)
cd "$root"
java=$(realpath "$(command -v java)")
conf=$(realpath "$(dirname "$java")/../conf/net.properties")
conf=$(dirname "$conf")
test -x target/ferron-sonar/bin/ferron-sonar
exec ./ferron/tests/f5-desktop.sh ferron/tests/f5-sonar.py \
    -v "$root/target/ferron-sonar:/sonar:ro" -e SONAR_JAVA="$java" \
    -v "$conf:$conf:ro"
