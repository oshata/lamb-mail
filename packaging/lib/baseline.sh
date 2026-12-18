#!/usr/bin/env bash
# The unfiltered baseline row for the perturbation harnesses.
#
# ⚠⚠ SOURCED, NOT RUN. Source it beside `lib/integrity.sh`, then call it ONCE,
# immediately after the table header and BEFORE the first row:
#
#   . "$(dirname "${BASH_SOURCE[0]}")/lib/baseline.sh"
#   perturb_baseline -p lm-store
#
# The arguments are passed straight to `cargo test`, so a harness that covers
# two crates passes both (`-p lm-ingest -p lm-store`) and one that needs a flag
# passes it (`-p lm-store --locked`). ❗ There is deliberately NO way to pass a
# test-name filter: a filtered baseline is the exact defect this file exists to
# remove, and leaving the door open would mean somebody walks through it.
#
# # ❗❗ WHY THIS EXISTS — 2026-09-04, and it is a FALSE PASS, not a tidy-up
#
# Migration `0011` broke seven `lm-store` migration fixtures. On that same tree,
# in the same sweep:
#
#     perturb-store       rc=0   ✅ "green"
#     perturb-retention   rc=0   ✅ "green"
#     perturb-ingest      rc=1   ❌ BASE row: "HARNESS BUG — already red"
#
# while `cargo test -p lm-store` was **80 passed / 7 FAILED**. Two harnesses
# whose declared subject IS `lm-store` both reported the crate healthy while it
# was red, and the one that caught it does not even name `lm-store` first.
#
# ❗ The cause is one line. `perturb-store.sh` ran `cargo test -p lm-store
# "$filter"` PER ROW — a filtered run every time — so each row saw only the
# tests its own perturbation targeted and failures anywhere else in the crate
# were invisible. `perturb-ingest` alone ran an unfiltered baseline first.
#
# ⚠⚠ AND THE ESTATE ALREADY KNEW. `perturb-ingest.sh:67` says it in its own
# words: *"BASELINE. Without it, code broken for its own reasons makes every row
# below look like a firing control — `perturb-probes.sh` learned this the hard
# way."* The lesson was learned once, written down, applied to two harnesses,
# and never propagated to the other six that needed it.
#
# ❗ SO THE CLAIM A GREEN RUN MAKES WAS MUCH WEAKER THAN ITS NAME. Not "lm-store
# is green" but "these specific tests still fail when specifically perturbed" —
# and on an already-broken crate a row can go red FOR THE WRONG REASON and be
# scored as a perturbation correctly caught. That is the firing control, and no
# harness here could distinguish one from the other.
#
# ⚠ THE SAME MISTAKE WAS MADE BY HAND THE SAME DAY. Slice 2a was verified with
# `cargo test -p lm-store operations`, and *"11 passed"* was read off a line that
# also said *"76 filtered out"*. The harness and the human made the identical
# error four hours apart: a filtered test run reported as a test run.
#
# # ⚠⚠ WHY THIS REFUSES (exit 2) RATHER THAN COUNTING A FAILURE
#
# `perturb-ingest` counts its red baseline as one more `fail` and runs every row
# anyway, closing with exit 1. This file does NOT, and the difference is
# deliberate rather than drift:
#
#   · `lib/refusal.sh` records that `2` already means "the harness could not do
#     its job" across some twenty sites, and `lib/integrity.sh` states in words
#     why that is distinct from 1 — *"the whole point is that the run's results
#     are not results"*. A baseline that is red is precisely that case: every
#     row below it is measuring a crate that was already broken.
#   · Exit 1 says "a check failed", which sends a reader to the check. Exit 2
#     says "fix the tree first", which is the true instruction.
#   · It also stops ~20 minutes of cargo runs whose output cannot be read.
#
# ❗ `perturb-ingest` is NOT migrated onto this file in the same change that
# introduces it. It is the harness that caught `0011` and it is the estate's one
# working detector; changing its behaviour in the commit that adds its
# replacement would make a red sweep ambiguous about which half caused it.
# ⚠ Migrating it is a follow-up, and until then the two differ ON PURPOSE.

# perturb_baseline <cargo-test-args...>
#
# ⚠⚠ MUST NOT BE CALLED FROM A SUBSHELL, for the reason `lib/refusal.sh` and
# `lib/integrity.sh` both give: `lm_refuse` exits, and an exit from a subshell
# kills only the subshell — the run would carry on and print a summary that is
# not a summary.
perturb_baseline() {
  [ "$#" -gt 0 ] || lm_refuse "perturb_baseline needs the cargo package arguments"

  local out rc n
  # ⚠ 600, not the rows' 300. An unfiltered run compiles and executes the WHOLE
  # crate where a row runs one test, and the first one also pays for the build.
  # ⚠⚠ ONE literal, used by both the `timeout` and the message it prints. They
  # were two, and a test with a shortened limit printed "TIMED OUT after 600s"
  # after two seconds — a number that says one thing and means another, which is
  # the same defect class this whole file exists to remove.
  local limit=600
  out=$(timeout "$limit" cargo test "$@" 2>&1)
  rc=$?

  # ⚠ A timeout is not a red crate and must not be reported as one — it is the
  # harness failing to get an answer, which is the same refusal for a different
  # reason.
  if [ "$rc" -eq 124 ]; then
    echo "| BASE | unperturbed \`cargo test $*\` | — | **TIMED OUT after ${limit}s** |"
    lm_refuse "the unperturbed baseline did not finish in ${limit}s." \
      "No row below it can be trusted: nothing established the crate was green." \
      "Suspect a hung test or a cold build, not the perturbations."
  fi

  # ⚠ BOTH halves are load-bearing, and they are the ones `perturb-ingest` uses.
  # A crate with several test binaries prints several `test result:` lines, so
  # some OTHER binary's "0 failed" can be present while one binary FAILED —
  # which is why the second half is an absence test rather than a second match.
  # ❗ A crate that does not COMPILE prints neither, and lands here correctly.
  if echo "$out" | grep -q "0 failed" && ! echo "$out" | grep -q "FAILED"; then
    n=$(echo "$out" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' | awk '{t+=$1} END {print t+0}')

    # ⚠⚠ A BASELINE THAT RAN NOTHING IS NOT A BASELINE. `test result: ok. 0
    # passed; 0 failed` satisfies both checks above and is exactly the empty
    # reassurance this file was written to delete — the same shape as the
    # filtered run, arrived at from the other direction.
    if [ "${n:-0}" -eq 0 ]; then
      echo "| BASE | unperturbed \`cargo test $*\` | — | **RAN NO TESTS** |"
      lm_refuse "the unperturbed baseline ran ZERO tests." \
        "That is not a green crate, it is no measurement at all." \
        "Suspect the package arguments, a renamed crate, or a missing target."
    fi

    echo "| BASE | unperturbed \`cargo test $*\`, whole crate | — | $n passed ✓ |"
    return 0
  fi

  echo "| BASE | unperturbed \`cargo test $*\`, whole crate | — | **ALREADY RED** |"
  echo "$out" | grep -E "^error|FAILED|panicked" | head -5 | sed 's/^/      /'
  lm_refuse "the crate is ALREADY RED before a single perturbation was applied." \
    "Every row below would measure code that was broken for its own reasons," \
    "so a row going red proves nothing — that is the firing control." \
    "Fix the crate, then re-run this harness."
}
