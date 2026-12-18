#!/usr/bin/env bash
# A refusal that cannot be mistaken for a result.
#
# ⚠⚠ SOURCED, NOT RUN. Sourced by `harness-lock.sh` (so every locking harness
# gets it) and directly by `test-matrix.sh`.
#
# # ❗❗ WHY THIS EXISTS — 2026-08-28, and it is a FALSE PASS, not a tidy-up
#
# `perturb-sandbox`, `perturb-selftest-gate` and `perturb-collate` drive
# `test-matrix.sh` against a DELIBERATELY PERTURBED build and read ANY non-zero
# exit as *"the perturbation went red ✓"* — a PASS. So every way the matrix can
# refuse to run is a way to score a pass for a perturbation nothing caught. That
# is the exact class `LM_MATRIX_STALE_OK` was added to remove, re-opened by the
# harness lock the day after.
#
# ⚠ The drivers also discarded the matrix's output (`>/dev/null 2>&1`), so the
# refusal SAID SO on stderr every time and nobody could have read it. A harness
# that explains itself into /dev/null is a harness that does not explain itself.
#
# # ⚠⚠ WHY THE MARKER AND NOT A NEW EXIT CODE
#
# HANDOFF proposed `exit 3`. The estate was surveyed before writing this and
# that would have made things worse in two directions at once:
#   · `2` ALREADY means "the harness could not do its job" — some twenty sites
#     across ten scripts, and `lib/integrity.sh` states it in words.
#   · `3` is ALREADY taken twice, for different things: `harness-staleness.sh`
#     uses it for *uncovered*, and `test-matrix.sh`'s container prep for
#     *PREP FAILED*.
# ❗ And `test-matrix.sh` cannot exit 2 for a RED — its verdict is
# `[ "$fail" -eq 0 ]`, which is 0 or 1 — so 2 was already unambiguous there.
#
# ⚠ The marker exists anyway, because "2 means refused" is true today by the
# arithmetic of which codes happen to be in use, not by anything that would stop
# a future refusal picking a different number. The exit code is the fast path;
# the marker is what survives somebody renumbering.

# ⚠ On its own line in the message rather than as a bare token, so a human
# reading a log sees REFUSING and a `grep` sees the marker in the same line.
LM_REFUSAL_MARKER="LM_HARNESS_REFUSAL"

# lm_refuse <headline> [<detail line> ...]
#
# ⚠ EXITS 2. Callers pass the reason WITHOUT a "REFUSING:" prefix — this adds
# it, together with the marker.
#
# ⚠⚠ MUST NOT BE CALLED FROM A SUBSHELL, for the reason `integrity_empty_row`
# gives: the `exit` would kill only the subshell and the run would carry on and
# print a summary that is not a summary.
lm_refuse() {
  local headline="${1:-the harness could not do its job}"
  shift 2>/dev/null || true
  echo "REFUSING [$LM_REFUSAL_MARKER]: $headline" >&2
  local l
  for l in "$@"; do echo "  $l" >&2; done
  exit 2
}
