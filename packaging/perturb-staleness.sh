#!/usr/bin/env bash
# covers: packaging/harness-staleness.sh
#
# Run from the repo root, on the HOST: it builds a throwaway git repository in
# a temp directory and runs the real `harness-staleness.sh` against it.
#
# ❗❗ WHY THIS EXISTS, MEASURED 2026-09-07. `harness-staleness.sh` decides
# whether every OTHER check in this estate has run since the code it covers
# changed. Nothing checked it. Six harnesses mention it by name and all six
# mentions are comments explaining that it READS their `-p <crate>` line.
#
# ⚠ That gap was not theoretical. On 2026-09-07 `where_to_run()` was deciding
# host-vs-container by scraping header comments, and its fallback — a `Usage:`
# line naming the script means "container" — was wrong for three tracked
# harnesses that drive `docker run` themselves. It was found by OBEYING the
# tool: `generated-fresh` was run where it said, and refused with *"not in a
# git checkout"*, because inside the container git hits dubious ownership and
# the lock has nowhere to live. A refusal that blames the repository for a
# placement error. Nothing would have reported it otherwise.
#
# ⚠⚠ THE ESTATE'S RECURRING SHAPE, APPLIED TO THE THING THAT WATCHES FOR IT:
# source-vs-harness (02d1917), source-vs-libs (421f8bd), source-vs-artefact
# (4ba739f), driver-vs-driven (87d39fa), generated-vs-source (generated-fresh)
# — and then the drift-watcher itself, unwatched.
#
# ✅ THIS HARNESS CANNOT DAMAGE THE WORKING TREE, and it is the only
# perturbation harness here of which that is true. Every other one edits a real
# source file and restores it in an EXIT trap, which is why killing a sweep's
# process group rather than its driver can leave a perturbation committed. This
# one COPIES `harness-staleness.sh` into a temp repo and perturbs the copy. The
# real file is never written.
#
# Usage:  bash packaging/perturb-staleness.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
cd "$ROOT" || exit 2

. "$HERE/harness-lock.sh"
lm_harness_lock perturb-staleness
. "$HERE/lib/refusal.sh"

# ⚠ Overridable ONLY so that the baseline gate below can be shown to fire. A
# gate that has never refused is indistinguishable from a gate that cannot, and
# this estate has shipped exactly that once — a perturbation harness that could
# not see a broken baseline. Point this at a deliberately broken copy and the
# harness must REFUSE, not print six green rows.
SUBJECT="${LM_STALENESS_SUBJECT:-packaging/harness-staleness.sh}"
[ -f "$SUBJECT" ] || lm_refuse "$SUBJECT is missing; there is nothing to perturb."

FIX=$(mktemp -d "${TMPDIR:-/tmp}/lm-staleness-fixture.XXXXXX") || \
  lm_refuse "could not create a fixture directory."
cleanup() { [ -n "${FIX:-}" ] && rm -rf "$FIX"; }
trap cleanup EXIT

