#!/usr/bin/env bash
# Sourced, never executed. See `lm_harness_lock` below.
# ── harness concurrency lock ────────────────────────────────────────────────
# Sourced by every harness that MUTATES the tree or the artefact.
#
# ⚠⚠ WHY THIS EXISTS, MEASURED 2026-08-28. Two Claude sessions drove harnesses
# in this working tree at once. The consequences were not subtle and not
# theoretical:
#   · `perturb-sandbox` had crates/lm-app/src/main.rs BACKED UP AND PERTURBED
#     (S1: WebKitWebProcess -> WebKitWebProces) when the other session ran
#     `git add -A`. A live perturbation was committed to the branch.
#   · That session's `test-matrix` read a dist/ the OTHER session had built
#     minutes earlier, so its nine-image verdict described an artefact it did
#     not produce and could not name.
# ❗ Neither is visible in any harness's own output. Both sessions saw green.
#
# ⚠ The stale-artefact guards cannot catch this: they compare an mtime against
# a COMMIT, and a concurrent session's build is always newer than the code.
# The guard is not the protection; exclusion is.
#
# ⚠⚠ NESTING IS THE PART THAT NEEDS CARE. `perturb-sandbox` and
# `perturb-selftest-gate` DRIVE `test-matrix`, so a lock taken unconditionally
# by every harness deadlocks the estate against itself — a guard that breaks the
# thing it protects. The outermost holder exports its PID; a harness that sees a
# LIVE owner in the environment is a child and proceeds without acquiring.
# ⚠ `kill -0` on the exported PID, NOT a bare `[ -n "$LM_HARNESS_LOCK" ]`. A
# stale export left in an interactive shell would otherwise disable the guard
# permanently and silently — the exact failure class this file exists to remove.
#
# ⚠ A refusal here is read by a NESTED `test-matrix.sh` inside a perturbation
# harness, which scored any non-zero exit as "the perturbation was caught".
# `lm_refuse` keeps the estate's exit 2 and adds the marker that makes the
# refusal legible to `lib/nested-matrix.sh`. See `lib/refusal.sh`.
. "$(dirname "${BASH_SOURCE[0]}")/lib/refusal.sh"

