#!/usr/bin/env bash
# Which perturbation harnesses are STALE — i.e. cover a crate that has changed
# since the harness itself last showed any sign of having been run.
#
# ⚠⚠ WHY THIS EXISTS. HANDOFF's rule is *"a harness is stale when the CRATE IT
# COVERS has changed, not when time has passed"*, and until now that rule was
# applied by a human remembering. On 2026-08-21 the HANDOFF claimed the
# verification estate was "entirely current" while SIX harnesses were not —
# `perturb-mime` and `perturb-secrets` had been stale for two days and nobody
# noticed, and the other four were staled by the very commit that made the
# claim. A rule that is only ever checked by recollection is not a rule.
#
# ⚠⚠ THIS TOOL OVER-REPORTS, AND THAT IS DELIBERATE — BUT KNOW WHICH WAY.
# There is no record of when a harness RAN. The proxy is the newest commit
# touching either the harness script or a `docs/spike/<harness>-*.log`, which is
# a LOWER BOUND: a harness re-run that produced no log and needed no edit is
# invisible here and will be reported stale when it is not. False "stale" costs
# a container run; false "current" costs the thing the harness was guarding. The
# exact version needs harnesses to stamp their own runs — see HANDOFF.
#
# ❗ It also cannot see a harness whose covered crate it failed to detect. The
# detection reads `-p <crate>` and `CRATE=crates/<crate>` out of the script, so
# a harness that names its crate some other way reports "no crate detected"
# rather than silently reporting "current" — the failure is visible, not quiet.
#
# ⚠⚠ IT ALSO REPORTS WHERE EACH HARNESS MUST RUN, AND THAT IS NOT DECORATION.
# Some harnesses run INSIDE the pinned container; some must run on the HOST
# because they drive docker themselves. On 2026-08-21 `perturb-secrets` was run
# in the container by mistake: its inner `docker run` failed, and the harness
# reported that as **"perturbed probe did not compile"** — two rows scored as
# HARNESS BUG when both controls were fine. Re-run on the host, 5/5 red.
# ❗ That failure was loud. The same mistake can be QUIET: a harness whose rows
# depend on the environment can score a row GREEN in the wrong place, which
# reads as a control that fired when nothing was ever tested. The rule lived in
# prose in each header and nothing read it, which is why it is read here.
#
#   bash packaging/harness-staleness.sh          # table + non-zero if any stale
#   bash packaging/harness-staleness.sh --list   # bare names, for scripting
#   bash packaging/harness-staleness.sh --where  # name<TAB>host|container
#   bash packaging/harness-staleness.sh --deps   # name<TAB>scripts it sources
set -uo pipefail

# ⚠⚠ WITHOUT THIS, AN UNMATCHED GLOB EXPANDS TO ITS OWN LITERAL. `for h in
# packaging/perturb-*.sh` then loops ONCE over a file that does not exist, every
# `grep` fails quietly, and the run ends "✅ no harness covers a crate that has
# changed" with exit 0 — a green from a directory containing no harnesses at
# all. Measured, not feared: that is exactly what this script did before the
# line below was added, and it is the second false-green this file has produced
# in an hour.
shopt -s nullglob

cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 2
git rev-parse --git-dir >/dev/null 2>&1 || { echo "not a git repository" >&2; exit 2; }

list_only=0; where_only=0; deps_only=0
[ "${1:-}" = "--list" ]  && list_only=1
[ "${1:-}" = "--where" ] && where_only=1
# ⚠ `--deps` exists so the sourced-library set can be AUDITED rather than
# trusted. The last time an audit here was believed on sight, the grep behind it
# had matched the same three files on every row and the giveaway was that the
# output was too uniform. This one is expected to be lumpy — `sleep-live` and
# `tripwires` reach one script, the container harnesses reach three.
[ "${1:-}" = "--deps" ]  && deps_only=1

