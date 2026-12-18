#!/usr/bin/env bash
# Prove the SYNC ENGINE LOOP against a real Dovecot — 02 §3, 02 §8.
#
# ⚠⚠ WHY THIS EXISTS SEPARATELY FROM sync-live.sh. That harness proves a PASS:
# credential → TLS → LOGIN → sync → rows. This one proves the LOOP THAT DECIDES
# TO RUN ONE. After slice B the engine was *reachable* — the AppImage grew 16 KB
# — and had still never entered `Runner::run` against a server, because the nine
# matrix images have no accounts and nothing else called it. That is exactly the
# state `sync_once`'s own header warns about: "being reachable is a compile-time
# property; being exercised is not". The transport sat in it for three sessions.
#
# ⚠⚠ THE ROW THAT MAKES THIS WORTH RUNNING IS THE MID-RUN ONE. A message is
# delivered WHILE the daemon runs, from the host, and must reach the store with
# NOTHING having asked for a pass. Its subject is asserted, not just a count.
# Without that row this harness proves what sync-live already does, one process
# further out — and an earlier draft of this file had a STUB there, which would
# have been a harness that runs and proves nothing.
#
# ⚠ It drives the REAL wiring: `lm-mail --sync-daemon` calls the same
# `sync_engine::start_or_restart` the GUI does. A harness that built its own
# runner would be testing a second copy of it.
#
# covers: crates/lm-app/src/sync_engine.rs crates/lm-app/src/watcher.rs crates/lm-app/src/add_account.rs crates/lm-sync/src/engine.rs crates/lm-sync/src/driver.rs crates/lm-sync/src/mailbox.rs crates/lm-sync/src/reconcile.rs
#
# ⚠⚠ TRACKED AS OF 2026-08-30, AND IT HAD NO EVIDENCE AT ALL UNTIL THAT DAY.
# `git log --all -- docs/spike/engine-live*` was EMPTY: the harness driving the
# REAL engine wiring had never committed a log, so under this estate's own rule
# — an uncommitted run does not exist — it had never run. It was excluded by a
# convention about Dovecot-dependent harnesses that turned out to be about the
# wrong property; see the note in `conn-limit-live.sh`. Nothing here needs a
# host display or a host keyring: `lib/engine-live-inner.sh` stands up its own
# session bus and gnome-keyring INSIDE the container.
#
# ⚠ FILE-LEVEL, not `crates/lm-app crates/lm-sync`. These seven are what the run
# actually asserts, and each clear costs a ~5 minute docker run. Declaring the
# whole crates would redden on UI and store work this harness never touches.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/engine-live.sh
set -uo pipefail

IMAGE="dovecot/dovecot:latest"
# ⚠ Its own container name, so a run does not `docker rm -f` imap-tls-live.sh's
# or sync-live.sh's server out from under them.
NAME="lm-engine-live"
USER_NAME="test"
USER_PASS="testpass"

# The engine floors a poll interval at 30s, so a run has to span two of them for
# a SECOND, unattended pass to be observable at all.
RUN_SECS=75
APPEND_AT=38
MID_SUBJECT="delivered while the engine was running"
# ⚠ Both of these are present BEFORE the engine starts, so the first pass stores
# them; they are then mutated mid-run, which is what makes the reconciliation
# rows evidence about a LATER, unasked-for pass rather than about the first one.
SEEN_SUBJECT="marked read from another client mid-run"
GONE_SUBJECT="expunged from another client mid-run"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

work="$(mktemp -d)"
WRONG=0
check() { # check <name> <ok:0|1> <detail>
  if [ "$2" = 1 ]; then printf '  ok   %s — %s\n' "$1" "$3"
  else printf '  WRONG %s — %s\n' "$1" "$3"; WRONG=$((WRONG+1)); fi
}
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  # ⚠ The container writes the store as root, so a plain `rm -rf` fails with
  # "Permission denied" and leaves the directory behind on every run.
  docker run --rm -v "$work:/rig" lm-mail/build-base:22.04 \
    rm -rf /rig/data >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

# --- seed one message before the engine starts ------------------------------
deliver() { # deliver <subject>
  printf 'From: sender@example.com\r\nTo: %s@example.com\r\nSubject: %s\r\nMessage-ID: <%s@example.com>\r\nDate: Wed, 20 Aug 2026 12:00:00 +0000\r\n\r\nbody\r\n' \
    "$USER_NAME" "$1" "$(echo "$1" | tr -c 'a-zA-Z0-9' '-')" \
    | docker exec -i "$NAME" doveadm save -u "$USER_NAME" >/dev/null 2>&1
}
deliver "present before the engine started"
deliver "$SEEN_SUBJECT"
deliver "$GONE_SUBJECT"

