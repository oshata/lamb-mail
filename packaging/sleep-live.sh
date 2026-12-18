#!/usr/bin/env bash
# covers: crates apps packaging/build-appimage.sh
# ⚠⚠ BROADENED 2026-08-27 FROM `crates/lm-app/src/sleep.rs`, THE THIRD AND LAST
# HARNESS WITH THIS DEFECT. Like tripwires.sh and test-matrix.sh, this harness
# measures the SHIPPED ARTEFACT — and it already knew that: its own guard below
# refuses on `git log -- crates apps packaging/build-appimage.sh`, the broad set.
# The declaration and the guard disagreed, and `harness-staleness.sh` reads the
# declaration.
#
# ❗ SO THIS HARNESS WOULD HAVE REPORTED "current" WHILE REFUSING TO RUN, which
# is the same contradiction tripwires.sh was caught in on d837c10 — a green
# tracker row beside an exit-2 refusal, each answering a different question.
# ⚠ The refusal is what made it survivable: it would not have produced a false
# GREEN, only a false "no need to run". test-matrix.sh, which has no guard, was
# the dangerous one.
# evidence: docs/spike/sleep-live-*.log
# Run from the repo root, on the HOST (it needs the real logind).
#
#   bash packaging/sleep-live.sh
#
# 04 §2.5's `PrepareForSleep` listener, against the REAL logind — the half no
# container can see.
#
# ⚠⚠ WHY THIS EXISTS, AND THE CLAIM IT CORRECTS. HANDOFF recorded on 2026-08-26
# that this was STRUCTURALLY untestable: *"the machine that can see logind
# cannot compile, and the one that compiles cannot see logind."* That is wrong,
# and wrong in a way worth naming: it conflates COMPILING with RUNNING. The
# container builds the artefact; the host runs it. `packaging/tripwires.sh`
# already inspects that container-built binary on the host, so the estate
# already depends on exactly this split. The gap was never structural — only
# unwritten.
#
# ⚠ Unit tests cover the budget arithmetic and the no-logind degradation. What
# they cannot cover is whether logind GRANTS us the lock, whether the `why`
# string we compiled in is the one it publishes, and whether we let go of it.
# Those need a real bus and a real login1.
#
# # ⚠⚠ WHAT THIS DOES NOT TOUCH
#
# * **The real store.** `XDG_DATA_HOME` is a scratch dir, and C2 below is a
#   CONTROL that proves it took effect rather than an assumption.
# * **The real keyring.** `DBUS_SESSION_BUS_ADDRESS` is unset and
#   `XDG_RUNTIME_DIR` is scratch, so there is no session bus to find and the
#   Secret Service is unreachable. ⚠ logind is on the SYSTEM bus, which is a
#   different socket at a fixed path, so this isolates the keyring WITHOUT
#   isolating the thing under test. C3 asserts both halves of that.
# * **The running app's binary.** `XDG_CACHE_HOME` is scratch, so
#   `lm-relocate` copies into the sandbox rather than over
#   `~/.cache/lmm/bin/lm-mail`, which a live instance may be executing.
#
# ⚠ `--sync-daemon` is headless and exits before any window is created, so this
# needs no display and cannot collide with the viewport tab on :94.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# Two Claude sessions drove this tree at once on 2026-08-28 and put a live
# perturbation into a commit. A nested call (perturb-* driving test-matrix)
# inherits the lock and proceeds; an unrelated second runner is refused.
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock sleep-live
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 2

APPIMAGE=dist/Lamb-Mail-0.0.1-x86_64.AppImage
BIN=dist/Lm-mail.AppDir/usr/bin/lm-mail
WHO="Lamb Mail"
WHY="Closing pooled IMAP connections before suspend"
RUN_SECS=20
# ⚠ See C6. Pre-fix this run produced 15; three failures trip the local breaker
# and the first backoff step is 30 s, which is longer than the whole window.
MAX_FAILS=6

pass=0; fail=0
ok()   { printf '  %-46s ✓  %s\n' "$1" "${2:-}"; pass=$((pass+1)); }
bad()  { printf '  %-46s ✗  %s\n' "$1" "${2:-}"; fail=$((fail+1)); }

[ -x "$APPIMAGE" ] || { echo "REFUSING: no AppImage at $APPIMAGE — build first" >&2; exit 2; }

# ⚠⚠ REFUSE ON A STALE ARTEFACT, same rule and same reasoning as tripwires.sh:
# on 2026-08-26 that suite reported 9/0 about a binary two hours behind the
# source. A live harness measuring a stale build is worse, because it produces
# a GREEN row about code that is not in the artefact.
NEWEST=$(git log -1 --format=%ct -- crates apps packaging/build-appimage.sh 2>/dev/null)
if [ -n "${NEWEST:-}" ]; then
  BUILT=$(stat -c %Y "$APPIMAGE" 2>/dev/null || echo 0)
  if [ "$BUILT" -lt "$NEWEST" ]; then
    echo "REFUSING: $APPIMAGE was built $(date -d "@$BUILT" '+%F %T') but the newest" >&2
    echo "  commit touching crates/ or apps/ is $(date -d "@$NEWEST" '+%F %T'). Rebuild." >&2
    exit 2
  fi
