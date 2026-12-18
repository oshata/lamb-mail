#!/usr/bin/env bash
# Drive `test-matrix.sh` as a nested child and tell a REFUSAL from a RED.
#
# ⚠⚠ SOURCED, NOT RUN. Source it as
#
#   . "$(dirname "${BASH_SOURCE[0]}")/lib/nested-matrix.sh"
#
# and call it with the environment the matrix needs, spelled out:
#
#   nested_matrix MATRIX="$TWO_IMAGES" LM_MATRIX_LANG="$lang"
#   case "$NESTED_MATRIX_VERDICT" in green|red|refused) … ;; esac
#
# # ❗❗ WHAT THIS REPLACED, AND WHY IT WAS A FALSE PASS
#
#   if MATRIX=… bash packaging/test-matrix.sh >/dev/null 2>&1; then
#     echo "STILL GREEN ✗"; else echo "went red ✓"; fi
#
# Three harnesses had this. It reads ANY non-zero exit as *the perturbation was
# caught*, so every way the matrix can REFUSE — a stale artefact, a missing
# AppImage, another session holding the harness lock — scored a PASS for a
# perturbation nothing detected. See `lib/refusal.sh` for why the fix is a
# marker plus the existing exit 2, and not the `exit 3` HANDOFF proposed.
#
# ⚠ `env "$@"` rather than a `VAR=x nested_matrix` prefix. Measured on bash
# 5.3.9 rather than assumed: the prefix form DOES reach the child and does NOT
# leak afterwards, so it would have worked — but it works by a rule about
# function invocation that a reader has to know, and getting it wrong would
# silently run the FULL nine-image matrix in place of two.
#
# ⚠ The child's output is CAPTURED, not discarded. The old form threw away the
# very sentence that would have explained the refusal.

# ⚠ Resolved from this file's own location at source time, so it does not
# depend on the caller's cwd — `perturb-collate` and `perturb-sandbox` both
# `cd` to the root first, and a harness that stops doing so should not silently
# start testing nothing.
LM_PACKAGING_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LM_NESTED_MATRIX="$LM_PACKAGING_DIR/test-matrix.sh"

# nested_matrix [VAR=value ...]
#
# Sets, and does not return:
#   NESTED_MATRIX_VERDICT   green | red | refused
#   NESTED_MATRIX_RC        the child's exit status
#   NESTED_MATRIX_WHY       the refusal headline, when there is one
#   NESTED_MATRIX_LOG       kept ONLY for a refusal; empty otherwise
# ⚠⚠ GENERALISED 2026-08-29 BECAUSE THERE WAS A FOURTH DRIVER AND THE FIRST
# PASS MISSED IT. `perturb-secrets` drives `keyring-matrix.sh` with exactly the
# shape this file exists to remove, and `keyring-matrix.sh` exits **1** when its
# probe binary is missing. A run against a tree that was never built scored
# every row as caught.
# ❗ The lesson is not "one more caller". The first fix asked "which harnesses
# drive test-matrix" when the question was "which harnesses read a child's exit
# status as a verdict".
nested_harness() {  # nested_harness <script-name> [VAR=value ...]
  local script="$1"; shift
  NESTED_MATRIX_VERDICT=""; NESTED_MATRIX_RC=""; NESTED_MATRIX_WHY=""; NESTED_MATRIX_LOG=""
  local log; log=$(mktemp)
  env "$@" bash "$LM_PACKAGING_DIR/$script" >"$log" 2>&1
  # ⚠⚠ THE VERY NEXT STATEMENT. `$?` is consumed by whatever ran last, and an
  # `echo` placed here to be helpful records the ECHO's status instead. That
  # exact substitution cost session 21 a run.
  NESTED_MATRIX_RC=$?

  # ⚠ Anchored to the start of the line. The marker is emitted by `lm_refuse`
  # and by nothing else, but the capture also holds nine distributions' worth of
  # container output and an unanchored match would be a hostage to it.
  local marked=""
  grep -q "^REFUSING \[${LM_REFUSAL_MARKER:-LM_HARNESS_REFUSAL}\]:" "$log" && marked=1

  case "$NESTED_MATRIX_RC" in
    0) NESTED_MATRIX_VERDICT=green ;;
    # ⚠ 2 is the estate's refusal status and `test-matrix.sh` cannot reach it
    # any other way — its verdict line is `[ "$fail" -eq 0 ]`, which is 0 or 1.
    2) NESTED_MATRIX_VERDICT=refused ;;
    # ⚠⚠ THE BELT TO THE BRACES, and the reason the marker exists at all: a
    # refusal that picks some OTHER number one day is still not a red. Without
    # this the classification rests entirely on which integers are currently
    # spoken for, which is precisely how the first version of this went wrong.
    *) if [ -n "$marked" ]; then NESTED_MATRIX_VERDICT=refused; else NESTED_MATRIX_VERDICT=red; fi ;;
  esac

  if [ "$NESTED_MATRIX_VERDICT" = refused ]; then
    NESTED_MATRIX_WHY=$(grep -m1 "^REFUSING" "$log" | sed 's/^REFUSING \[[^]]*\]: //; s/^REFUSING: //')
    # ⚠ Kept. A harness bug is the one outcome where the next question is
    # always "why", and the answer was in a file that used to be deleted.
    NESTED_MATRIX_LOG="$log"
  else
    rm -f "$log"
  fi
}

# ⚠ The original name, kept so the three matrix drivers need no edit - and
# because "nested_matrix" is what their own comments say.
nested_matrix() {
  nested_harness test-matrix.sh "$@"
}