# lm_lock_fd_holders <absolute-lock-path> — pids holding an fd on the lock file.
#
# ⚠ Answers "who is ACTUALLY holding this", which the pid in the lock file only
# approximates: that pid is whoever WROTE the file, and the fd outlives it.
# ⚠ Never calls `lm_refuse` — it runs inside a command substitution, and
# lib/refusal.sh states an `exit` from a subshell kills only the subshell.
#
# ⚠⚠ `$BASHPID` AS WELL AS `$$`, AND THE FIRST VERSION HAD ONLY `$$`. This runs
# inside `$(...)`, whose subshell INHERITED fd 9 from the very `exec 9>>` that
# is refusing — and `$$` stays the PARENT's pid in a subshell, so it excluded
# the wrong process. The refusal named two holders where `fuser` named one, the
# extra being the refusing harness accusing its own subshell.
# ❗ Caught by asking what ONE known orphan should produce, not by the output
# looking wrong — it looked entirely plausible.
lm_lock_fd_holders() {
  local lf_abs="$1" fd tgt pid out=""
  for fd in /proc/[0-9]*/fd/*; do
    tgt=$(readlink "$fd" 2>/dev/null) || continue
    [ "$tgt" = "$lf_abs" ] || continue
    pid=${fd#/proc/}; pid=${pid%%/*}
    [ "$pid" = "$$" ] || [ "$pid" = "$BASHPID" ] && continue
    case " $out " in *" $pid "*) continue ;; esac
    out="$out $pid"
  done
  printf '%s' "${out# }"
}

lm_harness_lock() {
  local me="${1:-harness}"
  # ❗❗ THE ESCAPE HATCH THE REFUSAL HAS ALWAYS NAMED, IMPLEMENTED 2026-08-28.
  # From the day the refusal was written it ended with *"or set
  # LM_HARNESS_LOCK_SKIP=1 if you know it is dead"* — and that variable appeared
  # exactly ONCE in the whole tree: in that sentence. The one piece of advice
  # the guard gives at the moment it blocks you did nothing at all. Found by
  # trying to use it.
  #
  # ⚠ It exports `LM_HARNESS_LOCK=$$` on the way past, so this process's OWN
  # children nest under it as they would under a real holder. Skipping and then
  # having row 1's nested matrix refuse would be an override that overrides
  # nothing — which is the shape of the bug being fixed, not a fix.
  #
  # ⚠⚠ LOUD, EVERY TIME, AND ON stderr. A silent override is worse than no
  # override: `harness-lock.sh` already documents that a stale `LM_HARNESS_LOCK`
  # export would disable the guard "permanently and silently", and a `SKIP` left
  # in a shell is the same hazard with a friendlier name.
  # ⚠⚠ "A REFUSAL MEANS A LIVE HOLDER" — THIS FILE SAID THAT AND IT WAS WRONG.
  # MEASURED 2026-08-29. `flock` is released when the last fd on the open file
  # description closes, NOT when the process that opened it dies. `exec 9>>`
  # leaks fd 9 into every child, so a `docker`/`cargo`/`sleep` descendant that
  # outlives the harness keeps the lock held while the pid in the file is a
  # corpse — observed against this very lock file, `fuser` naming the orphan.
  # ❗ NOT FIXABLE BY CLOSE-ON-EXEC, and that was tested rather than assumed:
  # bash 5.3.9 sets O_CLOEXEC on NEITHER `exec 9>` NOR `exec {var}>` (fdinfo
  # flags 0102001 for both). `flock(1)` inherits for the same reason — it must
  # keep the fd open across the exec. Inheritance is intrinsic here.
  # ✅ So the refusal below DIAGNOSES instead of preventing: it asks whether the
  # recorded holder is alive and, when it is not, names the orphan holding the
  # fd. The override still means "proceed anyway" in both cases.
  if [ "${LM_HARNESS_LOCK_SKIP:-0}" = 1 ]; then
    echo "  ⚠ LM_HARNESS_LOCK_SKIP=1 — proceeding WITHOUT the harness lock for $me." >&2
    echo "    A refusal means the lock is HELD — by a live harness, or by an" >&2
    echo "    ORPHANED child that inherited its fd after the harness died." >&2
    echo "    Either way this is 'run anyway' in a tree something else may still" >&2
    echo "    be mutating, which on 2026-08-28 put a live perturbation in a commit." >&2
    export LM_HARNESS_LOCK=$$
    return 0
  fi
  if [ -n "${LM_HARNESS_LOCK:-}" ] && kill -0 "$LM_HARNESS_LOCK" 2>/dev/null; then
    echo "  (nested under harness PID $LM_HARNESS_LOCK — not re-acquiring)" >&2
    return 0
  fi
  # ⚠⚠ IN `.git/`, AND THE FIRST DRAFT HAD THIS WRONG IN A WAY THAT WOULD HAVE
  # DEFEATED THE WHOLE POINT. It used `${TMPDIR:-/tmp}` — and Claude Code gives
  # each session its OWN scratchpad TMPDIR, so two sessions would have taken two
  # DIFFERENT locks, each succeeding, each reporting itself the holder, while the
  # collision proceeded exactly as before. A per-session guard against a
  # cross-session hazard.
  # ⚠ `.git/` is right for three reasons rather than convenience: it is the same
  # path for every session working THIS checkout, it differs between checkouts
  # (so two unrelated trees do not block each other), and git never tracks its
  # own directory, so nothing can commit it.
  local gitdir; gitdir=$(git rev-parse --git-dir 2>/dev/null) || {
    lm_refuse "not in a git checkout; the harness lock has nowhere to live"; }
  local lf="$gitdir/lm-mail-harness.lock"
  # ⚠⚠ `>>`, NOT `>`. A plain `exec 9>` TRUNCATES THE FILE ON OPEN — before
  # `flock -n` is even attempted — so a refusing process would wipe the holder's
  # PID and then read an empty file. The refusal printed "(pid unknown)" and the
  # one thing that makes it actionable was destroyed by the act of reading it.
  # ❗ Found by the control, not by reasoning: the lock refused correctly on the
  # first try and still had this wrong.
  exec 9>>"$lf" || { lm_refuse "cannot open $lf"; }
  if ! flock -n 9; then
    local owner; owner=$(cat "$lf" 2>/dev/null)
    # ⚠ The LIVE branch is left BYTE-IDENTICAL on purpose. A diagnostic that
    # fires in both states would be indistinguishable from one that fires
    # always — the control has to be able to show it staying quiet.
    if [ -n "$owner" ] && kill -0 "$owner" 2>/dev/null; then
      lm_refuse "another harness holds $lf (pid $owner)." \
        "Two harnesses in one tree mutate each other's source and artefact;" \
        "2026-08-28 that put a live perturbation into a commit." \
        "Wait for it. LM_HARNESS_LOCK_SKIP=1 overrides — it now does something," \
        "but it means 'run both anyway', not 'clean up a stale lock'."
    fi
    local lf_abs; lf_abs="$(cd "$(dirname "$lf")" 2>/dev/null && pwd)/$(basename "$lf")"
    local holders; holders=$(lm_lock_fd_holders "$lf_abs")
    lm_refuse "$lf is locked, but its recorded holder (pid ${owner:-unknown}) is NOT running." \
      "The lock is held by an ORPHANED descendant that inherited the fd:" \
      "  ${holders:-<none found — try: fuser -v $lf>}" \
      "❗ This is NOT a stale lock to wave through. That process inherited the fd" \
      "   from a harness, so it may still be building or mutating this tree —" \
      "   which is the state the lock exists to exclude." \
      "Identify it first:  ps -o pid,etime,args -p ${holders:-PID}" \
      "LM_HARNESS_LOCK_SKIP=1 still overrides, and still means 'run anyway'."
  fi
  # ⚠ Truncate-then-write only AFTER the lock is ours. Writing through fd 9
  # (opened for append) would accumulate a PID per run.
  printf '%s\n' "$$" > "$lf"
  export LM_HARNESS_LOCK=$$
  echo "  (harness lock held by $$ for $me)" >&2
}
