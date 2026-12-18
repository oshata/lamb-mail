#!/usr/bin/env bash
# MEASUREMENT, not a harness: what does a real Dovecot send when a client
# exceeds its per-user connection limit?
#
# Design question (session 24): the reactive connection-limit path off
# BYE / NO [ALERT] needs a signal. lm-imap parses ALERT by name and keeps every
# other response code verbatim in ResponseCode::Other{name,args}, so an RFC 5530
# code is machine-readable and English prose is not. HANDOFF records `limit_to`
# sitting callerless because nothing could feed it — building a [LIMIT] path
# that no reachable server emits would repeat exactly that.
#
# ⚠ Shape borrowed from packaging/record-dovecot.sh: ephemeral loopback port,
#   no host port claimed, cleartext so the transcript is the IMAP layer.
set -uo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 9

# ⚠ Takes the harness lock: it drives docker, and the estate's rule is one at a
#   time per checkout. Also means this cannot start while the clearing chain runs.
. packaging/harness-lock.sh
lm_harness_lock measure-dovecot-limit

IMAGE="dovecot/dovecot:latest"
NAME="lm-imap-dovecot-limit"
USER_NAME=test; USER_PASS=testpass
LIMIT=1                     # per user+IP; we then open LIMIT+1 connections

work="$(mktemp -d)"
cleanup(){ docker rm -f "$NAME" >/dev/null 2>&1 || true; rm -rf "$work"; }
trap cleanup EXIT

cat > "$work/99-limit.conf" <<CONF
auth_allow_cleartext = yes
# ⚠ THE VARIABLE UNDER TEST. Dovecot's per-user+IP connection cap.
mail_max_userip_connections = $LIMIT
CONF

echo "==> image: $IMAGE"
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker run -d --name "$NAME" \
  -e USER_PASSWORD="{PLAIN}$USER_PASS" \
  -v "$work/99-limit.conf:/etc/dovecot/conf.d/99-limit.conf:ro" \
  -p 127.0.0.1::31143 "$IMAGE" >/dev/null || { echo "FAIL: could not start"; exit 2; }

version="$(docker run --rm --entrypoint /dovecot/sbin/dovecot "$IMAGE" --version 2>/dev/null | tr -d '\r\n')"
echo "==> Dovecot $version, mail_max_userip_connections=$LIMIT"

port=""
for _ in $(seq 1 40); do
  port="$(docker port "$NAME" 31143 2>/dev/null | head -1 | cut -d: -f2 || true)"
  if [ -n "$port" ] && (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    exec 3>&- || true
    break
  fi
  sleep 0.5
done
if [ -z "$port" ]; then
  echo "FAIL: dovecot never listened — its own log follows"
  docker logs "$NAME" 2>&1 | tail -30
  exit 2
fi
echo "==> listening on 127.0.0.1:$port (ephemeral, loopback only)"
echo

python3 "$1" 127.0.0.1 "$port" "$USER_NAME" "$USER_PASS" $((LIMIT + 1))

echo
echo "==> dovecot's own log"
docker logs "$NAME" 2>&1 | tail -25
