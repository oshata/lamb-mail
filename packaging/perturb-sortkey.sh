#!/usr/bin/env bash
# Perturbation harness for lm-collate — the ICU sort keys that sender ordering
# will be built on.
#
# For each perturbation: break the thing deliberately, run the check that is
# supposed to be watching it, and require that check to FAIL. A check that still
# passes against a broken implementation is not a check.
#
# This crate needs it more than most, not less. Its whole job is to agree with
# something in another language, in another process, that this suite cannot see
# — `Intl.Collator` in the webview. The agreement is pinned by one duplicated
# string literal, and a duplicated literal is exactly the kind of check that can
# rot into decoration without anyone noticing.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -w /work \
#     lm-mail/build-base:22.04 bash packaging/perturb-sortkey.sh
#
# It edits crates/lm-collate/src/lib.rs in place and restores it on exit,
# including on interrupt. If it is ever killed with -9, `git diff` that file.
#
# A mutation that no longer applies is reported as a HARNESS BUG rather than
# passed over: a perturbation that silently fails to perturb would report the
# check as sound when nothing was tested.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — the CONTAINER half of the lock.
# This harness backs up and perturbs `crates/` in the MOUNTED tree, which is the
# hazard `harness-lock.sh` exists for, and the lock cannot be taken from in
# here: a host `flock` is invisible inside the container. So the host takes it
# and this refuses without it.
# ❗ The `docker run …` line in this file's header is therefore no longer the
# way to run it. It is left in place because it documents what the wrapper does
# — and because a stale hint that REFUSES is harmless, while a stale hint that
# still works is what put two sessions in one tree on 2026-08-28.
#     bash packaging/harness-run.sh perturb-sortkey
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-sortkey

LIB=crates/lm-collate/src/lib.rs
BAK=$(mktemp)
cp "$LIB" "$BAK"
restore() { cp "$BAK" "$LIB"; }
# ⚠⚠ THE BACKUP IS REMOVED AT EXIT, AND `restore` CANNOT DO IT ITSELF.
# `restore` is called MANY times during a run — once after every perturbation —
# so deleting the backup inside it would destroy the copy the NEXT restore
# needs, and the run would leave perturbed source behind. That is the 2026-08-28
# failure exactly. So the removal belongs in the trap, after a final restore.
# ⚠ Order matters and is deliberate: restore FIRST, remove SECOND. If the
# removal fails, the source has already been put back — the litter is the cheap
# failure and a perturbed working tree is the expensive one.
# ⚠⚠ `EXIT` ALONE. Do NOT add `INT TERM`: measured 2026-08-30, bash runs the EXIT
# trap on an untrapped SIGTERM anyway, and adding them made an interrupted rig
# exit **0** with a partial result that a chain script scraped as success.
trap 'restore; rm -f "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"
# ⚠⚠ The unfiltered whole-crate baseline — see the header of the file it
# sources. Until 2026-09-04 this harness ran ONLY filtered tests, so a crate that
# was already red read as green and every row below could be a firing control.
. "$(dirname "${BASH_SOURCE[0]}")/lib/baseline.sh"
# ⚠⚠ The row scorer, adopted 2026-09-09. Every row here was scored on
# `rc != 0`, which ticks a control that hung, failed to compile, or was
# never selected. ❗ These five were migrated to lib/baseline.sh together
# in one 2026-09-04 batch and carried the same second defect out of it.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"
# ⚠ ONE literal for the clock and the message that reports it.
LIMIT=300

pass=0; fail=0

run_perturbation() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" mutator="$4"
  restore
  eval "$mutator"
  if cmp -s "$LIB" "$BAK"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$LIB"; return
  fi

  local out rc n_run
  out=$(timeout "$LIMIT" cargo test -p lm-collate "$filter" 2>&1)
  rc=$?
  n_run=$(sed -n 's/^test result: .* \([0-9]\+\) passed; \([0-9]\+\) failed.*/\1 passed, \2 failed/p' <<<"$out" | head -1)

  # ⚠⚠ SCORED ON WHY, NOT ON rc — see lib/verdict.sh. A non-zero exit is four
  # outcomes wearing one face, and only one of them is a firing control.
  local cell
  if cell=$(perturb_verdict "$rc" "$LIMIT" "${expect:-RED}" "$out"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"
  # ❗ From the function body, never a subshell — lib/integrity.sh says why.
  case "$cell" in
    *"DID NOT COMPILE"*|*"FILTER MATCHED NO TEST"*) integrity_empty_row "${LIB:-${SRC:-}}" ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
perturb_baseline -p lm-collate

# P1 — the terminator is left on. Harmless-looking, and it is: ordering does not
# change. It is here because the check that asserts it is the one documenting
# WHY stripping is safe, and a stale invariant is worse than no invariant.
run_perturbation P1 "Trailing NUL is not stripped from the key" \
  "keys_are_byte_comparable_and_carry_no_terminator" \
  "perl -0777 -i -pe 's/        if buf\.last\(\) == Some\(&0\) \{\n            buf\.pop\(\);\n        \}//' $LIB"

# P2 — the empty locale is accepted, so ICU quietly supplies its own default.
# This is the Finding 15 failure in miniature: ICU derives a default from the
# POSIX environment and the webview derives one from GLib's language list, so
# the store would order by one rule while the UI displayed another.
run_perturbation P2 "Empty locale falls through to ICU's default" \
  "an_empty_locale_is_refused_rather_than_meaning_the_icu_default" \
  "perl -0777 -i -pe 's/        if locale\.trim\(\)\.is_empty\(\) \{/        if false {/' $LIB"

# P3 — the locale argument is ignored and every collator is root. The single
# most plausible real bug in this file, and invisible to any check whose fixture
# does not contain something the tailoring reorders — which is why the tailoring
# test uses sv, da and tr rather than the en/pl/de rows that match root anyway.
run_perturbation P3 "Locale ignored — every collator is root" \
  "tailoring_is_actually_applied_and_not_silently_root" \
  "perl -0777 -i -pe 's/let c = std::ffi::CString::new\(locale\)/let c = std::ffi::CString::new(\"root\")/' $LIB"

# P4 — the key is built from case-folded text, which is what the DELETED ASCII
# fold used to do. It has to go red at the literal, because that literal is the
# only thing tying this crate to what the webview actually shows.
run_perturbation P4 "Key built from case-folded text" \
  "keys_order_exactly_as_the_webview_asserts" \
  "perl -0777 -i -pe 's/let utf16: Vec<u16> = text\.encode_utf16\(\)\.collect\(\);/let utf16: Vec<u16> = text.to_lowercase().encode_utf16().collect();/' $LIB"

# P5 — the runtime version is a constant. The stamp that will invalidate stored
# keys is only as good as this value, and a hard-coded one would make every
# future ICU upgrade look like no change at all.
run_perturbation P5 "Runtime ICU version reported as a constant" \
  "the_runtime_icu_is_the_one_this_build_was_linked_against" \
  "perl -0777 -i -pe 's/    format!\(\"\{\}\.\{\}\.\{\}\.\{\}\", v\[0\], v\[1\], v\[2\], v\[3\]\)/    String::from(\"0.0.0.0\")/' $LIB"

echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
[ "$fail" -eq 0 ]
