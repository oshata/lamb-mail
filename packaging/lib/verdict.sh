#!/usr/bin/env bash
# Scoring one perturbation row by WHY it went red, not by whether it did.
#
# ⚠⚠ SOURCED, NOT RUN. Source it beside `lib/integrity.sh` and `lib/baseline.sh`
# and call it from inside a row function:
#
#   out=$(timeout "$LIMIT" cargo test -p lm-store "$filter" 2>&1); rc=$?
#   cell=$(perturb_verdict "$rc" "$LIMIT" RED "$out") || fail=$((fail+1))
#   ...
#
# ❗ It prints the RESULT CELL only. The table around it stays with the harness,
# because the column layouts genuinely differ and unifying them would be a
# cosmetic change touching every row in the estate.
#
# # ❗❗ WHY THIS EXISTS — the `rc != 0` hole, open since 2026-09-04
#
# Twelve perturbation harnesses scored a row like this:
#
#     if [ "$rc" -ne 0 ]; then  echo "went red ✓"; pass=$((pass+1))
#
# A non-zero exit is not a firing control. It is FOUR different outcomes wearing
# one face, and only one of them is the thing the row claims to have shown:
#
#   * the test ran and FAILED             — the control fired. What we want.
#   * `timeout` killed it (rc 124)        — it HUNG. Nothing was asserted.
#   * the mutation did not COMPILE        — no test ran at all.
#   * the name filter matched NOTHING     — no test ran at all, and `cargo test`
#                                           exits 0, so this one scores as
#                                           STILL GREEN and gets investigated as
#                                           a missing control instead.
#
# ⚠ This is not hypothetical and it is not rare. `perturb-store`'s P3 and P7 have
# printed `went red ✓ ()` in **24 committed logs** — the empty parentheses being
# the count of tests that ran, which is none, because both rows perturb
# cancellation and the test then hangs until `timeout` kills it. For those two
# rows a hang IS the defect manifesting, and that is worth saying out loud rather
# than inferring from an rc that would say the same thing if the crate had
# stopped compiling.
#
# ❗ The estate already had the answer in ONE place. `perturb-app`'s `row()` has
# discriminated all four since it was written, including an explicit `HANG`
# expectation for the row that "goes red by hanging and can go red no other
# way". The lesson was learned once and never propagated — the same shape as the
# baseline hole `lib/baseline.sh` records, found the same way, a survey rather
# than a glance.
#
# # ⚠⚠ THE ORDER OF THE CHECKS IS LOAD-BEARING AND NOT OBVIOUS
#
# A COMPILE failure and a FAILING TEST both put a line matching `^error` in the
# output — a failing `cargo test` ends with
#
#     error: test failed, to rerun pass `-p lm-app --bin lm-mail`
#
# so a compile check placed first calls every genuine red a compile error. The
# totals have to be parsed FIRST, and the compile check consulted only when
# nothing ran. Measured against a real failing run on 2026-09-09, not reasoned
# about.