# Where a harness must run, read from its own header rather than assumed.
#
# ⚠ "on the HOST" wins over a `docker run` usage line, because a host-only
# harness's header usually SHOWS a `docker run` — it is the command the harness
# issues, not the way to invoke it. Classifying on "contains docker run" gets
# every host-only harness backwards, which is the first thing this got wrong.
where_to_run() {
  # ⚠⚠ ASK THE MECHANISM, NOT THE HEADER. This function used to decide by
  # scraping comments: `Run … on the HOST` or the phrase `drives docker itself`
  # meant host, and OTHERWISE A `Usage:` LINE MENTIONING ITS OWN NAME MEANT
  # CONTAINER. That fallback is a guess, and on 2026-09-07 it was wrong for
  # three tracked harnesses — `generated-fresh`, `reindex-live` and
  # `conn-limit-live` — every one of which drives `docker run` itself and so
  # must run on the host.
  #
  # ❗❗ MEASURED, not reasoned: running `generated-fresh` where this function
  # said to put it made `git rev-parse --git-dir` fail inside the container
  # (root reading a tree owned by uid 1000 is git's "dubious ownership"), so
  # `lm_harness_lock` refused with *"not in a git checkout"* — a refusal whose
  # wording points at the repo and not at the placement that caused it. This is
  # the 2026-08-21 `perturb-secrets` failure again, one level quieter.
  #
  # ⚠ The mechanism is unambiguous where the prose was not: 20 harnesses call
  # `lm_require_wrapper` and NONE of them runs docker; 11 run their own docker
  # and NONE calls `lm_require_wrapper`. There is no overlap to arbitrate, so
  # the two structural tests are asked first and the header comment is kept
  # only as a last resort for scripts that do neither.
  #
  # ⚠ `^[^#]*\bdocker run`, not `^[[:space:]]*docker run`: `keyring-matrix`
  # writes `got=$(docker run …)`, which an anchored pattern misses, while a
  # header COMMENT demonstrating a docker command — `keyring-matrix` has one of
  # those too — must not count. Excluding lines that start with `#` separates
  # them; matching mid-line does not.
  if grep -qE '^[[:space:]]*lm_require_wrapper' "$1"; then
    echo container
  elif grep -qE '^[^#]*\bdocker run' "$1"; then
    echo host
  elif grep -qE '^# *Run .*on the HOST|drives docker itself' "$1"; then
    echo host
  else
    echo unstated
  fi
}

# Newest commit timestamp touching any of the given paths. Empty -> 0.
newest() {
  local t
  t=$(git log -1 --format=%ct -- "$@" 2>/dev/null)
  echo "${t:-0}"
}
when() {
  [ "$1" = 0 ] && { echo "never"; return; }
  date -d "@$1" '+%m-%d %H:%M' 2>/dev/null || echo "$1"
}

