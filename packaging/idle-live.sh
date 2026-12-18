#!/usr/bin/env bash
# evidence: docs/spike/idle-live-*.log
# Prove 04 §2.5's IDLE LOOP against a real Dovecot — the loop, not the wait.
#
# ⚠⚠ WHY THIS EXISTS SEPARATELY FROM imap-idle-live.sh AND engine-live.sh.
#   * `imap-idle-live` proves `lm_imap::idle_wait` — one connection, one wait,
#     driven by an example binary. It was 4/4 from session 8 and the function
#     it proved HAD NO CALLER for six sessions. A live harness on a library
#     function proves the function, not the product.
#   * `engine-live` proves the POLL loop: mail delivered mid-run arrives within
#     the 30 s interval floor. It cannot distinguish "IDLE pushed it" from
#     "the interval elapsed", because at a 30 s floor both are true.
# This harness sets the account's poll interval to AN HOUR. Nothing the
# scheduler does can explain an arrival inside the run window, so a message that
# lands is evidence of the watcher and of nothing else.
#
# ⚠⚠ THE DISCRIMINATOR IS THE INTERVAL, AND IT MUST NOT BE LOWERED. Dropping
# POLL_SECS to make a red run go green would turn this into a slower copy of
# engine-live — still green, and testing nothing it claims to. See the note in
# lib/idle-live-inner.sh.
#
# ⚠ It drives the REAL wiring: `lm-mail --sync-daemon` calls the same
# `sync_engine::start_or_restart` the GUI does, which is what spawns the
# watchers. A harness that built its own watcher would test a second copy.
#
# ⚠ No `# covers:` line, deliberately, like the other Dovecot-dependent live
# harnesses: it needs docker and a server and cannot be run on demand, and a
# permanently-stale row is a red light nobody can clear and therefore nobody
# reads. See HANDOFF on why sleep-live is the exception.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/idle-live.sh
set -uo pipefail

IMAGE="dovecot/dovecot:latest"
# ⚠ Its own container name, so a run does not `docker rm -f` another harness's
# server out from under it.
NAME="lm-idle-live"
USER_NAME="test"
USER_PASS="testpass"

# ⚠⚠ AN HOUR. See the header. This is the experiment, not a tuning knob.
POLL_SECS=3600
# Long enough for connect + LOGIN + SELECT + IDLE to be established, the message
# to be delivered, pushed, and a pass to run and commit.
RUN_SECS=60
# ⚠ Well after the watcher is established, and far enough from RUN_SECS that a
# push has time to become a stored row.
DELIVER_AT=20
IDLE_SUBJECT="delivered with the poll interval an hour away"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

work="$(mktemp -d)"
WRONG=0
CHECKS=0
check() { # check <name> <ok:0|1> <detail>
  CHECKS=$((CHECKS+1))
  if [ "$2" = 1 ]; then printf '  ok    %s — %s\n' "$1" "$3"
  else printf '  WRONG %s — %s\n' "$1" "$3"; WRONG=$((WRONG+1)); fi
}
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  # ⚠ The container writes the store as root; a plain rm -rf leaves it behind.
  docker run --rm -v "$work:/rig" lm-mail/build-base:22.04 \
    rm -rf /rig/data >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

deliver() { # deliver <subject>
  printf 'From: sender@example.com\r\nTo: %s@example.com\r\nSubject: %s\r\nMessage-ID: <%s@example.com>\r\nDate: Thu, 27 Aug 2026 12:00:00 +0000\r\n\r\nbody\r\n' \
    "$USER_NAME" "$1" "$(echo "$1" | tr -c 'a-zA-Z0-9' '-')" \
    | docker exec -i "$NAME" doveadm save -u "$USER_NAME" >/dev/null 2>&1
}

# ⚠ One message before the daemon starts, so the FIRST pass has something to
# store. Without it a run in which nothing worked at all and a run in which
# only IDLE failed would produce the same empty store.
deliver "present before the daemon started"

# ⚠⚠ THE DELIVERY HAPPENS ON THE HOST, against the Dovecot container, entirely
# outside the process running the app — and only after the daemon says it has
# started. engine-live's header records why a fixed pad is wrong here: the
# container's apt-get, CA install and cargo build sit inside any window timed
# from the outside, and that prelude has already grown by ~57 s once.
( for _ in $(seq 1 900); do [ -f "$work/daemon-started" ] && break; sleep 1; done
  sleep "$DELIVER_AT"
  date +%s > "$work/delivered-at"
  deliver "$IDLE_SUBJECT" ) &