# perturb_verdict <rc> <limit-seconds> <expect> <output> [expect-string]
#
#   expect  RED   the row must make a test RUN and FAIL.
#           HANG  the row must make the test hang and be killed by `timeout`.
#                 ⚠ Declared per row, never inferred: a hang that nobody
#                 declared is indistinguishable from a harness that broke.
#
#   expect-string  OPTIONAL. When given, a red must ALSO carry this text, or the
#                  row scores **RED, WRONG REASON**. ⚠⚠ This is the difference
#                  between "something failed" and "the check I named failed":
#                  a mutation can easily break a DIFFERENT test in the same
#                  filter, and without this the row credits itself with a
#                  control that never ran. `perturb-app`, `-blob`, `-ingest`,
#                  `-sanitize` and `-thread` were all written with it from the
#                  start; the six migrated on 2026-09-09 were not, and adding it
#                  to them means reading every row's assertion — a separate job,
#                  named in HANDOFF rather than done silently here.
#
# Prints the result cell. Returns 0 if the row behaved as declared, 1 if not.
#
# ⚠ Deliberately does NOT exit or refuse. A single misbehaving row is a row to
# report and count, not a reason to abandon the other twenty — which is the
# opposite call from `perturb_baseline`, where a bad BASE invalidates everything
# below it and refusing is the only honest move.
perturb_verdict() {
  local rc="$1" limit="$2" expect="$3" out="$4" want="${5:-}"

  # ── 1. The clock, before anything else. ─────────────────────────────────────
  # `timeout` reports 124 and the output is whatever the test managed to print
  # before it was killed — which can include a `test result:` line from an
  # EARLIER binary in the same run. Parsing totals first would read that as the
  # answer.
  if [ "$rc" -eq 124 ]; then
    if [ "$expect" = HANG ]; then
      echo "RED ✓ (hung at ${limit}s, as it must)"
      return 0
    fi
    echo "**HUNG at ${limit}s — not the failure under test ✗**"
    return 1
  fi

  if [ "$expect" = HANG ]; then
    echo "**STILL TERMINATES ✗** (rc $rc — the hang this row exists to show is gone)"
    return 1
  fi

  # ── 2. What actually ran. ───────────────────────────────────────────────────
  # ⚠ SUMMED across test binaries. A crate with a lib target and an integration
  # target prints one `test result:` line each, and reading only the first is how
  # a failure in the second becomes invisible — the same absence-vs-first-match
  # trap `lib/baseline.sh` documents on its own two-part check.
  local totals totp totf
  totals=$(echo "$out" | grep -oE "[0-9]+ passed; [0-9]+ failed" \
            | awk -F"[ ;]+" '{p+=$1; f+=$3} END{print p+0, f+0}')
  totp=${totals%% *}; totf=${totals##* }

  # ── 3. Nothing ran. Two very different causes, and they must not merge. ─────
  if [ "${totp:-0}" -eq 0 ] && [ "${totf:-0}" -eq 0 ]; then
    # ❗ Consulted ONLY here — see the ordering note in the header. At this point
    # no test reported, so an `^error` line is the compiler's and not
    # `cargo test`'s parting summary.
    if echo "$out" | grep -qE "^error(\[|:)"; then
      echo "**DID NOT COMPILE ✗** (no test ran, so nothing was shown)"
      return 1
    fi
    # ⚠⚠ A NAME FILTER THAT MATCHES NOTHING EXITS 0 — "0 passed; 0 failed; N
    # filtered out". A renamed test silently deletes its own check, and without
    # this the row reports STILL GREEN and the next reader goes looking for a
    # missing control in the product.
    echo "**FILTER MATCHED NO TEST ✗** (rc $rc — the check may have been renamed)"
    return 1
  fi

  # ── 4. A test ran and failed. ───────────────────────────────────────────────
  if [ "${totf:-0}" -gt 0 ]; then
    # ⚠⚠ RED IS NOT YET A FIRING CONTROL WHEN THE ROW NAMED ITS REASON. A
    # perturbation that breaks some OTHER test inside the same filter produces
    # an identical count, and a row that stopped at the count would report a
    # check it never exercised. ❗ This is the discrimination `perturb-sync`
    # caught a real defect with on 2026-09-07 — a test that stayed green against
    # a mutated arm because it measured insertion order, not precedence.
    if [ -n "$want" ] && ! grep -qF -- "$want" <<<"$out"; then
      echo "**RED, WRONG REASON ✗** — no \"$want\" (${totp} passed, ${totf} failed)"
      return 1
    fi
    echo "RED ✓ (${totp} passed, ${totf} failed)"
    return 0
  fi

  # ── 5. Tests ran, none failed, and yet the process did not exit 0. ──────────
  # ⚠ Rare and worth its own cell rather than being folded into either
  # neighbour: a doctest failure, a panic in a harness thread, or a linker error
  # after a green run all land here. Calling it RED would credit the row with a
  # firing control it did not have; calling it STILL GREEN would hide a real
  # failure.
  if [ "$rc" -ne 0 ]; then
    echo "**RAN GREEN BUT EXITED $rc ✗** (${totp} passed, 0 failed — cause is not a test)"
    return 1
  fi

  echo "**STILL GREEN ✗** (${totp} passed, 0 failed)"
  return 1
}
