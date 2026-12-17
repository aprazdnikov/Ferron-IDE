#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
server=${SSHD_ROOT:-"$PWD/target/fer33/root"}
binary=${REMOTE_SERVER:-"$PWD/target/debug/remote-server"}
test -x "$server/usr/sbin/sshd"
test -x "$binary"
test -x "$PROTOC"
docker run --rm -i --network none \
    -v /usr/lib:/usr/lib:ro -v /usr/bin:/usr/bin:ro \
    -v "$server/usr/lib/openssh:/usr/lib/openssh:ro" \
    -v "$server/usr/sbin/sshd:/usr/sbin/sshd:ro" \
    -v "$binary:/remote-server:ro" -v "$PROTOC:/protoc:ro" \
    -v "$PWD/crates/proto/proto:/proto:ro" ubuntu:26.04 sh -eu <<'SCRIPT'
mkdir -p /run/sshd /root/.ssh /tmp/project
touch /tmp/project/main.rs
echo 'sshd:x:2000:2000:sshd:/run/sshd:/usr/sbin/nologin' >> /etc/passwd
ssh-keygen -q -t ed25519 -N '' -f /tmp/host
ssh-keygen -q -t ed25519 -N '' -f /tmp/client
cp /tmp/client.pub /root/.ssh/authorized_keys
echo "127.0.0.1 $(cat /tmp/host.pub)" >/root/.ssh/known_hosts
/usr/sbin/sshd -e -f /dev/null -h /tmp/host -o ListenAddress=127.0.0.1 -o PasswordAuthentication=no -o PermitRootLogin=prohibit-password
timeout 35 python3 -u - <<'PY'
import subprocess
from pathlib import Path
import struct
import time

ssh = ["ssh", "-F", "/dev/null", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes", "-i", "/tmp/client", "root@127.0.0.1", "/remote-server"]
for attempt in range(10):
    if subprocess.run(ssh + ["version"]).returncode == 0:
        break
    time.sleep(.2)
else:
    raise RuntimeError("SSH did not start")

def convert(mode, data):
    return subprocess.check_output(["/protoc", "-I/proto", f"--{mode}=zed.messages.Envelope", "zed.proto"], input=data)

command = ssh + ["proxy", "--identifier", "fer33"]
with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as first:
    size, = struct.unpack("<I", first.stdout.read(4))
    if "remote_started {" not in convert("decode", first.stdout.read(size)).decode():
        raise RuntimeError("Missing server handshake")
    first.stdin.close()
    if first.wait(timeout=8) != 1 or b"stdin_task failed" not in first.stderr.read():
        raise RuntimeError("Unexpected disconnect was not reported")
    print("Unexpected EOF detected PASS")

with subprocess.Popen(command + ["--reconnect"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proxy:
    for number, (request, expected) in enumerate([
        ("remote_started {}", "ack {"),
        ("ping {}", "ack {"),
        ('list_remote_directory { path: "/tmp/project" }', "main.rs"),
        ('add_worktree { path: "/tmp/project" visible: true }', 'canonicalized_path: "/tmp/project"'),
    ], 1):
        data = convert("encode", f"id: {number} {request}".encode())
        proxy.stdin.write(struct.pack("<I", len(data)) + data)
        proxy.stdin.flush()
        while True:
            size, = struct.unpack("<I", proxy.stdout.read(4))
            reply = convert("decode", proxy.stdout.read(size)).decode()
            if "remote_started {" in reply or "allocate_worktree_id {" in reply:
                payload = "ack {}" if "remote_started {" in reply else "allocate_worktree_id_response { worktree_id: 1 }"
                sender = next((line.split()[1] for line in reply.splitlines() if line.startswith("id: ")), "0")
                ack = convert("encode", f"responding_to: {sender} {payload}".encode())
                proxy.stdin.write(struct.pack("<I", len(ack)) + ack)
                proxy.stdin.flush()
            if f"responding_to: {number}" in reply.splitlines():
                if expected not in reply:
                    raise RuntimeError(reply)
                print(request, "PASS")
                break
    # Shutdown is sent without waiting for an Ack, just like RemoteClient.
    data = convert("encode", b"id: 5 shutdown_remote_server {}")
    proxy.stdin.write(struct.pack("<I", len(data)) + data)
    proxy.stdin.flush()
    status = proxy.wait(timeout=8)
    if status != 0:
        raise RuntimeError(f"SSH failed {status}")
    log = Path("/root/.local/share/ferron/logs/server-fer33.log")
    for attempt in range(50):
        running = [p for p in Path("/proc").glob("[0-9]*/exe") if p.resolve() == Path("/remote-server")]
        if not running and "gpui app is shut down" in log.read_text():
            print(f"Server shutdown PASS (proxy exit {status})")
            break
        time.sleep(.1)
    else:
        raise RuntimeError(log.read_text()[-1500:])
PY
SCRIPT