deliverer=$!

echo "==> running the daemon for ${RUN_SECS}s with a ${POLL_SECS}s poll interval"
echo "    (nothing the scheduler does can deliver mail in this window)"
docker run --rm --network host -v "$repo:/work" -v "$work:/rig" -w /work \
  -e "PORT=$port" -e "USER_NAME=$USER_NAME" -e "USER_PASS=$USER_PASS" \
  -e "CA_PATH=/rig/ca.crt" \
  -e "COLLECTION=/org/freedesktop/secrets/collection/session" \
  -e "RUN_SECS=$RUN_SECS" -e "STORE=/rig/data" \
  -e "POLL_SECS=$POLL_SECS" -e "IDLE_SUBJECT=$IDLE_SUBJECT" \
  lm-mail/build-base:22.04 \
  bash packaging/lib/idle-live-inner.sh 2>&1 | tee "$work/run.log"
wait "$deliverer" 2>/dev/null || true

echo
echo "==> verdicts"

grep -q 'ADD_OK' "$work/run.log" \
  && check "an account is created with a one-hour poll interval" 1 "ADD_OK" \
  || check "an account is created with a one-hour poll interval" 0 "add-account failed"

# ⚠⚠ THE ROW THAT SEPARATES "LINKED" FROM "RUNNING". tripwires proves the
# watcher is in the binary; only this proves one actually connected, SELECTed
# and began watching against a server.
watchers=$(grep -c 'IDLE watching account' "$work/run.log")
[ "$watchers" -ge 1 ] \
  && check "a watcher connected and began watching INBOX" 1 "$watchers 'IDLE watching account' line(s)" \
  || check "a watcher connected and began watching INBOX" 0 "no watcher ever started — see the log"

arrived=$(sed -n 's/^IDLE_ARRIVED=//p' "$work/run.log" | tail -1)
: "${arrived:=0}"
# ⚠⚠ THE WHOLE POINT OF THE HARNESS. At a 3600 s interval the scheduler cannot
# have fetched this; the only path from the server to the store is the watcher
# pushing and the engine acting on the push.
[ "$arrived" = 1 ] \
  && check "mail delivered mid-run arrived with the poll interval an hour away" 1 \
       "IDLE pushed it — the scheduler could not have" \
  || check "mail delivered mid-run arrived with the poll interval an hour away" 0 \
       "IDLE_ARRIVED=$arrived — nothing pushed, or the push did not become a pass"

# ⚠ A control, not a duplicate: it separates "IDLE did not work" from "nothing
# worked at all". A run where the account never synced would fail the row above
# for a reason that has nothing to do with IDLE.
msgs=$(sed -n 's/^MESSAGES=//p' "$work/run.log" | tail -1)
: "${msgs:=0}"
[ "$msgs" -ge 1 ] \
  && check "the first pass stored the pre-existing message" 1 "MESSAGES=$msgs" \
  || check "the first pass stored the pre-existing message" 0 \
       "the store is empty — this run proves nothing about IDLE either way"

# ⚠ Shutdown must not wait out the watcher. A watcher blocked in IDLE holds no
# lock the engine needs, but a supervisor that ignored the stop flag would keep
# the process alive past its window — and the symptom would be a daemon that
# "hangs on exit" long after anyone connects it to this feature.
elapsed=$(sed -n 's/^DAEMON_ELAPSED=//p' "$work/run.log" | tail -1)
: "${elapsed:=999}"
[ "$elapsed" -le $((RUN_SECS + 15)) ] \
  && check "the daemon stopped on time with watchers running" 1 "DAEMON_ELAPSED=${elapsed}s" \
  || check "the daemon stopped on time with watchers running" 0 \
       "DAEMON_ELAPSED=${elapsed}s — a watcher is holding shutdown open"

echo
echo "==> server-side log (nothing here should be an error)"
docker logs "$NAME" 2>&1 | tail -5

echo
# ⚠⚠ A COUNT OF ZERO IS NOT A PASS. If every row were skipped this would print
# "0 checks, 0 wrong" and exit 0 — the vacuous green that harness-staleness.sh
# had to be taught to refuse. Refuse it here too, at the only place that can.
if [ "$CHECKS" -eq 0 ]; then
  echo "REFUSING: 0 checks ran — this proves nothing" >&2
  exit 2
fi
echo "$CHECKS checks, $WRONG wrong"
[ "$WRONG" = 0 ]