# ─────────────────────────────────────────────────────────────────────────────
# The fixture. Seven synthetic harnesses, each built to land on exactly one
# verdict, so that a perturbation which flips it is unambiguous.
# ⚠ Commit DATES are set explicitly. Staleness is `code newer than evidence`,
#   which is a comparison of COMMIT timestamps — not mtimes — so the fixture
#   has to control them rather than hope the filesystem cooperates.
# ─────────────────────────────────────────────────────────────────────────────
build_fixture() {
  mkdir -p "$FIX/packaging/lib" "$FIX/docs/spike" "$FIX/crates/lm-fixture/src"
  echo "// fixture" > "$FIX/crates/lm-fixture/src/lib.rs"
  echo '# fixture library' > "$FIX/packaging/lib/fixture-lib.sh"

  mk() {  # mk <name> <extra-line>
    { echo '#!/usr/bin/env bash'
      echo '# covers: crates/lm-fixture'
      [ -n "${2:-}" ] && echo "$2"
      echo 'true'
    } > "$FIX/packaging/$1.sh"
  }
  mk perturb-alpha
  mk perturb-beta
  mk perturb-gamma
  mk perturb-delta   '  docker run --rm hello-world'
  mk perturb-epsilon
  mk perturb-zeta    '# evidence: docs/spike/other-zeta-*.log'
  mk perturb-eta     '. "$(dirname "${BASH_SOURCE[0]}")/lib/fixture-lib.sh"'
  # alpha is the only CONTAINER row: it is the one that requires the wrapper.
  echo '  lm_require_wrapper' >> "$FIX/packaging/perturb-alpha.sh"

  ( cd "$FIX" || exit 1
    git init -q .
    git config user.email fixture@example.test
    git config user.name  Fixture
    stage() { GIT_AUTHOR_DATE="$1" GIT_COMMITTER_DATE="$1" git commit -q -m "$2"; }

    git add crates packaging
    stage "2020-01-01T00:00:00" "code"

    # Every log EXCEPT gamma's (which never exists) and epsilon's (which exists
    # on disk but is never committed — the distinction between STALE and
    # NEVER RUN that harness-staleness records as having bitten within an hour).
    for n in alpha beta delta eta; do echo ok > "docs/spike/perturb-$n-1.log"; done
    echo ok > "docs/spike/other-zeta-1.log"
    git add docs
    stage "2020-01-02T00:00:00" "logs"

    echo ok > "docs/spike/perturb-epsilon-1.log"   # deliberately never added

    # beta's SCRIPT moves after its log — the 02d1917 rule.
    echo '# touched' >> packaging/perturb-beta.sh
    git add packaging/perturb-beta.sh
    stage "2020-01-03T00:00:00" "beta script moves"

    # eta's LIBRARY moves after its log — the 421f8bd rule, transitively.
    echo '# touched' >> packaging/lib/fixture-lib.sh
    git add packaging/lib/fixture-lib.sh
    stage "2020-01-04T00:00:00" "eta library moves"
  ) >/dev/null 2>&1
}

# Run the (possibly perturbed) subject against the fixture.
run_fixture() { ( cd "$FIX" && bash packaging/harness-staleness.sh 2>&1 ); }

# The verdict word on a given row. Verdicts are the only place these words can
# appear in a row, so a grep is enough and is not sensitive to column widths.
verdict() { grep -E "^$2[[:space:]]" <<<"$1" | grep -oE 'NEVER RUN|no crate detected|STALE|current' | tail -1; }
# Where the tool SAYS a harness should run.
located() { grep -E "^$2[[:space:]]" <<<"$1" | awk '{print $2}'; }

# Perturb the fixture's COPY. Exact-match, and a miss is a HARNESS BUG rather
# than a green row — a perturbation that failed to apply proves nothing.
apply() {  # apply <old> <new>
  cp "$SUBJECT" "$FIX/packaging/harness-staleness.sh"
  python3 - "$FIX/packaging/harness-staleness.sh" "$1" "$2" <<'PY'
import sys
p, old, new = sys.argv[1], sys.argv[2], sys.argv[3]
t = open(p, encoding="utf-8").read()
if t.count(old) != 1:
    sys.stderr.write("perturbation matched %d times, need exactly 1\n" % t.count(old))
    sys.exit(3)
open(p, "w", encoding="utf-8").write(t.replace(old, new, 1))
PY
}

build_fixture
cp "$SUBJECT" "$FIX/packaging/harness-staleness.sh"
BASE_OUT=$(run_fixture)

# ─────────────────────────────────────────────────────────────────────────────
# ⚠⚠ THE BASELINE IS A GATE, NOT A ROW. If the unperturbed subject does not
# produce these seven verdicts, every perturbation below is measuring nothing
# and the honest answer is a refusal — not a table of green ticks.
# ─────────────────────────────────────────────────────────────────────────────
expect() {  # expect <name> <verdict>
  local got; got=$(verdict "$BASE_OUT" "$1")
  [ "$got" = "$2" ] || { echo "  baseline: $1 is '$got', expected '$2'" >&2; return 1; }
}
ok=1
expect perturb-alpha   current     || ok=0
expect perturb-beta    STALE       || ok=0
expect perturb-gamma   "NEVER RUN" || ok=0
expect perturb-delta   current     || ok=0
expect perturb-epsilon "NEVER RUN" || ok=0
expect perturb-zeta    current     || ok=0
expect perturb-eta     STALE       || ok=0
[ "$(located "$BASE_OUT" perturb-delta)" = host ]      || { echo "  baseline: delta not located on the host" >&2; ok=0; }
[ "$(located "$BASE_OUT" perturb-alpha)" = container ] || { echo "  baseline: alpha not located in the container" >&2; ok=0; }
if [ "$ok" != 1 ]; then
  echo "$BASE_OUT" | sed 's/^/    /' >&2
  lm_refuse "the fixture does not produce the baseline verdicts this harness asserts against."