# Every script a harness DEPENDS ON, transitively — the ones it SOURCES and the
# ones it DRIVES as a child process. Empty for a harness that does neither.
#
# ⚠⚠ WHY THIS EXISTS, AND IT IS THE SAME DEFECT AS THE ONE ABOVE, ONE LEVEL OUT.
# `02d1917` put the harness script on the covered side, because editing a
# harness is the edit most likely to need a re-run. But a harness is not one
# file. `lib/integrity.sh`, `lib/refusal.sh`, `lib/nested-matrix.sh`,
# `lib/in-container.sh` and `harness-lock.sh` are sourced INTO it and can change
# what it does, what it refuses, and whether it runs at all — with no signal
# here at all. Session 22 changed every one of them.
#
# ❗ Measured, not argued, at the moment this was written. `ceb0397` edited
# `lib/nested-matrix.sh` at 08-28 18:56. `perturb-collate` sources it and its
# newest committed log is 08-28 17:13 — evidence OLDER than the library whose
# behaviour it depends on — and this tool called it `current`. It is the only
# one of the three sharing that library that flips, because the other two were
# re-run at 19:03; "only one moved" is the point, not a disappointment. A fix
# that had turned the whole table red would have been indistinguishable from a
# fix that matched everything.
#
# ⚠⚠ TRANSITIVE ON PURPOSE, AND ONE LEVEL WOULD HAVE MISSED THE MOST-SHARED
# LIBRARY IN THE TREE. `lib/refusal.sh` is sourced by almost nothing DIRECTLY:
# it arrives through `lib/in-container.sh` (every container harness) and through
# `harness-lock.sh` (every host one). A one-level scan reports the file that
# defines what a refusal MEANS as depended on by two harnesses out of 24.
#
# ⚠ It over-reports in the same direction as everything else here: a `source`
# line inside a heredoc, or one on a branch that never runs, still counts. False
# "stale" costs a run; false "current" costs the thing the harness guards.
LM_PKG="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
sourced_scripts() {
  local queue="$1" seen="" out="" next cur dir ref pth
  while [ -n "$queue" ]; do
    next=""
    for cur in $queue; do
      case " $seen " in *" $cur "*) continue ;; esac
      seen="$seen $cur"
      [ -f "$cur" ] || continue
      dir=$(dirname "$cur")
      # ⚠ The regex reads the PATH SUFFIX, not the whole word, because every
      # call site spells the prefix differently: `$(dirname "${BASH_SOURCE[0]}")`,
      # `$here`, `$repo/packaging`. Matching the suffix resolves all three
      # against the sourcing file's own directory, which is what bash does.
      for ref in $(grep -hE '^[[:space:]]*(\.|source)[[:space:]]' "$cur" 2>/dev/null \
                   | grep -oE '(lib/)?[a-z0-9._-]+\.sh'); do
        pth="$dir/$ref"
        [ -f "$pth" ] || continue
        out="$out $pth"; next="$next $pth"
      done
      # ⚠⚠ AND THE HARNESSES IT DRIVES AS A CHILD, ADDED 2026-08-29. A harness
      # that RUNS another one depends on it exactly as much as one that sources
      # it: `perturb-sandbox` reads `test-matrix.sh`'s exit status as its own
      # verdict, so a change to the matrix changes what sandbox reports.
      #
      # ❗ It was a hand-maintained dependency and one of three maintainers
      # remembered. `perturb-collate` writes `packaging/test-matrix.sh` into its
      # own `# covers:` line; `perturb-sandbox`, `perturb-selftest-gate` and
      # `perturb-secrets` drive a child and declare nothing. That is the same
      # defect as the list of tracked harnesses this file already replaced with
      # a property — a list maintained by hand is a check that goes stale.
      #
      # ⚠ NON-COMMENT LINES ONLY. Every harness header contains a usage line
      # like `bash packaging/harness-run.sh perturb-x`, and `test-matrix.sh`
      # discusses `tripwires.sh` in prose. Scanning comments would invent a
      # dependency out of documentation — which is how an earlier audit here
      # produced rows that all looked the same and all looked authoritative.
      # ⚠⚠ QUOTED STRINGS ARE STRIPPED FIRST, AND THE FIRST VERSION OF THIS
      # WALK DID NOT DO IT. `lm_refuse` messages contain the literal text
      # "Rebuild:  bash packaging/build.sh" and
      # "    bash packaging/harness-run.sh ${me}" — advice printed to a human.
      # Scanning them made every container harness depend on `harness-run.sh`
      # and all three artefact consumers on `build.sh`: a dependency invented
      # out of an error message.
      # ❗ CAUGHT BECAUSE THE OUTPUT WENT UNIFORM. Twenty rows gained the same
      # two files at once, which is the same tell that exposed the bad audit
      # grep on 2026-08-28. Lumpiness is the health signal here.
      # ⚠⚠ `while read`, NOT `for ref in $(...)`. Two of the four patterns are
      # TWO TOKENS — `nested_harness keyring-matrix.sh` — and word splitting
      # tore them into `nested_harness` and `keyring-matrix.sh`, neither of
      # which resolves. The single-token `nested_matrix` still worked, so
      # test-matrix.sh appeared on every driver row and the output looked
      # correct while `perturb-secrets`' real dependency on `keyring-matrix.sh`
      # was silently absent.
      # ❗ The uniformity check did NOT catch this one — the rows looked fine.
      # It was caught by asking what a SPECIFIC known driver should depend on.
      while IFS= read -r ref; do
        [ -n "$ref" ] || continue
        case "$ref" in
          # ⚠ Resolved here rather than followed as text: `nested_matrix` is a
          # one-line wrapper for `nested_harness test-matrix.sh` and names no
          # file, so a purely textual walk sees no dependency at all.
          nested_matrix)        pth="$LM_PKG/test-matrix.sh" ;;
          nested_harness*)      pth="$LM_PKG/$(printf '%s' "$ref" | awk '{print $2}')" ;;
          harness-run.sh*)      pth="$LM_PKG/$(printf '%s' "$ref" | awk '{print $2}').sh" ;;
          packaging/*)          pth="${ref#packaging/}"; pth="$LM_PKG/$pth" ;;
          *) continue ;;
        esac
        [ -f "$pth" ] || continue
        # ⚠ Normalised to a repo-relative path so it compares and prints the
        # same as the sourced ones, and so `newest` can hand it to git.
        pth="packaging/${pth#"$LM_PKG/"}"
        [ "$pth" = "$cur" ] && continue
        out="$out $pth"; next="$next $pth"
      # ⚠⚠ A DISPATCHER'S OWN BODY IS NOT A CALL SITE, AND SCANNING IT LEAKED.
      # `lib/nested-matrix.sh` DEFINES `nested_matrix()` as a one-line wrapper
      # for `nested_harness test-matrix.sh "$@"`. That definition matched the
      # walk below, so every harness SOURCING the dispatcher inherited
      # `test-matrix.sh` — and through it `harness-lock.sh` and
      # `lib/provenance.sh`. Three of the four sourcers drive `test-matrix` for
      # real, so they were right by accident; `perturb-secrets` drives
      # `keyring-matrix.sh` and was the one wrong row.
      # ❗ OVER-attribution only, so the failure was a wasted re-run, never a
      # missed one. Recorded because "safe direction" is a reason to fix it
      # calmly, not a reason to leave it.
      # ❗❗ THE UNIFORMITY CHECK COULD NOT SEE THIS: four rows, three correct,
      # and the wrong one looked exactly like the right ones. It surfaced when
      # a control that SHOULD have moved did not — adding `harness-lock.sh` to
      # `perturb-secrets` changed its dependency set not at all, because the
      # leak had already put it there. The same lesson as the word-splitting
      # bug thirty lines up, met one layer further out.
      # ⚠ Keyed on the file DEFINING the dispatcher, not on its name: a
      # hand-written exclusion list is the kind of check this file elsewhere
      # says goes stale. Move the dispatcher and this follows it.
      done < <(grep -qE '^[[:space:]]*nested_harness\(\)' "$cur" || \
               grep -hE '^[^#]*(nested_harness|nested_matrix|bash packaging/|harness-run\.sh)' "$cur" 2>/dev/null \
               | sed 's/#.*//; s/"[^"]*"//g' \
               | grep -oE 'nested_matrix|nested_harness +[a-z0-9._-]+\.sh|packaging/(lib/)?[a-z0-9._-]+\.sh|harness-run\.sh +[a-z0-9._-]+')
    done
    queue="$next"
  done
  # shellcheck disable=SC2086
  printf '%s\n' $out | sed '/^$/d' | sort -u
}

