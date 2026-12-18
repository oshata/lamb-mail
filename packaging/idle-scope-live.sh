#!/usr/bin/env bash
# (c) MAILBOX-LEVEL JOBS, END TO END — 02 §8, against a real Dovecot.
#
# ⚠⚠ WHY THIS EXISTS. (c) landed in 595ed57 and 602d20b with UNIT tests only.
# Nothing drove a real IDLE push through a mailbox-keyed job into a scoped pass,
# and session 24's handoff sent the next session to `imap-idle-live` for it.
# ❗ THAT WAS WRONG, and it is worth stating because it is the kind of wrong that
# gets copied forward: `imap-idle-live` drives
# `cargo run --example idle-live -p lm-imap` — the TRANSPORT, a layer below the
# queue and the driver. (c)'s only product wiring is `lm-app/src/watcher.rs`
# (which names INBOX's row id) and `lm-app/src/sync_engine.rs` (the sole product
# caller of `run_pass_pooled`). Neither is reachable from an lm-imap example, and
# an lm-sync example would hand-wire its own copy of the glue — proving the parts
# compose, not that the product composes them.
#
# ⚠ So it drives `lm-mail --sync-daemon`, which main.rs calls "the REAL engine
# wiring, without a window", for the reason stated there: "a harness that built
# its own runner would be testing a second copy of the wiring."
#
# # The experiment
#
# Two mailboxes are watched. Mail is delivered to BOTH from another client while
# the daemon runs, Archive FIRST so it is already on the server when the INBOX
# delivery wakes IDLE. Only INBOX is idled on, so exactly one push fires, and the
# question is what the pass it drives touches:
#
#   · a WHOLE_ACCOUNT push sweeps the whole watched set — Archive's message lands
#   · a mailbox-keyed push scopes to INBOX — Archive's message does NOT
#
# ⚠⚠ SO THE ABSENCE OF A ROW IS THE EVIDENCE, and everything that could produce
# that absence for another reason had to be closed:
#   · `--interval 3600`, so no periodic poll can sweep Archive. A periodic poll
#     is whole-account by construction and would make every row here a statement
#     about the scheduler.
#   · Archive is put in `sync_policy.watched`, or `plan_mailbox` never resolves
#     it and it goes unsynced under EVERY scope — a pass that would prove nothing.
#     The fixture asserts its own success (`POLICY=`) rather than assuming it.
#   · Mail is delivered AFTER the startup pass, which is due immediately
#     (`next_due: now`) and is whole-account.
#
# # Two phases, and only the second is a verdict
#
# `watcher.rs` resolves INBOX's row id once per CONNECT and caches it for the
# life of that connection — `lm_sync::watch::watch` takes `target` BY VALUE and
# loops internally, and `Woke::Refresh` does a NOOP and keeps going, so it never
# returns to re-resolve. Mailboxes are discovered by the first PASS. On a FRESH
# account those two race.
#
#   · PHASE 1 runs on a fresh store, and is a MEASUREMENT — it reports which way
#     the race went. Both outcomes are informative and neither is a failure.
#   · PHASE 2 restarts the daemon on the SAME store, where `mailboxes` is already
#     populated, so the watcher resolves INBOX before it connects. This is the
#     verdict: it is (c) working or not working.
#
# ⚠ Phase 1 is deliberately not asserted. Writing it as a verdict would make a
# race condition into a pass/fail row, which is a flaky harness — and a flaky
# harness is worse than no harness, because it teaches people to re-run.
#
# covers: crates/lm-app/src/watcher.rs crates/lm-app/src/sync_engine.rs crates/lm-sync/src/schedule.rs crates/lm-sync/src/driver.rs
#
# ⚠ FILE-LEVEL: the four files (c) actually changed or is dispatched through.
# `engine-live` already covers the wider engine loop; declaring the crates here
# would redden two harnesses for the same change and clear neither faster.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/idle-scope-live.sh
set -uo pipefail

IMAGE="dovecot/dovecot:latest"
# ⚠ Its own container name, so a run does not `docker rm -f` engine-live's or
# imap-tls-live's server out from under them.
NAME="lm-idle-scope"
USER_NAME="test"
USER_PASS="testpass"

# ⚠ Long enough for the startup pass to finish and the watcher to settle into
# IDLE before anything is delivered, and long enough after the delivery for the
# push and its pass to complete. Not longer: nothing here waits on an interval.
P1_SECS=45
P2_SECS=45
DELIVER_AT=15

