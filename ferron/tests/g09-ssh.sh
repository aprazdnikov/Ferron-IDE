#!/bin/bash
set -euo pipefail
: "${SSHD_ROOT:?Extract openssh-server locally before running}"
test -x "$SSHD_ROOT/usr/sbin/sshd"
lab=$(mktemp -d)
first="ferron-g09-${lab##*.}-a"
second="${first%-a}-b"
cleanup() {
    docker rm -f "$second" "$first" >/dev/null
    rm -rf "$lab"
}
trap cleanup EXIT
ssh-keygen -q -t ed25519 -N '' -f "$lab/client"
for host in "$first" "$second"; do
    network=none
    port=2221
    if [[ $host == "$second" ]]; then
        network="container:$first"
        port=2222
    fi
    docker run --pull=never --rm -d --name "$host" --network "$network" \
        -v /usr/lib:/usr/lib:ro -v /usr/bin/ssh-keygen:/usr/bin/ssh-keygen:ro \
        -v "$SSHD_ROOT/usr/lib/openssh:/usr/lib/openssh:ro" \
        -v "$SSHD_ROOT/usr/sbin/sshd:/usr/sbin/sshd:ro" \
        ubuntu:26.04 sleep 600 >/dev/null
    docker exec "$host" sh -ec '
        mkdir -p /run/sshd /root/.ssh /project
        echo "sshd:x:2000:2000:sshd:/run/sshd:/usr/sbin/nologin" >>/etc/passwd
        ssh-keygen -q -t ed25519 -N "" -f /tmp/host
        echo "$1" >/project/id
    ' sh "$port"
    docker cp "$lab/client.pub" "$host:/root/.ssh/authorized_keys"
    docker exec "$host" chown 0:0 /root/.ssh/authorized_keys
    docker exec "$host" chmod 600 /root/.ssh/authorized_keys
    docker exec "$host" /usr/sbin/sshd -E /tmp/sshd.log -o LogLevel=VERBOSE -f /dev/null -h /tmp/host -p "$port" \
        -o ListenAddress=127.0.0.1 -o PasswordAuthentication=no -o DisableForwarding=yes
    echo "[127.0.0.1]:$port $(docker exec "$host" cat /tmp/host.pub)" >>"$lab/known_hosts"
done
docker run --pull=never --rm -i --network "container:$first" \
    -v /usr/lib:/usr/lib:ro -v /usr/bin/ssh:/usr/bin/ssh:ro -v "$lab:/lab:ro" \
    ubuntu:26.04 bash -eu <<'CLIENT'
connect() {
    ssh -n -F /dev/null -T -i /lab/client -oIdentitiesOnly=yes -oBatchMode=yes \
        -oForwardAgent=no -oStrictHostKeyChecking=yes -oUserKnownHostsFile="$1" \
        -oGlobalKnownHostsFile=/dev/null -p "$2" root@127.0.0.1 "$3"
}
for port in 2221 2222; do
    test "$(connect /lab/known_hosts "$port" 'test -z "$SSH_AUTH_SOCK" && cat /project/id')" = "$port"
    status=0
    connect /lab/known_hosts "$port" 'agent-hub --stdio-bridge' || status=$?
    test "$status" = 127
    echo "PASS host $port /project and missing Hub"
done
sed -n '2s/2222/2221/p' /lab/known_hosts >/tmp/wrong
status=0
connect /tmp/wrong 2221 'exit 0' 2>/tmp/error || status=$?
test "$status" = 255
grep -q 'REMOTE HOST IDENTIFICATION HAS CHANGED' /tmp/error
echo 'PASS mismatched key blocked'
CLIENT
