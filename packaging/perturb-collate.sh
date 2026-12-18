#!/usr/bin/env bash
# covers: apps/ui-next/src/lib/collate.ts crates/lm-collate packaging/test-matrix.sh
# ⚠ Declared rather than inferred: `harness-staleness.sh` reads `-p <crate>`
# and `CRATE=crates/<c>`, and this harness's subject is not named either way.
# Perturbation harness for collation — `apps/ui-next/src/lib/collate.ts` and the
# three self-test checks that guard it.
#
# WHY THIS EXISTS. The collation checks are the third generation of a check that
# has twice been green while the defect was live. Finding 12 asserted "the list
# reordered" and passed on the image whose order was wrong. Finding 14 asserted
# a case-folded order and passed while `Ł` sorted after `Zoe`. Both were
# perturbation-tested only by hand, and only after the fact. This automates it,
# and it has already earned the cost: the first matrix run of the rewrite went
# red on all nine images because the POSIX assertion was routed through a
# REQUESTED locale, and `Intl` silently drops `-u-` keys it does not recognise —
# so the guard under test was neutralised by canonicalisation before any of our
# code ran. The check could not have failed for the right reason.
#
# ⚠️ TWO of these rows are only red under a NON-DEFAULT `LANG`. C1 and C2 stay
# green on the pinned `en_US.UTF-8` matrix and go red under `C.UTF-8`, because
# what they break is the handling of a session locale the default pin never
# produces. A perturbation harness that ran only the default matrix would report
# them as uncaught — which is itself the finding that the locale dimension is
# real and that pinning one value is not the same as testing one thing.
#
# Run from the repo root, on the HOST (it drives docker itself):
#   bash packaging/perturb-collate.sh
#
# Two images, not nine: `archlinux:latest` is where every collation divergence
# has actually shown up and `ubuntu:24.04` is the control. Finding 14's manual
# perturbation used the same pair. A full run is ~6 minutes per row (65 s build
# + ~100 s per image), so nine images would buy repetition rather than coverage.
#
# Restores the source on exit, including on interrupt.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# ❗ ADDED 2026-08-28, and its ABSENCE was the live hole. Session 21 locked six
# harnesses and missed this one, which backs up `collate.ts`, perturbs it and
# builds the shared artefact — every hazard the lock exists for. Worse, it was
# the ONE driver whose nested `test-matrix` could actually be refused by another
# session's lock, and it read that refusal as "went red ✓".
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock perturb-collate
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

COL=apps/ui-next/src/lib/collate.ts
COL_BAK=$(mktemp)
cp "$COL" "$COL_BAK"
restore() { cp "$COL_BAK" "$COL"; }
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
trap 'restore; rm -f "$COL_BAK"' EXIT

TWO_IMAGES='ubuntu:24.04|apt
archlinux:latest|pacman'

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

# ⚠⚠ THE MATRIX REFUSING IS NOT THE PERTURBATION GOING RED. This harness used
# to read any non-zero exit as a catch, so a locked tree, a stale artefact or a
# missing AppImage scored a PASS for a perturbation nothing detected. See
# `lib/nested-matrix.sh`.
. "$(dirname "${BASH_SOURCE[0]}")/lib/nested-matrix.sh"

pass=0; fail=0

build() {
  # ⚠⚠ `LM_BUILD_WRAPPED=1` WITHOUT GOING THROUGH `packaging/build.sh`, and that
  # is correct rather than a dodge. The guard protects one invariant — the host
  # harness lock is held — and THIS SCRIPT ALREADY HOLDS IT: it is the harness.
  # Routing through the wrapper would have it try to take a lock it owns.
  # ❗ Added 2026-09-01 after the guard landed and refused all three perturbation
  # harnesses that build this way. They were missed in the caller audit because
  # the grep for callers was run with `head -20` and HANDOFF.md matches filled
  # it — the list was truncated and read as complete.
  docker run --rm --network host -v "$ROOT:/work" -v lm-mail-cargo:/root/.cargo-reg \
    -w /work -e CARGO_HOME=/root/.cargo-reg -e LM_BUILD_WRAPPED=1 \
    lm-mail/build-base:22.04 \
    bash packaging/build-appimage.sh >/dev/null 2>&1 || return 1
  docker run --rm -v "$ROOT:/work" -w /work lm-mail/build-base:22.04 \
    chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1
  chmod +x "$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage"
}