# ⚠⚠ ASCII ONLY, AND THE FIRST RUN OF THIS HARNESS IS WHY. These subjects had
# em-dashes. A raw UTF-8 byte in a Subject header comes back out of the store
# DOUBLE-ENCODED — `e2 80 94` stored as `c3 a2 e2 82 ac e2 80 9d`, measured with
# hexdump on that run's log — so the glob matches below could never match, and
# every subject row reported the OPPOSITE of what the store held.
# ❗❗ INCLUDING THE ONE ROW THIS HARNESS EXISTS FOR. "Archive was not swept" is
# an ABSENCE, and an unmatchable string is absent too: `(c) the push was SCOPED`
# reported ok while phase 1's own dump proved both messages were stored. A green
# for the wrong reason, on the load-bearing row, before it was ever committed.
# ⚠ Whether that double-encoding is a defect is a QUESTION ABOUT CHARSETS, and
# this harness refuses to depend on the answer either way.
P1_ARCHIVE="p1 archive swept only by a whole account push"
P1_INBOX="p1 inbox the delivery that wakes IDLE"
P2_ARCHIVE="p2 archive a scoped push must NOT sweep this"
P2_INBOX="p2 inbox the delivery a scoped push must carry"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

# ⚠ Takes the harness lock: it drives docker AND runs `cargo build` against the
# shared tree and the shared cargo volume. `engine-live` does neither and is one
# of the lock-less scripts session 24 flagged; this one should not join it.
. "$repo/packaging/harness-lock.sh"
lm_harness_lock idle-scope-live

work="$(mktemp -d)"
WRONG=0
check() { # check <name> <ok:0|1> <detail>
  if [ "$2" = 1 ]; then printf '  ok    %s — %s\n' "$1" "$3"
  else printf '  WRONG %s — %s\n' "$1" "$3"; WRONG=$((WRONG+1)); fi
}
measured() { # measured <name> <detail>
  printf '  meas  %s — %s\n' "$1" "$2"
}
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  # ⚠ The container writes the store as root, so a plain `rm -rf` fails with
  # "Permission denied" and leaves the directory behind on every run.
  docker run --rm -v "$work:/rig" lm-mail/build-base:22.04 \
    rm -rf /rig/data >/dev/null 2>&1 || true
  rm -rf "$work"
  rm -f "$repo/dist/tls-test-ca.der"
}
trap cleanup EXIT

. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

# ⚠⚠ THE SECOND MAILBOX HAS TO EXIST ON THE SERVER, and it is created here
# rather than in the container so a failure is visible before anything is built.
if docker exec "$NAME" doveadm mailbox create -u "$USER_NAME" Archive >/dev/null 2>&1; then
  echo "==> created Archive on the server"
else
  echo "==> ⚠ could not create Archive — every scope row below will be meaningless"
fi

# ⚠⚠ THE OTHER CLIENT, as engine-live argues: `doveadm` mutates the mailbox on
# the SERVER, from the host, outside the process running the engine entirely. A
# change reaching the store can only have come through a pass the engine decided
# to take on its own.
deliver() { # deliver <subject> <mailbox>
  printf 'From: sender@example.com\r\nTo: %s@example.com\r\nSubject: %s\r\nMessage-ID: <%s@example.com>\r\nDate: Wed, 26 Aug 2026 12:00:00 +0000\r\n\r\nbody\r\n' \
    "$USER_NAME" "$1" "$(echo "$1" | tr -c 'a-zA-Z0-9' '-')" \
    | docker exec -i "$NAME" doveadm save -u "$USER_NAME" -m "$2" >/dev/null 2>&1
}

# ⚠⚠ ARCHIVE FIRST, AND THAT ORDER IS THE EXPERIMENT. The INBOX delivery is what
# wakes IDLE; Archive's message has to be sitting on the server ALREADY when the
# push fires, or a whole-account pass would miss it for a timing reason and the
# absence would read as scoping.
# ⚠ Waits on the phase sentinel rather than a fixed pad: the container installs
# packages and builds `lm-app` first, and engine-live records that prelude
# growing by ~57s and pushing every mid-run mutation before the first pass.
phase_deliveries() { # phase_deliveries <sentinel> <archive-subject> <inbox-subject>
  for _ in $(seq 1 900); do [ -f "$work/$1" ] && break; sleep 1; done
  sleep "$DELIVER_AT"
  deliver "$2" Archive
  sleep 2
  deliver "$3" INBOX
}
( phase_deliveries phase1-started "$P1_ARCHIVE" "$P1_INBOX"
  phase_deliveries phase2-started "$P2_ARCHIVE" "$P2_INBOX" ) &
deliverer=$!

echo
echo "==> two ${P1_SECS}s/${P2_SECS}s daemon runs on one store; deliveries at t+${DELIVER_AT}s of each"
docker run --rm --network host -v "$repo:/work" -v "$work:/rig" -w /work \
  -e "PORT=$port" -e "USER_NAME=$USER_NAME" -e "USER_PASS=$USER_PASS" \
  -e "CA_PATH=/rig/ca.crt" \
  -e "COLLECTION=/org/freedesktop/secrets/collection/session" \
  -e "STORE=/rig/data" -e "P1_SECS=$P1_SECS" -e "P2_SECS=$P2_SECS" \
  lm-mail/build-base:22.04 \
  bash packaging/lib/idle-scope-live-inner.sh 2>&1 | tee "$work/run.log"

wait "$deliverer" 2>/dev/null || true

docker run --rm -v "$repo:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true

