#!/usr/bin/env bash
# Local end-to-end test server for Lilac development (run as root on the Linux dev box).
#   user: lilac   password: lilac-test-pass   port: 2222 (127.0.0.1)
#   key:  /tmp/opencode/sshd/client_ed25519
#   sftp: /usr/lib/openssh/sftp-server
set -euo pipefail
DIR=/tmp/opencode/sshd
PORT=${LILAC_TEST_PORT:-2222}

if ! id lilac >/dev/null 2>&1; then
  useradd -m -s /bin/bash lilac
  echo 'lilac:lilac-test-pass' | chpasswd
fi
mkdir -p "$DIR" /run/sshd
if [ ! -f "$DIR/host_ed25519" ]; then
  ssh-keygen -q -t ed25519 -N '' -f "$DIR/host_ed25519"
fi
if [ ! -f "$DIR/client_ed25519" ]; then
  ssh-keygen -q -t ed25519 -N '' -f "$DIR/client_ed25519"
fi
cp "$DIR/client_ed25519.pub" "$DIR/authorized_keys"
chmod 600 "$DIR/host_ed25519" "$DIR/client_ed25519"
chmod 644 "$DIR/authorized_keys"
cat > "$DIR/sshd_config" <<EOF
Port $PORT
ListenAddress 127.0.0.1
HostKey $DIR/host_ed25519
PidFile $DIR/sshd.pid
AuthorizedKeysFile $DIR/authorized_keys
PasswordAuthentication yes
KbdInteractiveAuthentication yes
UsePAM no
PermitRootLogin no
AllowUsers lilac
StrictModes no
Subsystem sftp /usr/lib/openssh/sftp-server
LogLevel VERBOSE
EOF
if [ -f "$DIR/sshd.pid" ] && kill -0 "$(cat "$DIR/sshd.pid")" 2>/dev/null; then
  echo "sshd already running (pid $(cat "$DIR/sshd.pid")) on 127.0.0.1:$PORT"
else
  /usr/sbin/sshd -f "$DIR/sshd_config" -E "$DIR/sshd.log"
  echo "sshd started on 127.0.0.1:$PORT (pid $(cat "$DIR/sshd.pid"))"
fi
# A real SOCKS5 upstream proxy for proxy tests: ssh -D on 127.0.0.1:1080 (optional)
if [ "${LILAC_TEST_SOCKS:-0}" = "1" ]; then
  ssh -i "$DIR/client_ed25519" -p "$PORT" -o StrictHostKeyChecking=no \
    -o UserKnownHostsFile="$DIR/known_hosts" -o BatchMode=yes \
    -f -N -D 127.0.0.1:1080 lilac@127.0.0.1
  echo "SOCKS5 proxy on 127.0.0.1:1080 (via ssh -D)"
fi
