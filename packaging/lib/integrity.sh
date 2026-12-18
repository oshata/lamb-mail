#!/usr/bin/env bash
# Consecutive-empty-row integrity check for the perturbation harnesses.
#
# ⚠⚠ SOURCED, NOT RUN. Thirteen harnesses need this and it is deliberately in
# ONE place, for the reason `dovecot-tls.sh` already gives: two copies drift
# apart exactly where it costs the most. Source it as
#
#   . "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"
#
# Call `integrity_row_start` at the top of the harness's `row` function, and
# `integrity_empty_row "<subject-path>"` from EVERY branch that ends a row
# without a usable result. There is nothing to call on the success paths.
#
# ⚠⚠ THAT MEANS BOTH "the filter matched no test" AND "DID NOT COMPILE", and
# getting this wrong is how the first version of this check failed. It was wired
# only to the no-test branch, which is what a MISSING CRATE DIRECTORY produces
# (cargo cannot find the package, so no test runs). A missing SOURCE FILE
# produces a compile error instead — so `perturb-thread.sh`, whose subject is
# `src/lib.rs` rather than a directory, sailed past the check and printed
# `**1 passed / 11 failed**` about a file that had been deleted. Verified by
# doing it. The signal is "this row produced NO SIGNAL", and there are two ways
# for that to happen.
#
# # ⚠⚠ WHY THIS EXISTS — 2026-08-26
#
# A `perturb-app.sh` run was waited on in the foreground; the wait timed out and
# killed the script's PROCESS GROUP mid-run. The EXIT trap never fired,
# `restore()` never completed, and twenty files under `crates/lm-app` were left
# DELETED. Every row after that printed
#
#   **HARNESS BUG — the filter matched no test**
#
# — correctly, each filter really did match nothing — and the run closed with a
# normal-looking `**11 passed / 14 failed**`. A reader taking the summary line
# would have hunted a regression in code that was perfectly fine.
#
# ❗ EVERY ONE OF THOSE ROWS WAS INDIVIDUALLY RIGHT. That is the whole trap: a
# loud, correct, LOCAL failure repeated fourteen times reads as fourteen local
# problems when it is one global one. A tool that can say "matched no test"
# fourteen times should be able to say "my subject is missing" once.
#
# ⚠ THREE CONSECUTIVE, NOT ONE. A single mistyped filter is an ordinary harness
# bug and must keep reporting as itself, or one false summary has been traded
# for another. Three in a row is not a coincidence, and the first thing to
# suspect is the subject rather than the filters.
#
# ⚠ CONSECUTIVE, NOT A LIFETIME TOTAL. Three unrelated bad filters spread across
# a long run are three bugs, not a damaged tree.
#
# ⚠⚠ CONSECUTIVENESS IS COMPUTED FROM ROW NUMBERS, NOT FROM A RESET CALL, AND
# THE FIRST VERSION USED A RESET. That version had to be placed after every
# no-signal branch in every harness, and in `perturb-thread.sh` it was not:
# that harness detects "no test ran" with a literal `grep "0 passed; 0 failed"`,
# which a COMPILE FAILURE never prints, so the row fell through the reset on its
# way to the compile branch. Counter went 0-1-0-1 and never reached three; the
# run printed `**1 passed / 11 failed**` about a deleted file. Verified by doing
# it.
#
# ❗ The lesson is not "I put the call in the wrong place". It is that a design
# requiring a call on EVERY success path is a design that will be wrong in some
# harness — there are four success arms and their shapes differ. Row numbers
# need one call at one obvious place and cannot be half-applied.

# ⚠ Not `local`: these have to survive across calls, and a sourced file has no
# function scope to hang them on.
INTEGRITY_CONSEC=0
INTEGRITY_ROW=0
# ⚠ The row number of the last empty row. `-1` rather than 0 so the very first
# row cannot look like a continuation of a previous one.
INTEGRITY_LAST_EMPTY=-1

# ⚠ Overridable so the refusal itself is testable without waiting for three
# real rows. Not for tuning — a harness that sets this to 1 has re-introduced
# the false summary this file exists to prevent.
INTEGRITY_LIMIT=${INTEGRITY_LIMIT:-3}

# Call at the TOP of the harness's `row` function, before anything else.
#
# ⚠ Every row, including ones that return early — this is what makes "the last
# three rows" mean the last three rows rather than the last three that got far
# enough to be counted.
integrity_row_start() {
  INTEGRITY_ROW=$((INTEGRITY_ROW + 1))
}

# Call on the branch that reports "the filter matched no test".
#
# ⚠ EXITS THE HARNESS (status 2) rather than returning a code the caller might
# forget to check. 2 is the refusal status the rest of this estate already uses
# for "the harness could not do its job", distinct from 1 for "a check failed" —
# and the distinction matters here more than anywhere, because the whole point
# is that the run's results are not results.
#
# ⚠⚠ MUST NOT BE CALLED FROM A SUBSHELL. `INTEGRITY_CONSEC` would not persist
# and the `exit` would kill only the subshell, leaving the run to continue and
# print the summary this file exists to suppress. Every current caller invokes
# it from a plain function; if a harness ever pipes its row output, this stops
# working SILENTLY.
integrity_empty_row() {
  local subject="${1:-}"
  # ⚠ Adjacent rows only. If the previous empty row was not the row immediately
  # before this one, some row in between produced a result and the streak is
  # broken — no reset call needed anywhere.
  if [ "$INTEGRITY_LAST_EMPTY" -eq $((INTEGRITY_ROW - 1)) ]; then
    INTEGRITY_CONSEC=$((INTEGRITY_CONSEC + 1))
  else
    INTEGRITY_CONSEC=1
  fi
  INTEGRITY_LAST_EMPTY=$INTEGRITY_ROW
  [ "$INTEGRITY_CONSEC" -lt "$INTEGRITY_LIMIT" ] && return 0

  echo
  echo "**REFUSING: $INTEGRITY_CONSEC consecutive rows produced no result.**" >&2
  echo "  (no test ran, or the mutation did not compile — either way, no signal.)" >&2
  if [ -n "$subject" ] && [ ! -e "$subject" ]; then
    echo "  \`$subject\` IS MISSING — a restore did not complete." >&2
    echo "  The tree is damaged, not the code. Recover with:" >&2
    echo "    git checkout -- $subject" >&2
  else
    echo "  \`$subject\` is present, so this is NOT the killed-restore case." >&2
    echo "  Suspect the test binary, a renamed module, or a mutation that no" >&2
    echo "  longer applies cleanly — not the individual filters." >&2
  fi
  echo "  Rows already printed above are unreliable; do not read the summary." >&2
  exit 2
}
