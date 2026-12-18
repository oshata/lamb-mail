#!/usr/bin/env bash
# covers: packaging/lib/verdict.sh
#
# Does the row scorer tell the four outcomes apart?
#
#   bash packaging/verdict-selftest.sh
#
# Run it on the HOST. ⚠ It drives no container and needs no toolchain — no
# cargo, no crate, no docker — so it is one of the few here that classifies by
# `harness-staleness`'s LAST RESORT, the header line above. The two structural
# tests it prefers both come up empty for a script that only sources a library
# and feeds it strings, which is exactly what that fallback is for.
#
# ⚠⚠ WHY THIS IS A HARNESS AND NOT A COMMENT. `lib/verdict.sh` exists because
# twelve harnesses scored a row on `rc != 0`, which credits a control with
# firing when the test hung, did not compile, or was never selected. A scorer
# that gets THAT wrong is worse than the bug it replaces: it would put the
# estate's authority behind a wrong reading, in every harness at once.
#
# ❗ So the inputs here are SYNTHETIC — canned `(rc, output)` pairs, no cargo, no
# crate, no container. That is the point rather than a shortcut: the question is
# what the scorer concludes from a given pair, and driving it with a real crate
# would answer a different question slowly and only for the pairs that crate
# happens to produce. `perturb-staleness` made the same call for the same
# reason, and it is the only other harness here that cannot damage the tree.
#
# ⚠ What this does NOT prove: that the twelve harnesses have been MIGRATED, or
# that the strings it returns are the ones a reader wants. It proves the
# discrimination. Adoption is checked by the harnesses' own logs.
set -uo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 2

# ⚠ The scorer under test is named by the environment so the rows at the bottom
# can point this same script at a deliberately BROKEN copy. Defaults to the real
# one; nothing else ever sets it.
. "${LM_VERDICT_LIB:-packaging/lib/verdict.sh}"

# ⚠⚠ `--rows-only` runs the classification rows and STOPS. The proving rows
# re-enter this script with it, and without it they would re-enter themselves
# for ever.
ROWS_ONLY=0
[ "${1:-}" = "--rows-only" ] && ROWS_ONLY=1

pass=0; fail=0

# ⚠ The real shapes, copied from real runs rather than invented. A summary line
# a reader has never seen is not a test of anything.
OUT_FAILED='running 3 tests
test a ... ok
test b ... FAILED

failures:
    b

test result: FAILED. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out

error: test failed, to rerun pass `-p lm-store --lib`'

OUT_GREEN='running 3 tests
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'

OUT_NOCOMPILE='   Compiling lm-store v0.0.1
error[E0308]: mismatched types
   --> crates/lm-store/src/lib.rs:41:9
error: could not compile `lm-store` (lib) due to 1 previous error'

OUT_NOFILTER='running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 268 filtered out'

# ⚠⚠ TWO BINARIES, THE SECOND ONE RED. The single-match reading of this output
# finds "5 passed; 0 failed" and calls the row green while a test failed.
OUT_TWO_BINARIES='running 5 tests
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

running 2 tests
test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out'

OUT_HUNG='running 2 tests
test a ... ok'

# row <id> <what it feeds in> <rc> <expect> <output> <substring the cell must have> <must the row PASS?>
row() {
  local id="$1" desc="$2" rc="$3" expect="$4" out="$5" want="$6" should_pass="$7"
  # ⚠ $8 is the optional expect-STRING handed to the scorer — distinct from
  # $want, which is what THIS suite requires the resulting cell to say. Two
  # different assertions that would be easy to conflate.
  local expect_str="${8:-}"
  local cell got_rc=0
  cell=$(perturb_verdict "$rc" 300 "$expect" "$out" "$expect_str") || got_rc=1

  local verdict
  if ! grep -qF -- "$want" <<<"$cell"; then
    verdict="**WRONG CELL ✗** — got: $cell"
    fail=$((fail+1))
  elif [ "$should_pass" = yes ] && [ "$got_rc" -ne 0 ]; then
    verdict="**RIGHT CELL, COUNTED AS A FAILURE ✗** — $cell"
    fail=$((fail+1))
  elif [ "$should_pass" = no ] && [ "$got_rc" -eq 0 ]; then
    # ❗❗ THE ROW THAT MATTERS MOST. A scorer that prints the right words and
    # then returns 0 anyway would make every summary in the estate wrong while
    # every table read correctly.
    verdict="**RIGHT CELL, COUNTED AS A PASS ✗** — $cell"
    fail=$((fail+1))
  else
    verdict="ok ✓  ($cell)"
    pass=$((pass+1))
  fi
  printf '| %-3s | %-46s | %s |\n' "$id" "$desc" "$verdict"
}