fi

# ⚠⚠ AND REFUSE ON AN ARTEFACT BUILT FROM DIFFERENT SOURCE — the other half of
# the rule above, added 2026-08-29 after a green that was wrong. The guard above
# is a RECENCY guard: it catches an artefact BEHIND the source and passes one
# that is AHEAD of it. A perturbation harness rebuilds from a perturbed tree and
# then restores crates/, leaving an artefact newer than every commit and built
# from source that no longer exists. See packaging/lib/provenance.sh.
# shellcheck source=packaging/lib/provenance.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/provenance.sh"
lm_require_artefact_provenance "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" "sleep-live"

# ⚠ The needle check is a REFUSAL, not a row. If the listener is not in the
# binary, every assertion below would fail for the same reason and the table
# would read like four independent defects instead of one absent feature.
if [ "$(strings -n 8 "$BIN" | grep -c "IMAP connections before suspend")" -lt 1 ]; then
  echo "REFUSING: the sleep listener is not in $BIN — nothing below could pass." >&2
  exit 2
fi

echo "sleep-live against the real logind — $(date '+%F %T')"
echo

WORK=$(mktemp -d /tmp/lmsleep.XXXXXX)
DAEMON_PID=""
cleanup() {
  [ -n "$DAEMON_PID" ] && kill "$DAEMON_PID" 2>/dev/null
  rm -rf "$WORK"
}
trap cleanup EXIT

export XDG_DATA_HOME="$WORK/data"
export XDG_CACHE_HOME="$WORK/cache"
export XDG_RUNTIME_DIR="$WORK/run"
mkdir -p "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"
unset DBUS_SESSION_BUS_ADDRESS

# --- C3: the isolation is real in BOTH directions ---------------------------
if [ -S /run/dbus/system_bus_socket ]; then
  ok "C3a system bus reachable (logind can be asked)"
else
  bad "C3a system bus reachable" "no /run/dbus/system_bus_socket — nothing below is meaningful"
fi
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] && [ ! -S "$XDG_RUNTIME_DIR/bus" ]; then
  ok "C3b session bus UNreachable (real keyring untouchable)"
else
  bad "C3b session bus UNreachable" "a session bus is visible — the real Secret Service is in reach"
fi

# --- C1: no Lamb Mail inhibitor before we start -----------------------------
# ⚠ A control, not a formality: without it, a lock leaked by an earlier run — or
# by the app the owner has open on :94 — would make C4 pass with nothing to do
# with this harness.
if systemd-inhibit --list 2>/dev/null | grep -qF "$WHO"; then
  bad "C1 no '$WHO' inhibitor at start" "one is already held — C4 would prove nothing"
else
  ok "C1 no '$WHO' inhibitor at start"
fi

# --- C2: the store we are about to use is OURS ------------------------------
# ⚠⚠ THE CONTROL THAT PROVES XDG_DATA_HOME TOOK EFFECT. The owner's real store
# is seeded and HAS accounts, so if this run were somehow reading it, the daemon
# would start instead of refusing — and this harness would be driving the real
# store while believing it was in a sandbox. "No enabled accounts" is the only
# answer an empty scratch store can give.
first=$("$APPIMAGE" --sync-daemon 1 2>&1); frc=$?
if [ "$frc" -eq 2 ] && echo "$first" | grep -q "no enabled accounts"; then
  ok "C2 scratch store is empty (XDG_DATA_HOME took effect)"
else
  bad "C2 scratch store is empty" "rc=$frc: $(echo "$first" | tail -1)"
  echo "  REFUSING to continue: the store this would drive is not provably the sandbox." >&2
  exit 2
fi

DB="$XDG_DATA_HOME/lm-mail/store.db"
[ -f "$DB" ] || { echo "REFUSING: the daemon did not create $DB" >&2; exit 2; }

# ⚠ Port 1 on loopback: the pass WILL fail with a refused connection, and that
# is fine — the inhibitor is taken when the engine STARTS, before any pass. A
# reachable server would make this harness depend on Dovecot for a property that
# has nothing to do with IMAP.
sqlite3 "$DB" <<SQL
INSERT INTO accounts
  (id, uuid, display_name, email, kind, protocol_config, secret_handle,
   sync_policy, enabled, state, created_at, updated_at)
VALUES
  (1, 'sleep-live', 'probe', 'probe@example.invalid', 'imap',
   '{"imap":{"host":"127.0.0.1","port":1,"security":"implicit_tls","username":"probe"}}',
   'handle:sleep-live',
   '{"window_days":1,"interval_secs":3600,"watched":[]}',
   1, '{}', 0, 0);