stale=()
# ⚠ Separate from `stale` on purpose — see the three-verdict note below.
never=()
unknown=()
unstated=()
covered=()
rows=()
seen=0

# ⚠⚠ NOT ONLY `perturb-*`. `test-matrix.sh` is the nine-distribution
# verification authority and it goes stale exactly like a harness does — but it
# is not named `perturb-*`, so the first version of this tool could not see it.
# ❗ Found the day after: a commit changed `lm-app`, the matrix claim went stale,
# and this script reported the estate current. A tool that tracks "harnesses"
# rather than "checks that can go stale" leaves out the biggest one.
# ⚠⚠ SELF-REGISTERING, AND IT WAS A HARDCODED LIST UNTIL 2026-08-27. The list
# was `perturb-*.sh` plus `test-matrix.sh` — the second added the day after the
# matrix claim went stale and this script reported the estate current. It
# happened AGAIN, twice, and by then the pattern was the point rather than the
# instances:
#
#   * `sleep-live.sh` arrived on 2026-08-27 and was invisible from birth.
#   * `tripwires.sh` — the CAPABILITY AUTHORITY, the thing this tree trusts most
#     — had been invisible the entire time, despite declaring `# covers:`.
#
# ❗ A list of checks, maintained by hand, is itself a check that goes stale.
# So the rule is now a PROPERTY of the file rather than its name: anything under
# `packaging/` that declares what it covers is tracked. A harness opts in by
# saying `# covers:`, which is the same declaration it already had to write for
# the coverage half below.
# ⚠ `perturb-*` stays in by NAME as well, because most of them declare no
# `# covers:` line and are inferred from `cargo test -p <crate>` instead.
# ⚠ Some live/hardware harnesses declare no `# covers:` and are therefore NOT
# tracked — deliberately. Tracking something that cannot be run on demand
# reports a permanently stale estate, which is a red light nobody can clear and
# therefore a red light nobody reads.
#
# ⚠⚠ BUT THE CRITERION IS "CANNOT BE RUN ON DEMAND", NOT "DEPENDS ON DOVECOT",
# and this comment used to say the latter. MEASURED 2026-08-30: `sleep-live` is
# tracked and needs dovecot + keyring/dbus + X + logind; `reindex-live` is
# tracked and needs dovecot + X; `conn-limit-live` needed dovecot ALONE — a
# strict subset of both — and was excluded anyway, by a rule written about a
# dependency rather than about availability. Both of those heavier harnesses
# read `current`, so the predicted unclearable red light is not what a
# docker-Dovecot harness actually does here.
# ❗ The exclusion cost a real day of false green: the (c) work edited
# `conn-limit-live`'s own example driver and nothing watched it. It is tracked
# as of 2026-08-30.
# ⚠ What the criterion still correctly excludes: the keyring/X-display
# harnesses (`keyring-matrix.sh`, `relocate-live.sh`, `collate-locale-matrix`),
# which need a session bus and a display this estate cannot summon unattended.
#
# # ⚠⚠ THE EXCLUSION IS NOW A STATED POLICY. 2026-08-31, session 27.
#
# It was left as "an UNMADE DECISION rather than a stated policy" for three
# sessions, which meant every session re-derived it and two of them derived it
# wrong. So it is written down here, with the status of each claim, because the
# thing that keeps going wrong is not the rule but the confidence attached to it.
#
# **THE RULE.** Tracked = named `perturb-*.sh`, or declaring `# covers:`.
# Nothing else. A harness opts in by declaring what it covers.
#
# **WHAT OPTING IN OBLIGES.** Every commit touching the covered paths reddens
# the row until a FRESH LOG IS COMMITTED. So a tracked harness must be runnable
# on demand, unattended, on the verification machine — that and nothing else is
# the criterion.
#
# **THE CRITERION IS AVAILABILITY, AND IT MUST BE MEASURED, NEVER INFERRED FROM
# A DEPENDENCY.** This has now been got wrong in both directions:
#   · 2026-08-30 — `conn-limit-live` was excluded by a rule written about
#     *depending on Dovecot*, while two tracked harnesses needed Dovecot AND a
#     display AND logind and read `current`. The exclusion cost a day of false
#     green: the (c) work edited that harness's own example driver and nothing
#     watched it.
#   · 2026-08-31 — `rig-sidebar` was described in HANDOFF as one of "four
#     TRACKED harnesses" while having no `# covers:` line at all. It is not
#     tracked and never has been.
#
# **THE EXCLUDED SET, WITH THE STATUS OF EACH REASON.** Excluded-by-measurement
# means it was tried here and could not run unattended. Excluded-by-choice means
# it CAN run and the estate has simply not been widened. Unmeasured means what
# it says, and it is not a reason — it is the absence of one.
#
#   rig-sidebar             EXCLUDED BY CHOICE. Needs the :94 viewport, and that
#                           is not a bar: run unattended 2026-08-31 in 54 s,
#                           6 checks 0 wrong, alongside the owner's own app,
#                           selecting its window by pid+exe. Nothing about this
#                           harness prevents tracking it.
#   idle-live               UNMEASURED. Docker Dovecot only, like the tracked
#   imap-idle-live          `conn-limit-live` — so the OLD reason for excluding
#   imap-live               them is the one already measured false. Whether they
#   imap-tls-live           run unattended here has not been tried.
#   sync-live               ⚠ Five of these six take the harness lock as of
#   sync-condstore-live     2026-08-30 (`7b2df46`) — they were the unprotected
#                           mutators, and that half of the gap IS closed.
#   relocate-live           UNMEASURED. Docker, and runs no cargo.
#   sandbox-relocate        UNMEASURED. Docker.
#   keyring-matrix          EXCLUDED BY MEASUREMENT of a kind: needs a session
#   collate-locale-matrix   bus / locale set this estate does not stand up
#                           unattended. ⚠ Recorded as it was inherited; it has
#                           not been RE-measured since the criterion changed.
#
# **HOW TO CLOSE ANY ROW ABOVE, IN ONE COMMIT:** run it unattended; if it passes,
# add a `# covers:` line and commit the fresh log in the SAME commit, which is
# what makes the new row read `current` instead of reddening the estate on
# arrival.
# ⚠ Do not add `# covers:` to something you have not just run. A tracked harness
# with no runnable log is a permanent red light, and a red light nobody can clear
# is a red light nobody reads — which is the original reason for this paragraph
# and the one part of it that was never wrong.
mapfile -t TRACKED < <(
  { printf '%s\n' packaging/perturb-*.sh
    grep -l '^# covers:' packaging/*.sh 2>/dev/null
  } | sort -u
)
for h in "${TRACKED[@]}"; do
  n=$(basename "$h" .sh)
  run_where=$(where_to_run "$h")
  if [ "$where_only" = 1 ]; then
    printf '%s\t%s\n' "$n" "$run_where"
    seen=$((seen+1)); continue
  fi
  if [ "$deps_only" = 1 ]; then
    printf '%s\t%s\n' "$n" "$(sourced_scripts "$h" | tr '\n' ' ' | sed 's/ *$//')"
    seen=$((seen+1)); continue
  fi
  [ "$run_where" = unstated ] && unstated+=("$n")

  # What this harness covers.
  #
  # ⚠ An explicit `# covers: <path> <path>` line in the harness WINS. Inference
  # only sees `cargo test -p <crate>` and `CRATE=crates/<crate>`, which is blind
  # to a harness whose subject is a TypeScript file, a build script, or the
  # packaged AppDir — and a tool that quietly infers nothing for those would
  # report the most integration-heavy harnesses as the safest.
  mapfile -t paths < <(
    grep -m1 -oE '^# covers:.*' "$h" | sed 's/^# covers: *//' | tr ' ' '\n' | sed '/^$/d'
  )
  if [ ${#paths[@]} -eq 0 ]; then
    mapfile -t crates < <(
      { grep -oE '\-p [a-z][a-z0-9-]+' "$h" | sed 's/-p //'
        grep -oE 'CRATE=crates/[a-z][a-z0-9-]+' "$h" | sed 's|CRATE=crates/||'
      } | sort -u
    )
    paths=()
    for c in "${crates[@]}"; do [ -d "crates/$c" ] && paths+=("crates/$c"); done
  else
    crates=()
    kept=()
    for pth in "${paths[@]}"; do
      if [ -e "$pth" ]; then
        kept+=("$pth"); crates+=("$(basename "$pth")")
      else
        echo "⚠ $n declares 'covers: $pth' which does not exist" >&2
      fi
    done
    paths=("${kept[@]}")
  fi

  if [ ${#paths[@]} -eq 0 ]; then
    unknown+=("$n"); seen=$((seen+1))
    rows+=("$(printf '%-24s %-9s %-24s %-15s %-15s %s' "$n" "$run_where" "—" "—" "—" "no crate detected")")
    continue
  fi

  seen=$((seen+1))
  # ⚠ Every crate this harness covers, for the coverage half below. Recorded
  # here rather than re-derived, so "what is covered" and "what is stale" can
  # never disagree about the same declaration.
  for c in "${crates[@]}"; do covered+=("$c"); done
  # ⚠⚠ THE HARNESS SCRIPT IS ON THE COVERED SIDE, ADDED 2026-08-29, AND ITS
  # ABSENCE MADE THIS TOOL BLIND TO THE EDIT MOST LIKELY TO NEED A RE-RUN.
  # The note below records moving `$h` OUT of `ev`, because a harness script
  # counting as EVIDENCE it had run marked 16 of 24 harnesses fresh without
  # running any. That half was right. But it was never added to the other side,
  # so from 2026-08-27 to 2026-08-29 editing a harness produced NO signal at all.
  #
  # ❗ Measured, not argued. One commit changed seventeen harness scripts and
  # nothing else; the stale list did not move. `perturb-store` had a script
  # committed 08-28 18:26 and evidence from 08-26 14:01 — evidence two days
  # OLDER than the harness — and this tool called it `current`. Under the rule
  # below, 20 of 26 tracked harnesses were stale and invisible.
  #
  # ⚠ Added to `ct` rather than to `paths`, deliberately: `paths` also feeds the
  # coverage half, where a `.sh` file is not a crate and would report as an
  # uncovered one.
  # ⚠⚠ THE SOURCED LIBRARIES JOIN `$h` ON THE CHANGED SIDE, 2026-08-29.
  # Added to `ct` and NOT to `paths`, for the same reason `$h` is: `paths` also
  # feeds the coverage half below, where a `.sh` file is not a crate and would
  # be reported as an uncovered one.
  mapfile -t libs < <(sourced_scripts "$h")
  ct=$(newest "${paths[@]}" "$h" ${libs[@]+"${libs[@]}"})

  # ⚠⚠ EVIDENCE IS A COMMITTED LOG, AND ONLY A COMMITTED LOG. Changed
  # 2026-08-27; this line used to read `ev=("$h")` — THE HARNESS SCRIPT ITSELF
  # COUNTED AS EVIDENCE IT HAD RUN.
  #
  # ❗❗ THE MEASUREMENT THAT SETTLED IT. `10b1d99` — "the integrity check,
  # spread to all 21 harnesses" — touched 21 perturb scripts in one commit. It
  # marked EVERY ONE of them fresh without running any. On the morning of
  # 2026-08-27, **16 of 24 tracked harnesses were reported `current` solely
  # because of that edit**, and the estate printed ✅. Reproduce it on any
  # commit with:
  #
  #   for h in packaging/perturb-*.sh; do n=$(basename "$h" .sh)
  #     lt=$(git log -1 --format=%ct -- docs/spike/$n-*.log 2>/dev/null)
  #     st=$(git log -1 --format=%ct -- "$h")
  #     [ "${st:-0}" -gt "${lt:-0}" ] && echo "$n"; done
  #
  # ⚠ The edit most likely to need a re-run is an edit to the harness, so the
  # old rule was not merely loose — it was backwards exactly where it mattered.
  #
  # ⚠ An `# evidence: <glob>` line overrides the default `<name>-*.log`. The
  # matrix's logs are named `matrix-*`, not `test-matrix-*`, and renaming
  # committed evidence to satisfy a tool is the wrong way round.
  ev=()
  globs=$(grep -m1 -oE '^# evidence:.*' "$h" | sed 's/^# evidence: *//')
  [ -z "$globs" ] && globs="docs/spike/$n-*.log"
  for g in $globs; do
    for l in $g; do [ -e "$l" ] && ev+=("$l"); done
  done

  # ⚠⚠ THREE VERDICTS, NOT TWO, AND THE NEW ONE IS NOT A KIND OF STALE.
  # "ran once and the code moved" and "there is no record it has EVER run" are
  # different facts and call for different work — the first needs a re-run, the
  # second needs somebody to find out whether the harness works at all. Folding
  # them together is what let four harnesses (perturb-blob, -sanitize, -sortkey,
  # -thread) sit with ZERO committed logs while the table said `current`.
  # ⚠⚠ THE TEST IS `ht == 0`, NOT "no matching FILES", and the difference bit
  # within the hour this verdict was written. The glob above checks the disk
  # (`[ -e ]`) while `newest` reads git — so a log that exists but has never
  # been COMMITTED made `ev` non-empty, `ht` 0, and the row came out STALE when
  # what it meant was NEVER RUN. Red either way, and the wrong word.
  # ⚠ `ht == 0` is exactly "no committed evidence", which is the definition the
  # verdict is supposed to carry. An uncommitted run does not exist to this
  # tool — that is deliberate and is why logs get committed.
  ht=0
  [ ${#ev[@]} -gt 0 ] && ht=$(newest "${ev[@]}")
  if [ "${ht:-0}" -eq 0 ]; then
    verdict="NEVER RUN"; never+=("$n")
  elif [ "$ct" -gt "$ht" ]; then
    verdict=STALE; stale+=("$n")
  else
    verdict=current
  fi
  rows+=("$(printf '%-24s %-9s %-24s %-15s %-15s %s' \
      "$n" "$run_where" "$(IFS=,; echo "${crates[*]}" | cut -c1-23)" \
      "$(when "$ct")" "$([ "$ht" = 0 ] && echo "no log" || when "$ht")" "$verdict")")
done

# ⚠⚠ A VERDICT COMPUTED FROM ZERO HARNESSES IS NOT A PASS, AND THIS FILE HAS
# ALREADY MADE THAT MISTAKE ONCE. The first `--where` build fell through to the
# summary with an empty row list and printed "✅ no harness covers a crate that
# has changed" — a green over nothing examined, which is the same shape as the
# vacuous assertion that started this whole sweep. Refuse instead.
if [ "$seen" -eq 0 ]; then
  echo "REFUSING: examined 0 harnesses — packaging/perturb-*.sh matched nothing" >&2
  exit 2
fi

if [ "$where_only" = 1 ] || [ "$deps_only" = 1 ]; then exit 0; fi

if [ "$list_only" = 1 ]; then
  # ⚠ Both lists. A caller asking "what do I need to run?" needs the ones that
  # have never run at least as much as the ones that went stale.
  printf '%s\n' "${stale[@]}" "${never[@]}" | sed '/^$/d'
  [ $(( ${#stale[@]} + ${#never[@]} )) -eq 0 ] && exit 0 || exit 1
fi

printf '%-24s %-9s %-24s %-15s %-15s %s\n' harness run-in covers "crate changed" "harness/log" verdict
printf '%s\n' "${rows[@]}"
echo

if [ ${#unknown[@]} -gt 0 ]; then
  echo "⚠ no crate detected (this tool cannot judge these): ${unknown[*]}"
  echo "   Give each a '# covers: <path> ...' line — inference reads only"
  echo "   'cargo test -p <crate>' and 'CRATE=crates/<c>', so a harness whose"
  echo "   subject is a .ts file, a build script or the AppDir is invisible to it."
fi
if [ ${#unstated[@]} -gt 0 ]; then
  echo "⚠ run location unstated (say so in the header): ${unstated[*]}"
fi
# ⚠⚠ THE OTHER HALF OF THE QUESTION, AND THIS TOOL COULD NOT ASK IT UNTIL NOW.
#
# Everything above answers *"is anything STALE"*. It iterates HARNESSES, so a
# crate that NO harness covers never appears in the table at all — it is not
# reported as uncovered, it is simply absent. Adding a crate therefore lowered
# coverage while this tool went on printing a green tick.
#
# ❗ Found on 2026-08-26 by `lm-extract`, which was invisible here until
# `perturb-extract` was written. And the first run of THIS check immediately
# found a second one: **`lm-policy`** — the crate that owns the workspace's only
# HTTP client and enforces FR-10.7's `local-only` egress — had no perturbation
# harness and nothing had ever said so. Two mentions of it in other harnesses
# are prose in comments, which cover nothing.
#
# ⚠ An exemption must be ARGUED, not silent: add the crate to EXEMPT below with
# a reason. A bare skip list would recreate exactly the invisibility this fixes.
EXEMPT_lm_policy=""   # no exemption — see the STALE/UNCOVERED note in HANDOFF

uncovered=()
for d in crates/*/; do
  c=$(basename "$d")
  hit=0
  for k in "${covered[@]}"; do [ "$k" = "$c" ] && { hit=1; break; }; done
  if [ "$hit" = 0 ]; then
    var="EXEMPT_${c//-/_}"
    if [ -n "${!var:-}" ]; then
      echo "◦ $c has no harness — exempt: ${!var}"
    else
      uncovered+=("$c")
    fi
  fi
done

if [ ${#uncovered[@]} -gt 0 ]; then
  echo "❗ NO HARNESS COVERS (${#uncovered[@]}):"
  for c in "${uncovered[@]}"; do printf '     %s\n' "$c"; done
  echo "   A crate no harness covers cannot go stale, so it is silently exempt"
  echo "   from every check above. Write one, or add an argued EXEMPT_ line."
fi

# ⚠⚠ `never` IS IN THIS CONDITION, and leaving it out would have been the whole
# bug again one layer up: a tick printed while four harnesses had no committed
# evidence at all is exactly the green this change exists to stop.
if [ ${#stale[@]} -eq 0 ] && [ ${#uncovered[@]} -eq 0 ] && [ ${#never[@]} -eq 0 ]; then
  echo "✅ every harness has a COMMITTED LOG newer than the code it covers,"
  echo "   and every crate is covered by some harness."
  echo "   ⚠ 'Committed log', not 'recently edited script' — see the evidence"
  echo "      note in this file for the 16-of-24 measurement that changed it."
  exit 0
fi

# ⚠ A DISTINCT CODE, so a caller can tell the two apart. Stale means "re-run
# something"; uncovered means "write something". Conflating them would make the
# cheaper fix hide behind the expensive one.
if [ ${#stale[@]} -eq 0 ] && [ ${#never[@]} -eq 0 ]; then
  echo "   (nothing is stale; the failure above is coverage, not freshness.)"
  exit 3
fi
[ ${#stale[@]} -gt 0 ] && echo "❗ STALE (${#stale[@]}):"
for n in "${stale[@]}"; do
  # ⚠ Naming the place per harness, not once for all of them. The first draft
  # of this line said "run each in the pinned container" while three of the
  # nine were host-only — advice that reproduces the exact mistake this tool
  # exists to catch.
  printf '     %-24s run on the %s\n' "$n" "$(where_to_run "packaging/$n.sh")"
done
[ ${#stale[@]} -gt 0 ] && echo "   Run each in the RIGHT place before claiming the estate is current."

# ⚠⚠ REPORTED SEPARATELY AND LAST, because it is the worse finding and a reader
# who stops at the first list should not be the one who misses it. A STALE
# harness has been shown to work and needs re-running; a NEVER RUN harness has
# no committed evidence it has EVER produced a result, so the first run may find
# the harness itself is broken.
if [ ${#never[@]} -gt 0 ]; then
  echo
  echo "❗❗ NEVER RUN (${#never[@]}) — no committed log has ever matched this harness's"
  echo "   evidence glob. NOT a kind of STALE: nothing here has been shown to work."
  for n in "${never[@]}"; do
    printf '     %-24s run on the %s\n' "$n" "$(where_to_run "packaging/$n.sh")"
  done
  echo "   ⚠ A run that produces no COMMITTED log leaves this exactly as it is."
fi

# ⚠ Its own exit code. Folding NEVER RUN into 1 would hide the distinction this
# whole verdict exists to create — a caller that only branches on 0-vs-nonzero
# still behaves correctly, and one that cares can tell them apart.
#   0 clean · 1 stale · 2 refusal · 3 uncovered · 4 never run
if [ ${#never[@]} -gt 0 ]; then exit 4; fi
exit 1
