#!/usr/bin/env bash
# Record byte-exact IMAP dialogues against a real Dovecot — 12 §3.1.
#
# 12 §3.1 asks for recorded dialogues from Dovecot, Cyrus, Gmail, Outlook.com,
# Fastmail and Zimbra. Four of the six are hosted services needing real
# accounts and cannot be produced on this machine. Dovecot is packaged, so it
# can — and a recording from a real server contains the response forms nobody
# thought to write into a mock, which is the whole reason the spec asks for
# recordings rather than fixtures.
#
# ⚠ NO HOST PORT IS CLAIMED. `~/Dev/DevEnv/registry/ports.tsv` warns that ports
# are global across this machine because containers run `--network host`. This
# script publishes Dovecot's IMAP port to a kernel-assigned ephemeral port on
# 127.0.0.1 only, for the lifetime of the run, so there is nothing to claim and
# nothing to collide with.
#
# ⚠ Cleartext auth is enabled in the recording config. That is deliberate: the
# artefact is the IMAP layer, and slice 1 of lm-imap has no transport. TLS
# wraps these bytes without changing them. The one thing it WOULD change —
# 04 §2.1's rule that the post-STARTTLS capability list is re-read rather than
# trusted from the greeting — is visible anyway, because scenario 01 records
# the pre-login and post-login lists and they differ.
#
# Usage:  bash packaging/record-dovecot.sh [outdir]
set -euo pipefail

IMAGE="dovecot/dovecot:latest"
NAME="lm-imap-dovecot-rec"
USER_NAME="test"
USER_PASS="testpass"
OUT="${1:-crates/lm-imap/tests/dialogues/dovecot}"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

cat > "$work/99-record.conf" <<'EOF'
# Recording rig only, never shipped. Cleartext auth so the transcript is the
# IMAP layer and nothing else; see the header of record-dovecot.sh.
auth_allow_cleartext = yes
EOF

echo "==> starting $IMAGE"
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker run -d --name "$NAME" \
  -e USER_PASSWORD="{PLAIN}$USER_PASS" \
  -v "$work/99-record.conf:/etc/dovecot/conf.d/99-record.conf:ro" \
  -p 127.0.0.1::31143 \
  "$IMAGE" >/dev/null

version="$(docker run --rm --entrypoint /dovecot/sbin/dovecot "$IMAGE" --version | tr -d '\r\n')"
echo "==> Dovecot $version"

port=""
for _ in $(seq 1 40); do
  port="$(docker port "$NAME" 31143 2>/dev/null | head -1 | cut -d: -f2 || true)"
  if [ -n "$port" ] && (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    # ⚠⚠ `exec 3>&-` WITH NO COMMAND AND NO REDIRECT. This read
    # `exec 3>&- 2>/dev/null` until 2026-08-19, and `exec` with redirections but
    # no command applies them to the CURRENT SHELL, permanently — so every
    # diagnostic the script wrote to stderr after this line went to /dev/null
    # for the rest of the run. It cost an hour in `imap-tls-live.sh`, where a
    # liveness check fired correctly and its FAIL message was discarded, leaving
    # a script that exited 1 in total silence.
    exec 3>&- || true
    break
  fi
  sleep 0.5
done
if [ -z "$port" ]; then
  echo "FAIL: dovecot never listened" >&2
  docker logs "$NAME" >&2 || true
  exit 1
fi
echo "==> listening on 127.0.0.1:$port (ephemeral, loopback only)"

# ⚠ The date is passed in rather than taken inside, so the transcript header
# and this log agree even if the run crosses midnight.
recorded="$(date -u +%Y-%m-%d)"

python3 packaging/record_dovecot.py \
  127.0.0.1 "$port" "$USER_NAME" "$USER_PASS" "$OUT" "$version" "$recorded"

echo
echo "==> server-side log (nothing here should be an error)"
docker logs "$NAME" 2>&1 | grep -viE 'starting up|Logged in|Disconnected|Mailbox created|Server shutting' || true

echo
echo "==> wrote $(find "$OUT" -name '*.imap' | wc -l) transcripts to $OUT"