# ⚠⚠ THE OTHER CLIENT. `doveadm` mutates the mailbox on the SERVER, from the
# host, while the engine runs — so a change reaching the store can only have
# come through a pass the engine decided to take on its own. 04 §2.3's other
# half is the only thing in the product that can carry it.
mark_seen() { # mark_seen <subject>
  docker exec "$NAME" doveadm flags add -u "$USER_NAME" '\Seen' \
    mailbox INBOX SUBJECT "$1" >/dev/null 2>&1
}
expunge_msg() { # expunge_msg <subject>
  docker exec "$NAME" doveadm expunge -u "$USER_NAME" \
    mailbox INBOX SUBJECT "$1" >/dev/null 2>&1
}

# --- run the engine, and deliver mail partway through -----------------------
#
# ⚠⚠ The mid-run delivery happens on the HOST, in a background subshell, against
# the Dovecot container — entirely outside the process running the engine. That
# is what makes its arrival evidence about the LOOP rather than about anything
# this script asked the app to do.
# ⚠⚠ THE TIMER STARTS WHEN THE DAEMON DOES, NOT WHEN THE CONTAINER DOES. The
# container installs packages, trusts a CA and builds `lm-app` first, and that
# prelude GREW BY ~57 SECONDS when `lm-app` gained reqwest — which pushed every
# mid-run mutation to before the first pass. The symptom was a message reported
# as deleted that had simply never been stored, plus a shutdown row blown by
# build time. The inner script writes the sentinel; this waits for it.
( for _ in $(seq 1 600); do [ -f "$work/daemon-started" ] && break; sleep 1; done
  sleep "$APPEND_AT"
  deliver "$MID_SUBJECT"
  mark_seen "$SEEN_SUBJECT"
  expunge_msg "$GONE_SUBJECT" ) &
appender=$!

echo "==> running the engine for ${RUN_SECS}s (two unattended polls at a 30s floor)"
started=$(date +%s)
docker run --rm --network host -v "$repo:/work" -v "$work:/rig" -w /work \
  -e "PORT=$port" -e "USER_NAME=$USER_NAME" -e "USER_PASS=$USER_PASS" \
  -e "CA_PATH=/rig/ca.crt" \
  -e "COLLECTION=/org/freedesktop/secrets/collection/session" \
  -e "RUN_SECS=$RUN_SECS" -e "STORE=/rig/data" \
  -e "SEEN_SUBJECT=$SEEN_SUBJECT" -e "GONE_SUBJECT=$GONE_SUBJECT" \
  lm-mail/build-base:22.04 \
  bash packaging/lib/engine-live-inner.sh 2>&1 | tee "$work/run.log"
elapsed=$(( $(date +%s) - started ))
wait "$appender" 2>/dev/null || true

echo
echo "==> verdicts"

grep -q 'ADD_OK' "$work/run.log" \
  && check "an account is created and its credential stored in a REAL keyring" 1 \
       "the only live cover for KeyringCredentials::fetch outside keyring-matrix" \
  || check "an account is created and its credential stored in a REAL keyring" 0 \
       "add-account failed — see the log above"

grep -q 'SYNC_ENGINE_STARTED' "$work/run.log" \
  && check "the engine started" 1 "SYNC_ENGINE_STARTED" \
  || check "the engine started" 0 "it never started"

passes=$(sed -n 's/.*sync-daemon: \([0-9]*\) pass(es).*/\1/p' "$work/run.log" | tail -1)
: "${passes:=0}"
# ⚠⚠ TWO OR MORE, NOT ONE. One pass is the initial due-now poll and proves only
# that the engine can be started; a SECOND is the loop deciding by itself that
# an interval elapsed, which is the whole subject of this harness.
[ "$passes" -ge 2 ] \
  && check "the loop ran UNATTENDED more than once" 1 "$passes passes in ${RUN_SECS}s" \
  || check "the loop ran UNATTENDED more than once" 0 \
       "$passes pass(es) — one pass is the startup poll, not a loop"

subjects=$(sed -n 's/^SUBJECTS=//p' "$work/run.log" | tail -1)
msgs=$(sed -n 's/^MESSAGES=//p' "$work/run.log" | tail -1); : "${msgs:=0}"
[ "$msgs" -ge 1 ] \
  && check "mail reached the store with nothing triggering a pass" 1 "$msgs row(s): $subjects" \
  || check "mail reached the store with nothing triggering a pass" 0 "no rows: $subjects"

# ⚠⚠ THE LOAD-BEARING ROW. Delivered at t+${APPEND_AT}s, so it can only be here
# because a LATER pass fetched it. Asserted by SUBJECT — a count would be
# satisfied by the message that was already there before the engine started.
case "$subjects" in
  *"$MID_SUBJECT"*)
    check "a message delivered MID-RUN arrived on a later, unasked-for pass" 1 \
          "found \"$MID_SUBJECT\"" ;;
  *)
    check "a message delivered MID-RUN arrived on a later, unasked-for pass" 0 \
          "not among: $subjects" ;;