# Narrow a run while iterating on one row, e.g. ONLY=C4. Each row costs a build
# plus a two-image matrix, so re-running all five to re-check one is ~25 wasted
# minutes.
ONLY="${ONLY:-}"

# ⚠⚠ COLLECT FIRST, RUN AFTER. `perturbation` no longer runs a row; it records
# one. The rows below are unchanged and their explanations stay where they are,
# and the list they build is driven TWICE — once by the pre-flight, once for
# real — so there is no second list to go stale.
#
# ⚠ Unit separator, not `|`: these mutators are perl one-liners full of
# punctuation, and a delimiter that can appear in the data is a delimiter that
# will.
ROWS=()
perturbation() { ROWS+=("$1"$'\x1f'"$2"$'\x1f'"$3"$'\x1f'"$4"); }

# run_row <id> <lang> <desc> <mutator>
run_row() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" lang="$2" desc="$3" mutator="$4"
  if [ -n "$ONLY" ] && [ "$ONLY" != "$id" ]; then return; fi
  restore
  eval "$mutator"
  if cmp -s "$COL" "$COL_BAK"; then
    echo "| $id | \`$lang\` | $desc | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$COL"; return
  fi
  if ! build; then
    echo "| $id | \`$lang\` | $desc | **HARNESS BUG — perturbed source did not build** |"
    fail=$((fail+1)); integrity_empty_row "$COL"; return
  fi
  # ⚠⚠ `LM_MATRIX_STALE_OK=1` — SET EXPLICITLY, and it had NEVER been set by
  # anything until 2026-08-28. `test-matrix.sh` calls it "the explicit,
  # greppable way to say so rather than leaving it to a timing coincidence
  # nobody wrote down", and then the coincidence is what every driver relied on:
  # the perturbed build is newer than the last commit, so the guard happens not
  # to fire. This row DOES intend to test a deliberately perturbed build; saying
  # so is the difference between a guard that is satisfied and one that is
  # merely not provoked.
  nested_matrix MATRIX="$TWO_IMAGES" LM_MATRIX_LANG="$lang" LM_MATRIX_STALE_OK=1
  case "$NESTED_MATRIX_VERDICT" in
    green)   echo "| $id | \`$lang\` | $desc | **STILL GREEN ✗** |"; fail=$((fail+1)) ;;
    refused) echo "| $id | \`$lang\` | $desc | **HARNESS BUG — the matrix REFUSED (rc=$NESTED_MATRIX_RC), it did not go red: ${NESTED_MATRIX_WHY:-no reason captured}** (log: $NESTED_MATRIX_LOG) |"
             fail=$((fail+1)); integrity_empty_row "$COL" ;;
    *)       echo "| $id | \`$lang\` | $desc | went red ✓ |"; pass=$((pass+1)) ;;
  esac
}


# C1 — the POSIX guard is removed, so a session that resolves to
# `en-US-u-va-posix` is followed into codepoint-ish collation. This is the
# original Arch defect, restored. Only visible under a POSIX session locale.
perturbation C1 C.UTF-8 "POSIX environment is followed instead of refused" \
  "perl -0777 -i -pe 's/  return POSIX_VARIANT\.test\(environment\) \? FALLBACK_LOCALE : environment;/  return environment;/' $COL"

# C2 — the comparator stops consulting the resolved locale and takes the
# session default directly, which is what the code did before any of this. The
# policy function still passes its own unit assertions; only the live path
# breaks, and only where the session locale is bad.
perturbation C2 C.UTF-8 "compareText ignores the resolved locale" \
  "perl -0777 -i -pe 's/  return comparerFor\(collationLocale\(\)\)\(a, b\);/  return new Intl.Collator().compare(a, b);/' $COL"