echo
echo "==> verdicts"

p1=$(sed -n 's/^P1_SUBJECTS=//p' "$work/run.log" | tail -1)
p2=$(sed -n 's/^P2_SUBJECTS=//p' "$work/run.log" | tail -1)
policy=$(sed -n 's/^POLICY=//p' "$work/run.log" | tail -1)
boxes=$(sed -n 's/^P1_MAILBOXES=//p' "$work/run.log" | tail -1); : "${boxes:=0}"
inbox_id=$(sed -n 's/^P1_INBOX_ID=//p' "$work/run.log" | tail -1)

# ── the fixture asserts itself first ─────────────────────────────────────────
#
# ⚠⚠ THESE ROWS COME FIRST ON PURPOSE. Every verdict below is an absence, and an
# absence is produced just as well by a fixture that never armed the experiment.
grep -q 'ADD_OK' "$work/run.log" \
  && check "an account exists" 1 "ADD_OK" \
  || check "an account exists" 0 "add-account failed — see the log above"

case "$policy" in
  *'"INBOX"'*'"Archive"'*)
    check "BOTH mailboxes are in the watched set" 1 "$policy" ;;
  *)
    check "BOTH mailboxes are in the watched set" 0 \
          "Archive is not watched, so its absence below proves NOTHING: $policy" ;;
esac

[ "$boxes" -ge 2 ] \
  && check "discovery found both mailboxes" 1 "$boxes mailbox row(s), INBOX id=$inbox_id" \
  || check "discovery found both mailboxes" 0 \
       "$boxes row(s) — Archive was never discovered, so nothing below is about scoping"

# ── phase 1: a measurement, not a verdict ────────────────────────────────────
#
# ⚠⚠ WHAT THE SCOPED OUTCOME MEANS CHANGED ON 2026-08-31, and the old wording
# would now be a wrong explanation of a right answer. It said the scoped case
# meant "the first pass won the race". Until today that was the ONLY way to get
# here: `watcher.rs` resolved INBOX's row id once per CONNECT, so a watcher that
# connected first stayed whole-account for the life of the connection. The push
# path now re-tries the resolve, so there are TWO ways to be scoped and this
# line can no longer tell them apart.
# ❗ Left as a MEASUREMENT rather than promoted to a verdict, deliberately. The
# race still exists; what changed is that losing it now costs one push instead
# of a connection. A row asserting "always scoped" would be asserting the
# timing of a race.
case "$p1" in
  *"$P1_ARCHIVE"*)
    measured "PHASE 1 (fresh account): the push was WHOLE-ACCOUNT" \
             "Archive was swept — the watcher had no INBOX row for the first push either" ;;
  *)
    measured "PHASE 1 (fresh account): the push was ALREADY SCOPED" \
             "Archive was not swept — the watcher knew INBOX's row by the time it pushed, either from connect or from the push-path retry" ;;
esac
# ⚠⚠ A VERDICT, NOT A MEASUREMENT, AND IT IS THE GUARD ON EVERY GLOB BELOW.
# INBOX is in the watched set under BOTH scopes, so this row is independent of
# the race phase 1 measures — it can only fail if no push drove a pass, or if a
# delivered subject cannot be matched at all. The first run failed exactly here
# while the load-bearing row passed, which is what a false green looks like from
# the inside. Without this row an unmatchable subject is indistinguishable from
# correct scoping.
case "$p1" in
  *"$P1_INBOX"*)
    check "the harness can find its own delivered mail by subject" 1 \
          "phase 1's INBOX delivery is in the store, so the globs below mean something" ;;
  *)
    check "the harness can find its own delivered mail by subject" 0 \
          "phase 1's INBOX delivery is NOT matchable — every absence below is vacuous: $p1" ;;
esac

# ── phase 2: the verdict ─────────────────────────────────────────────────────
#
# ⚠⚠ THE POSITIVE ROW BEFORE THE NEGATIVE ONE. "Archive is absent" is satisfied
# by a push that never happened at all, so the scoping row means nothing unless
# the INBOX row below it passed.
case "$p2" in
  *"$P2_INBOX"*)
    check "an IDLE push drove a pass with NO interval to explain it" 1 \
          "the INBOX delivery reached the store at a 3600s poll interval" ;;
  *)
    check "an IDLE push drove a pass with NO interval to explain it" 0 \
          "the INBOX delivery never arrived — nothing was pushed, so the row below is vacuous" ;;
esac

case "$p2" in
  *"$P2_ARCHIVE"*)
    check "(c) the push was SCOPED — Archive was not swept" 0 \
          "Archive's message WAS stored: the push named the whole account" ;;
  *)
    check "(c) the push was SCOPED — Archive was not swept" 1 \
          "Archive's message is absent while INBOX's arrived — the job named one mailbox" ;;
esac

echo
if [ "$WRONG" = 0 ]; then echo "**all rows passed**"; else echo "**$WRONG wrong**"; fi
echo
echo "EXIT_RC=$WRONG"
exit "$WRONG"