fi

echo "| # | Perturbation of harness-staleness.sh | What it should break | Result |"
echo "| --- | --- | --- | --- |"
echo "| BASE | unperturbed | seven fixture rows land on their verdicts | correct ✓ |"

red=0; green=0; bug=0
row() {  # row <id> <what> <expect-broken> <name> <baseline-verdict> <old> <new>
  local id="$1" what="$2" breaks="$3" name="$4" was="$5" old="$6" new="$7" out now
  if ! apply "$old" "$new" 2>/dev/null; then
    echo "| $id | $what | $breaks | **HARNESS BUG — perturbation did not apply** |"
    bug=$((bug+1)); return
  fi
  out=$(run_fixture); now=$(verdict "$out" "$name")
  if [ "$now" != "$was" ]; then
    echo "| $id | $what | $breaks | went red ✓ ($name: $was → ${now:-no row}) |"
    red=$((red+1))
  else
    echo "| $id | $what | $breaks | **STILL GREEN — $name still reads $now** |"
    green=$((green+1))
  fi
}

row P1 'a harness counts as evidence it has run' \
      'NEVER RUN is unreachable' perturb-gamma 'NEVER RUN' \
      '  ev=()' '  ev=("$h")'

row P2 'the harness script drops out of the covered set' \
      'editing a harness stops reddening it' perturb-beta 'STALE' \
      'ct=$(newest "${paths[@]}" "$h" ${libs[@]+"${libs[@]}"})' \
      'ct=$(newest "${paths[@]}" ${libs[@]+"${libs[@]}"})'

row P3 'the sourced libraries drop out of the covered set' \
      'editing lib/ stops reddening its dependents' perturb-eta 'STALE' \
      'ct=$(newest "${paths[@]}" "$h" ${libs[@]+"${libs[@]}"})' \
      'ct=$(newest "${paths[@]}" "$h")'

row P4 'never-run is decided by files on disk, not committed evidence' \
      'an uncommitted log reads as STALE' perturb-epsilon 'NEVER RUN' \
      '  if [ "${ht:-0}" -eq 0 ]; then' '  if [ ${#ev[@]} -eq 0 ]; then'

row P5 'the "# evidence:" override is ignored' \
      'a harness whose logs are named differently reads NEVER RUN' perturb-zeta 'current' \
      "  globs=\$(grep -m1 -oE '^# evidence:.*' \"\$h\" | sed 's/^# evidence: *//')" \
      '  globs=""'

# ⚠ P6 asserts on the LOCATION column, not the verdict, so it needs its own
#   comparison rather than `row`.
if apply 'where_to_run() {' 'where_to_run() { echo container; return' 2>/dev/null; then
  out=$(run_fixture); loc=$(located "$out" perturb-delta)
  if [ "$loc" != host ]; then
    echo "| P6 | every harness is reported as a container harness | a docker-driving harness is sent into a container | went red ✓ (delta: host → ${loc:-no row}) |"
    red=$((red+1))
  else
    echo "| P6 | every harness is reported as a container harness | a docker-driving harness is sent into a container | **STILL GREEN — delta still reads host** |"
    green=$((green+1))
  fi
else
  echo "| P6 | every harness is reported as a container harness | — | **HARNESS BUG — perturbation did not apply** |"
  bug=$((bug+1))
fi

echo
echo "perturbations that correctly went red: $red; that stayed green: $green; harness bugs: $bug"
[ "$green" -eq 0 ] && [ "$bug" -eq 0 ] && [ "$red" -gt 0 ]