esac

boxes=$(sed -n 's/^MAILBOXES=//p' "$work/run.log" | tail -1); : "${boxes:=0}"
[ "$boxes" -ge 1 ] \
  && check "discovery ran inside the loop" 1 "$boxes mailbox row(s)" \
  || check "discovery ran inside the loop" 0 "no mailbox rows — LIST never reached the store"

# ⚠⚠ 04 §2.3's OTHER HALF, AND THE ONLY PLACE IT IS PROVEN THROUGH THE SHIPPED
# BINARY. `apply` only ever ADDED mail until 2026-08-20: `select.vanished` was
# ignored and `messages.flags` was never rewritten on a stored row. Both rows
# below stayed green through that entire period — because both messages were
# stored by the FIRST pass and nothing afterwards had to be right.
# ⚠ Which is why they assert the CHANGE, mid-run, and not the presence.
seenflags=$(sed -n 's/^SEEN_FLAGS=//p' "$work/run.log" | tail -1); : "${seenflags:=}"
[ "$seenflags" = 1 ] \
  && check "a flag set from another client MID-RUN reached the store" 1 \
       "flags=$seenflags — bit 0 is 06 3.2s Seen" \
  || check "a flag set from another client MID-RUN reached the store" 0 \
       "flags=\"$seenflags\", expected 1 — the row was stored unread and stayed unread"

filed=$(sed -n 's/^GONE_FILED=//p' "$work/run.log" | tail -1); : "${filed:=-1}"
[ "$filed" = 0 ] \
  && check "a message expunged from another client MID-RUN left the mailbox" 1 \
       "no message_mailboxes row remains for it" \
  || check "a message expunged from another client MID-RUN left the mailbox" 0 \
       "$filed membership row(s) remain — VANISHED never arrived or was ignored"

# ⚠ The POLICY, live: unfiled is not deleted — see lm_sync::reconcile. A future
# retention sweep is what removes the row; this asserts the sweep has not been
# smuggled into the sync path.
rows=$(sed -n 's/^GONE_ROWS=//p' "$work/run.log" | tail -1); : "${rows:=-1}"
[ "$rows" = 1 ] \
  && check "the expunged message is UNFILED, not deleted from the store" 1 \
       "its messages row survives" \
  || check "the expunged message is UNFILED, not deleted from the store" 0 \
       "$rows messages row(s) — the deletion policy changed without the docs"

grep -q 'DAEMON_EXIT=0' "$work/run.log" \
  && check "the daemon exited cleanly" 1 "DAEMON_EXIT=0" \
  || check "the daemon exited cleanly" 0 \
       "$(grep -o 'DAEMON_EXIT=[0-9]*' "$work/run.log" | tail -1 || echo 'no exit line')"

# ⚠⚠ SHUTDOWN MUST WAKE THE LOOP, NOT WAIT IT OUT. The engine sleeps in
# recv_timeout with a 60s idle ceiling; a shutdown that only set the stop flag
# would block until it expired. In the packaged app that exceeds the matrix's
# 45s watchdog and scores a clean exit as an app that never started — so the
# elapsed time is the evidence, not the exit code.
# ⚠⚠ GATED ON THE DAEMON HAVING ACTUALLY RUN. On this harness's first run the
# daemon never started, the whole thing took 17s, and this row went GREEN — a
# check that passes precisely because the thing it measures did not happen. The
# lower bound is what makes it falsifiable in both directions.
# ⚠⚠ THE DAEMON'S OWN ELAPSED TIME, reported by the inner script. The
# container's wall clock included apt-get, a CA update and a cargo build, and
# stopped being a usable proxy the moment that prelude grew — see the inner
# script. `elapsed` is still printed below for context, never asserted on.
daemon_elapsed=$(sed -n 's/^DAEMON_ELAPSED=//p' "$work/run.log" | tail -1)
: "${daemon_elapsed:=0}"
echo "  (container wall clock ${elapsed}s; daemon ${daemon_elapsed}s)"
elapsed="$daemon_elapsed"
if [ "$elapsed" -lt "$RUN_SECS" ]; then
  check "shutdown woke the loop rather than waiting out the idle ceiling" 0 \
        "${elapsed}s is LESS than the ${RUN_SECS}s run — the daemon never ran, so this row measured nothing"
elif [ "$elapsed" -lt $(( RUN_SECS + 45 )) ]; then
  check "shutdown woke the loop rather than waiting out the idle ceiling" 1 \
        "${elapsed}s wall clock for a ${RUN_SECS}s run"
else
  check "shutdown woke the loop rather than waiting out the idle ceiling" 0 \
        "${elapsed}s for a ${RUN_SECS}s run — it waited out the 60s ceiling"
fi

echo
echo "engine-live checks wrong: $WRONG"
[ "$WRONG" -eq 0 ] || exit 1
