#!/usr/bin/env bash
# Does the artefact in dist/ correspond to the SOURCE IT IS ABOUT TO BE TESTED
# AGAINST? Sourced, not run.
#
# # ❗❗ WHY THIS EXISTS — a green that was wrong on 2026-08-29
#
# `tripwires.sh`, `sleep-live.sh` and `test-matrix.sh` already refuse on a stale
# artefact. Their rule is a RECENCY rule:
#
#     built BEFORE the newest commit touching crates/ or apps/  ->  refuse
#
# On 2026-08-29 `perturb-collate` perturbed `crates/`, rebuilt the AppImage from
# the perturbed tree at 08:46, and restored `crates/` when it finished. The
# artefact left in `dist/` was therefore NEWER than every commit — so all three
# guards passed — and was built from source that no longer existed anywhere.
# `harness-staleness.sh` reported all three `current`. Their evidence was
# current, green, and about a binary nobody would recognise.
#
# ⚠⚠ THE GUARD WAS ONE-SIDED, NOT ABSENT. Recency catches "the artefact is
# behind the source". It cannot catch "the artefact is ahead of the source, and
# from a different source". Only one of those two directions was ever checked,
# and the harnesses read as though both were.
#
# ⚠ `perturb-collate`'s log DOES say "dist/ now holds a build from PERTURBED
# source — rebuild before trusting a matrix run", and it is the only one of the
# nineteen logs that says so. The warning was honest and correct. It was printed
# into a file that nothing reads, which is the same as not having it: the whole
# argument of `tripwires.sh` is that a number nobody asserts on is not a check.
#
# # WHAT IS COMPARED
#
# A content fingerprint of the source inputs, stamped into `dist/.provenance` at
# build time and recomputed by each consumer. Equal means the artefact was built
# from exactly these bytes.
#
# ⚠⚠ CONTENT, NOT GIT, AND THAT IS MEASURED RATHER THAN PREFERRED. `git` inside
# the pinned build container fails outright:
#
#     fatal: detected dubious ownership in repository at '/work'
#
# so a git-based stamp would degrade to empty exactly where every build happens.
# The fingerprint costs 113 ms on this tree.
#
# ⚠ It also answers the right question. A git-diff stamp says "the tree was
# dirty"; this says "the tree WAS THESE BYTES". A perturbation harness restores
# the file afterwards, so the tree is CLEAN when the consumer runs and a
# dirty-flag stamp would have to reason about a tree that no longer exists.
#
# ⚠ LC_ALL=C on the sort, deliberately. The stamp is written inside the
# container and checked on the host; a locale-dependent sort order would make
# the two disagree about a tree neither of them changed.
#
# # THE ESCAPE HATCH
#
# `LM_MATRIX_STALE_OK=1` — already set explicitly by the three harnesses that
# build a perturbed artefact ON PURPOSE and then test it (`perturb-collate`,
# `perturb-sandbox`, `perturb-selftest-gate`). Honoured here under its existing
# name so those harnesses need no edit, because the condition it describes —
# "I meant to test a perturbed build" — is exactly this condition.
# `LM_ARTEFACT_STALE_OK=1` is the same hatch for consumers that are not the
# matrix.

# ⚠ Sourced here rather than assumed from the caller: `build-appimage.sh` runs
# inside the container and sources neither `harness-lock.sh` nor `refusal.sh`,
# so a consumer-shaped assumption would break the one caller that stamps.
# shellcheck source=packaging/lib/refusal.sh
. "$(dirname "${BASH_SOURCE[0]}")/refusal.sh"

# ⚠⚠ `lm_require_artefact_provenance` CALLS `lm_refuse`, WHICH EXITS 2. Do not
# call it from a subshell or a command substitution — the exit would kill only
# the subshell and the harness would carry on to print a summary that is not a
# summary. Same rule `integrity_empty_row` states.

# The source inputs an AppImage is built from.
#
# ⚠ `packaging/build-appimage.sh` is IN the fingerprint: it decides what goes
# into the AppDir, so a change to it produces a different artefact from
# identical crates.
lm_source_fingerprint() {
  local root="${1:-.}"
  ( cd "$root" 2>/dev/null || return 1
    LC_ALL=C find crates apps packaging/build-appimage.sh -type f \
         \( -name '*.rs' -o -name '*.ts' -o -name '*.tsx' -o -name '*.toml' \
            -o -name '*.css' -o -name '*.html' -o -name '*.json' \
            -o -name 'build-appimage.sh' \) \
         -not -path '*/node_modules/*' -not -path '*/target/*' -not -path '*/dist/*' -not -path 'crates/lm-app/gen/schemas/*' -print0 2>/dev/null \
      | LC_ALL=C sort -z | xargs -0 sha256sum 2>/dev/null | sha256sum | cut -d' ' -f1 )
}

# Called by build-appimage.sh once the artefact exists.
lm_stamp_artefact() {
  local root="${1:?root}" fp
  fp=$(lm_source_fingerprint "$root")
  # ⚠ A stamp that fails silently would leave every later run unverifiable while
  # looking identical to a verified one. Refuse the BUILD instead.
  [ -n "$fp" ] || { echo "REFUSING: could not fingerprint the source tree to stamp dist/.provenance" >&2; return 1; }
  printf 'fingerprint %s\n' "$fp" > "$root/dist/.provenance" || return 1
}

# Called by every harness whose subject is the built artefact.
#
# ⚠ An UNSTAMPED dist/ refuses rather than passes. A build predating this file
# cannot be distinguished from a perturbed one, and "cannot tell" must not read
# as "fine" — that is the defect this whole file is about.
lm_require_artefact_provenance() {
  local root="${1:?root}" who="${2:-this harness}" stamped now
  if [ "${LM_MATRIX_STALE_OK:-0}" = 1 ] || [ "${LM_ARTEFACT_STALE_OK:-0}" = 1 ]; then
    return 0
  fi
  if [ ! -f "$root/dist/.provenance" ]; then
    lm_refuse "$who: dist/ carries no .provenance stamp." \
      "It cannot be told apart from a build made from perturbed source." \
      "Rebuild:  bash packaging/build.sh" \
      "(A harness that means to test a perturbed build sets LM_MATRIX_STALE_OK=1.)"
    return 2
  fi
  stamped=$(sed -n 's/^fingerprint //p' "$root/dist/.provenance" | head -1)
  now=$(lm_source_fingerprint "$root")
  if [ -z "$now" ]; then
    lm_refuse "$who: could not fingerprint the source tree to check dist/." \
      "Refusing rather than guessing."
    return 2
  fi
  if [ "$stamped" != "$now" ]; then
    lm_refuse "$who: dist/ was built from DIFFERENT source than the tree it is about to be tested against." \
      "  stamped at build time: ${stamped:-<empty>}" \
      "  this working tree:     ${now}" \
      "This is what a perturbation harness leaves behind when it restores crates/:" \
      "the artefact is NEWER than every commit, so the recency guard passes." \
      "Rebuild:  bash packaging/build.sh" \
      "(A harness that means to test a perturbed build sets LM_MATRIX_STALE_OK=1.)"
    return 2
  fi
  return 0
}