echo "| #   | Input the scorer is given                      | Result |"
echo "| --- | --- | --- |"

# ── the one outcome that is a firing control ────────────────────────────────
row V1 "a test ran and failed" \
  101 RED "$OUT_FAILED" "RED ✓ (2 passed, 1 failed)" yes

# ⚠ The ordering trap in one row: this output ALSO contains `error: test
# failed`, so a scorer that checks for a compile error first calls every real
# red a compile failure.
row V2 "a real red is not mistaken for a compile error" \
  101 RED "$OUT_FAILED" "RED" yes

row V3 "totals are summed, so a red second binary is seen" \
  101 RED "$OUT_TWO_BINARIES" "RED ✓ (6 passed, 1 failed)" yes

# ── the three that are NOT ──────────────────────────────────────────────────
row V4 "timeout killed it and no hang was declared" \
  124 RED "$OUT_HUNG" "HUNG at 300s" no

row V5 "the mutation did not compile" \
  101 RED "$OUT_NOCOMPILE" "DID NOT COMPILE" no

row V6 "the name filter matched nothing, and cargo exited 0" \
  0 RED "$OUT_NOFILTER" "FILTER MATCHED NO TEST" no

row V7 "the control simply did not fire" \
  0 RED "$OUT_GREEN" "STILL GREEN" no

# ── the declared hang, both ways round ──────────────────────────────────────
row V8 "a declared HANG row that hung" \
  124 HANG "$OUT_HUNG" "RED ✓ (hung at 300s" yes

# ⚠⚠ THE OTHER DIRECTION, AND IT IS THE REASON `HANG` IS DECLARED PER ROW. If a
# row that has always hung starts terminating, something changed — and under the
# old `rc != 0` scoring a newly-FAILING P3 and a still-hanging P3 were the same
# green tick.
row V9 "a declared HANG row that stopped hanging" \
  101 HANG "$OUT_FAILED" "STILL TERMINATES" no

# ── the leftover ────────────────────────────────────────────────────────────
# ⚠ Tests all green, process still non-zero: a doctest failure or a link error
# after a clean run. Neither neighbour is honest about it.
row V10 "every test passed but the process exited non-zero" \
  101 RED "$OUT_GREEN" "RAN GREEN BUT EXITED 101" no

# ── the named reason ────────────────────────────────────────────────────────
#
# ⚠⚠ A COUNT IS NOT A REASON. A mutation that breaks a DIFFERENT test inside the
# same filter produces "0 passed, 1 failed" exactly like the intended one, so a
# row that named its assertion and then scored only on the count would credit
# itself with a control it never exercised.

row V11 "a red carrying the reason the row named" \
  101 RED "$OUT_FAILED" "RED ✓ (2 passed, 1 failed)" yes "test b"

row V12 "a red that broke something else instead" \
  101 RED "$OUT_FAILED" "RED, WRONG REASON" no "a reason nobody printed"

# ⚠ And the string must not resurrect a row that never ran: a filter matching
# nothing stays a filter matching nothing, whatever was asked for.
row V13 "an expect string does not rescue a run with no tests" \
  0 RED "$OUT_NOFILTER" "FILTER MATCHED NO TEST" no "test b"

if [ "$ROWS_ONLY" = 1 ]; then
  echo
  echo "**$pass passed / $fail failed.**"
  [ "$fail" -eq 0 ] || exit 1
  exit 0
fi

# ── the rows that watch the watcher ─────────────────────────────────────────
#
# ⚠⚠ EVERYTHING ABOVE THIS LINE PASSES AGAINST A SCORER THAT IS CORRECT. None
# of it shows the suite can FAIL, which is the only claim that makes a green run
# worth anything — this estate has spent two sessions on tests that passed for
# the wrong reason. So these rows break `lib/verdict.sh` on a COPY and require
# the classification rows above to go red.
#
# ❗ A COPY, always. `perturb-staleness` is the only other harness here that
# cannot damage the working tree and this one keeps that property: the original
# is never written to, so a kill -9 between rows leaves nothing to restore.