# C3 — every locale silently collapses to root, which is precisely the failure
# mode "the tailorings are bundled" does NOT rule out: the data can be present
# and unreachable. Caught by the pl/sv/ja discriminators, which are chosen so
# root and the tailored locale disagree.
perturbation C3 en_US.UTF-8 "all tailorings fall back to root" \
  "perl -0777 -i -pe 's/  const collator = new Intl\.Collator\(locale\);/  const collator = new Intl.Collator(\"en\");/' $COL"

# C4 — the deleted approach, restored in miniature: case-fold, then compare
# codepoints. This is the shipped behaviour of the whole previous generation of
# this module, and the check has to reject it or the rewrite bought nothing.
#
# `void collator` is not decoration. Without it the perturbed source fails
# `noUnusedLocals` and never builds, which this harness reports as a HARNESS BUG
# rather than as a caught defect — correctly, because a mutation that does not
# compile has tested nothing. The first draft of this row did exactly that.
perturbation C4 en_US.UTF-8 "case-fold-then-codepoint (the deleted fold) returns" \
  "perl -0777 -i -pe 's/    const r = collator\.compare\(a, b\);/    void collator;\n    const A = a.toLowerCase(), B = b.toLowerCase();\n    const r = A < B ? -1 : A > B ? 1 : 0;/' $COL"

# C5 — the totality tiebreak is dropped. Case alone does not reach it (ICU
# separates case at the tertiary level), so this is only caught by the NFC/NFD
# pair, which the collator genuinely returns 0 for. If this row stays green the
# tiebreak is untested and two senders differing only in normalisation can swap
# places between renders.
perturbation C5 en_US.UTF-8 "totality tiebreak removed" \
  "perl -0777 -i -pe 's/    return a < b \? -1 : a > b \? 1 : 0;/    return 0;/' $COL"

# ── PRE-FLIGHT ───────────────────────────────────────────────────────────────
#
# ⚠⚠ EVERY MUTATION APPLIED AND CHECKED BEFORE THE FIRST BUILD. This file's own
# header says a full run is "~6 minutes per row (65 s build ...)" — so a
# mutation that silently stops matching costs six minutes to discover, and
# discovers it AFTER the build, with `HARNESS BUG — mutation did not apply`.
# ❗ These are perl substitutions against TypeScript that gets refactored; they
# stop matching for ordinary reasons, and that row has fired three sessions
# running across this estate.
echo "==> pre-flight: every mutation applies, before any build" >&2
pf_bad=0
for spec in "${ROWS[@]}"; do
  IFS=$'\x1f' read -r pf_id pf_lang pf_desc pf_mut <<<"$spec"
  if [ -n "$ONLY" ] && [ "$ONLY" != "$pf_id" ]; then continue; fi
  restore
  eval "$pf_mut"
  if cmp -s "$COL" "$COL_BAK"; then
    echo "    $pf_id  MUTATION DID NOT APPLY" >&2; pf_bad=1
  else
    echo "    $pf_id  applies" >&2
  fi
done
restore
if [ "$pf_bad" -ne 0 ]; then
  lm_refuse \
    "a perturbation no longer matches the source it targets." \
    "Nothing was built: the rows above say which. At ~6 minutes a row, finding" \
    "this after the build is the cost this pre-flight exists to remove."
fi

# ⚠ The table header prints AFTER the pre-flight, so a refusal cannot arrive
# under a heading that promises rows.
echo "| # | LANG | Perturbation | Result |"
echo "| --- | --- | --- | --- |"

for spec in "${ROWS[@]}"; do
  IFS=$'\x1f' read -r r_id r_lang r_desc r_mut <<<"$spec"
  run_row "$r_id" "$r_lang" "$r_desc" "$r_mut"
done

restore
echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
echo "NOTE: the AppImage in dist/ is now built from PERTURBED source — rebuild before trusting a matrix run."
[ "$fail" -eq 0 ]