SQL
[ $? -eq 0 ] || { echo "REFUSING: could not seed the scratch account" >&2; exit 2; }

# --- run the daemon and watch for the lock ----------------------------------
"$APPIMAGE" --sync-daemon "$RUN_SECS" > "$WORK/daemon.log" 2>&1 &
DAEMON_PID=$!

held=""
for _ in $(seq 1 60); do
  held=$(systemd-inhibit --list 2>/dev/null | grep -F "$WHO")
  [ -n "$held" ] && break
  kill -0 "$DAEMON_PID" 2>/dev/null || break
  sleep 0.5
done

if [ -n "$held" ]; then
  ok "C4a '$WHO' holds an inhibitor while running"
else
  bad "C4a '$WHO' holds an inhibitor while running" "never appeared in $RUN_SECS s"
  echo "  daemon log:"; sed 's/^/    /' "$WORK/daemon.log" | tail -6
fi

# ⚠ The WHAT and MODE are asserted, not just the presence. A `block` inhibitor
# would also show up here and would be a DIFFERENT and much worse behaviour —
# it stops the machine suspending at all rather than delaying it briefly.
if echo "$held" | grep -qw sleep && echo "$held" | grep -qw delay; then
  ok "C4b it is a sleep/delay lock, not block"
else
  bad "C4b it is a sleep/delay lock, not block" "${held:-nothing held}"
fi

# ⚠ The reason string is asserted because it is the one thing in this file that
# is also compiled into the binary — it is what makes this a test of OUR code
# rather than of anything that happens to be called Lamb Mail.
if echo "$held" | grep -qF "$WHY"; then
  ok "C4c the published reason is the one we compiled in"
else
  bad "C4c the published reason is the one we compiled in" "${held:-nothing held}"
fi

# --- C5: released when the process goes away --------------------------------
wait "$DAEMON_PID"; drc=$?
DAEMON_PID=""
sleep 1
if systemd-inhibit --list 2>/dev/null | grep -qF "$WHO"; then
  bad "C5 inhibitor released on exit" "still held after the daemon exited — every suspend is now delayed"
else
  ok "C5 inhibitor released on exit"
fi

# ⚠ Reported, NOT asserted. The seeded account points at a closed port, so the
# pass fails and `--sync-daemon` exits 1 by design. Asserting 0 here would make
# this harness red for the one thing it is not about.
echo
echo "  (daemon exit $drc — 1 is expected: the probe account's port is closed)"
sed -n 's/^sync-daemon: /  /p' "$WORK/daemon.log"

# --- C6: the failure RATE, which this harness found and then only reported ----
#
# ⚠⚠ THIS LINE WAS PRINTED AND UNCHECKED FOR TWO SESSIONS, AND IT WAS THE
# EVIDENCE OF A REAL DEFECT THE WHOLE TIME. The probe account has a closed port
# and no keyring, so every pass fails with a NON-server fault — which
# deliberately does not touch 02 §8's breaker. `record` then requeued it
# immediately, and its own comment said "the breaker is what stops this becoming
# a hot loop" while this was the one branch where no breaker was touched.
#
# ❗ The observed count was **15 failures in 20 s**, and that number is not
# approximate: `Rate`'s default is burst 5 at 0.5/s, so `5 + 0.5 × 20 = 15`
# exactly. The token bucket was provably the ONLY thing bounding it, and 10 §2.3
# says a refresh failure "does not retry into a lockout" — 0.75 attempts a
# second is how a client earns one.
#
# ⚠ The ceiling is deliberately LOOSE. This asserts "not a hot loop", not a
# precise ladder position: the daemon's window is wall-clock and a slow machine
# could land one attempt either side. The unit tests own the exact ladder
# (`a_local_fault_gets_02_8s_ladder_without_touching_the_server_breaker`); this
# row owns the only question they cannot answer — whether the REAL daemon still
# hammers.
fails=$(sed -n 's/^sync-daemon: .*[^0-9]\([0-9][0-9]*\) failure(s).*/\1/p' "$WORK/daemon.log" | tail -1)
: "${fails:=-1}"
if [ "$fails" -ge 0 ] && [ "$fails" -le "$MAX_FAILS" ]; then
  ok "C6 a failing account is not hot-looped ($fails failures in ${RUN_SECS}s, ceiling $MAX_FAILS)"
elif [ "$fails" -lt 0 ]; then
  bad "C6 a failing account is not hot-looped" "could not read a failure count from daemon.log — the check did not run"
else
  bad "C6 a failing account is not hot-looped" \
      "$fails failures in ${RUN_SECS}s exceeds $MAX_FAILS — the local breaker is not throttling (15 was the pre-fix number)"
fi

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