prove() {
  local id="$1" desc="$2" mutation="$3" must_break="$4"
  local dir copy
  dir=$(mktemp -d "${TMPDIR:-/tmp}/lm-verdict-prove.XXXXXX")
  copy="$dir/verdict.sh"
  cp packaging/lib/verdict.sh "$copy"
  perl -0777 -i -pe "$mutation" "$copy"

  if cmp -s "$copy" packaging/lib/verdict.sh; then
    printf '| %-3s | %-46s | %s |\n' "$id" "$desc" "**HARNESS BUG — mutation did not apply ✗**"
    fail=$((fail+1)); rm -rf "$dir"; return
  fi

  # ⚠ Re-runs THIS script with the perturbed copy substituted, in a child shell,
  # so the parent keeps the real scorer. LM_VERDICT_LIB is read at the top.
  local out child_rc=0
  out=$(LM_VERDICT_LIB="$copy" bash "$0" --rows-only 2>&1) || child_rc=$?
  rm -rf "$dir"

  # ⚠⚠ THE FIRST VERSION OF THIS TEST WAS THEATRE, and it is worth saying how.
  # It scored the child by `grep -c ✗` and by grepping for the row id — and a
  # HEALTHY run prints ✗ inside the cell text of V4, V5, V6, V7, V9 and V10
  # (their correct answers ARE failure verdicts) and prints every row id no
  # matter what. Both conditions were true before anything was broken. It
  # reported "7 rows went red" where the real number was 2, and it would have
  # passed against a mutation that changed nothing at all.
  # ❗ Scored now on the child's EXIT CODE — the suite's own summary — and on the
  # named row carrying one of the verdict markers `row()` emits only on failure.
  local line
  line=$(grep -E "^\| $must_break " <<<"$out")

  if [ "$child_rc" -eq 0 ]; then
    printf '| %-3s | %-46s | %s |\n' "$id" "$desc" "**THE SUITE STAYED GREEN ✗** (broken scorer went unnoticed)"
    fail=$((fail+1)); return
  fi
  case "$line" in
    *"WRONG CELL"*|*"COUNTED AS"*)
      local n
      n=$(grep -cE "WRONG CELL|COUNTED AS" <<<"$out")
      printf '| %-3s | %-46s | %s |\n' "$id" "$desc" "caught it ✓ ($must_break went red; $n row(s) in all)"
      pass=$((pass+1)) ;;
    *)
      printf '| %-3s | %-46s | %s |\n' "$id" "$desc" "**RED, BUT $must_break STAYED GREEN ✗** — wrong row noticed"
      fail=$((fail+1)) ;;
  esac
}

# ⚠⚠ The check the whole scorer turns on. Without it a hang is scored by
# whatever the totals happen to say, and P3/P7 in `perturb-store` go back to
# `went red ✓ ()`.
prove W1 "the rc=124 branch is removed" \
  's/  if \[ "\$rc" -eq 124 \]; then/  if false; then/' \
  "V4"

# ⚠⚠ THE ORDERING TRAP, and it is the one a reader would not predict. A failing
# `cargo test` ends with `error: test failed, to rerun pass ...`, so hoisting the
# compile check above the totals parse makes every genuine red report DID NOT
# COMPILE — the harness would then declare its own working controls broken.
prove W2 "the compile check is hoisted above the totals" \
  's/  # ── 2\. What actually ran\./  if echo "\$out" | grep -qE "\^error\(\\\\\[|:\)"; then\n    echo "**DID NOT COMPILE**"\n    return 1\n  fi\n  # ── 2. What actually ran./' \
  "V1"

# ⚠⚠ THE NEWEST CHECK, AND THE ONE MOST EASILY WRITTEN AS A NO-OP. Dropping the
# expect-string test leaves every row still reporting RED ✓ — the tables would
# read exactly as they do now, and every "RED, WRONG REASON" the estate has ever
# caught would silently become a pass.
prove W3 "the expect-string check is dropped" \
  's/    if \[ -n "\$want" \] && ! grep -qF -- "\$want" <<<"\$out"; then/    if false; then/' \
  "V12"

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
