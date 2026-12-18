#!/usr/bin/env bash
# covers: crates/lm-app apps/ui-next/src/lib/host.ts
# ⚠ Declared rather than inferred: `harness-staleness.sh` reads `-p <crate>`
# and `CRATE=crates/<c>`, and this harness's subject is not named either way.
# ⚠⚠ `host.ts` ADDED 2026-08-26, AND ITS ABSENCE WAS A HOLE IN THE STALENESS
# NET. THE GATE HAS TWO HALVES — G1 perturbs the FRONTEND gate in
# `apps/ui-next/src/lib/host.ts`, G2 the Rust one — and this line declared only
# the Rust half. A commit touching `host.ts` alone would have left this harness
# reading "current" while half of what it guards had moved, and the stuck-OPEN
# direction (the suite running when nobody asked) is exactly the failure only
# G3 catches. Same class as the filename glob that hid `test-matrix` from this
# tool, one layer in: the declaration existed and was INCOMPLETE, which reads
# identically to correct.
# Perturbation harness for the self-test GATE — the thing that decides whether
# the suite runs at all.
#
# WHY THIS EXISTS. Until 2026-08-13 the suite ran on every mount, so an ordinary
# launch drove the live window through 73 checks: ✅ measured, 13 whole-window
# palette repaints in 1.58 s, including single-frame flashes of the light
# palette (#ECECEC) between dark frames. The app ran its acceptance suite in
# front of the user. It is now gated on being asked — `--selftest` for the
# binary, `?selftest=1` for a browser.
#
# ⚠⚠ THE GATE HAS TWO FAILURE DIRECTIONS AND THE MATRIX ONLY CATCHES ONE.
#
#   stuck CLOSED — the suite never runs. `test-matrix.sh` catches this for free:
#     nothing calls reportSelfTest, the Rust watchdog fires at 45 s, the binary
#     exits 2, and the harness reports it as the app never having started.
#
#   stuck OPEN — the suite runs when nobody asked, i.e. the defect we just
#     removed comes back. ⚠ THE MATRIX IS BLIND TO THIS, because the matrix
#     always passes --selftest, so a gate wired to `true` looks perfect on all
#     nine images. Catching it needs a launch WITHOUT the flag, asserting that
#     no verdict is printed. That is row G3, and it is the whole reason this
#     file is not just three more matrix rows.
#
# Run from the repo root, on the HOST (it drives docker itself):
#   bash packaging/perturb-selftest-gate.sh
#   ONLY=G3 bash packaging/perturb-selftest-gate.sh     # one row
#
# Restores both source files on exit, including on interrupt.
set -uo pipefail


# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# Two Claude sessions drove this tree at once on 2026-08-28 and put a live
# perturbation into a commit. A nested call (perturb-* driving test-matrix)
# inherits the lock and proceeds; an unrelated second runner is refused.
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock perturb-selftest-gate
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

HOST_TS=apps/ui-next/src/lib/host.ts
APP_RS=crates/lm-app/src/main.rs
HOST_BAK=$(mktemp); APP_BAK=$(mktemp)
cp "$HOST_TS" "$HOST_BAK"; cp "$APP_RS" "$APP_BAK"
restore() { cp "$HOST_BAK" "$HOST_TS"; cp "$APP_BAK" "$APP_RS"; }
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
trap 'restore; rm -f "$HOST_BAK" "$APP_BAK"' EXIT

ONLY="${ONLY:-}"
TWO_IMAGES='ubuntu:24.04|apt
archlinux:latest|pacman'

# Kept identical to test-matrix.sh's apt list. Drift shows up as "the app never
# started", which reads like the very failure G1 and G2 are meant to produce —
# so a stale list here would make this harness lie in the most confusing way.
PKGS='xvfb xauth dbus-x11 ca-certificates
      libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3
      libgl1-mesa-dri libegl-mesa0 libwayland-client0 libwayland-server0
      libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0
      libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3
      libxi6 libxinerama1 libxrandr2 libxrender1'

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

# ⚠ LITERAL string replacement, deliberately NOT perl regex. The first version of
# this file passed perl one-liners through a shell string, and the escaping —
# backslashes surviving two levels of quoting, `$^` and `\b` inside a regex —
# silently produced a no-op: the file was never modified, the build succeeded,
# and the row scored the unperturbed binary. `cmp` caught it, which is why every
# row checks that its mutation applied before believing the result.
#
# Anchors are exact source lines. If one stops matching, this aborts loudly
# rather than testing nothing.
py_replace() {  # py_replace <file> <old> <new>
  python3 - "$1" "$2" "$3" <<'PY'
import sys
path, old, new = sys.argv[1], sys.argv[2], sys.argv[3]
s = open(path, encoding="utf-8").read()
if old not in s:
    sys.exit(f"ANCHOR NOT FOUND in {path}: {old!r}")
open(path, "w", encoding="utf-8").write(s.replace(old, new, 1))
PY
}

QS_REAL='  if (/[?&]selftest=1\b/.test(location.search)) return true;'
# ⚠ `/(?!)/`, NOT `/$^/`. The obvious spelling of "never matches" is wrong in the
# one case that matters: in `/$^/` position 0 is simultaneously the end and the
# start, so it MATCHES THE EMPTY STRING — and the matrix's main window has
# `location.search === ""`, because it is loaded from tauri.conf.json with no
# query. The mutation therefore forced the gate OPEN instead of closed, the suite
# ran, and the row reported STILL GREEN. A negative lookahead of nothing can
# never match anything.
QS_NEVER='  if (/(?!)/.test(location.search)) return true;'
QS_ALWAYS='  if (/(?:)/.test(location.search)) return true;'
INV_REAL='    return (await invoke("selftest_requested")) === true;'
INV_NEVER='    return (await invoke("selftest_requested")) === "nope";'
RS_REAL='    *SELFTEST.get().unwrap_or(&false)'
RS_FALSE='    false'

# Both answer paths closed. Closing only one proves nothing: the first draft
# disabled the query string and left `invoke` intact, so under the matrix — which
# passes --selftest — the Rust command still said yes and the suite still ran.
# That row reported STILL GREEN, and it was RIGHT to: the mutation broke nothing
# the matrix could see. A perturbation that does not perturb is the exact failure
# this file exists to prevent, and it appeared inside the file on its first run.
#
# ⚠ Spelled as never/always-matching REGEXES rather than an early `return`,
# because an early return strips the `if (!invoke)` narrowing and the build dies
# on TS2722 — reported as HARNESS BUG rather than as a caught defect, correctly,
# since a mutation that does not compile has tested nothing. These keep the
# control flow, and therefore the type narrowing, exactly as shipped.
mutate_G1() { py_replace "$HOST_TS" "$QS_REAL" "$QS_NEVER"; py_replace "$HOST_TS" "$INV_REAL" "$INV_NEVER"; }
mutate_G2() { py_replace "$APP_RS" "$RS_REAL" "$RS_FALSE"; }
mutate_G3() { py_replace "$HOST_TS" "$QS_REAL" "$QS_ALWAYS"; }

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

# Launches the AppImage with NO --selftest and echoes any self-test verdict it
# printed. Silence is the correct answer. The app does not exit on its own
# without the flag, so `timeout` kills it and a non-zero exit here is expected —
# only stdout is evidence.
plain_launch_verdict() {
  docker run --rm --network host -e APPIMAGE_EXTRACT_AND_RUN=1 \
    -v "$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage:/opt/app.AppImage:ro" ubuntu:24.04 bash -c "
      apt-get update -qq >/dev/null 2>&1
      apt-get install -y -qq --no-install-recommends $(echo $PKGS) >/dev/null 2>&1
      cd /tmp
      timeout 30 xvfb-run -a --server-args='-screen 0 1400x900x24' \
        dbus-run-session -- /opt/app.AppImage 2>/dev/null
    " 2>/dev/null | grep -o '"checks"' | head -1
}

# matrix_row <id> <desc> <mutator> — the gate stuck CLOSED. test-matrix.sh must fail.
matrix_row() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" mutator="$3"
  [ -n "$ONLY" ] && [ "$ONLY" != "$id" ] && return
  restore; "$mutator" || { echo "| $id | — | $desc | **HARNESS BUG — mutator failed** |"; fail=$((fail+1)); integrity_empty_row "$HOST_TS"; return; }
  if cmp -s "$HOST_TS" "$HOST_BAK" && cmp -s "$APP_RS" "$APP_BAK"; then
    echo "| $id | test-matrix | $desc | **HARNESS BUG — mutation did not apply** |"; fail=$((fail+1)); integrity_empty_row "$HOST_TS"; return
  fi
  if ! build; then
    echo "| $id | test-matrix | $desc | **HARNESS BUG — did not build** |"; fail=$((fail+1)); integrity_empty_row "$HOST_TS"; return
  fi
  # ⚠⚠ `LM_MATRIX_STALE_OK=1` — SET EXPLICITLY, and it had NEVER been set by
  # anything until 2026-08-28. `test-matrix.sh` calls it "the explicit,
  # greppable way to say so rather than leaving it to a timing coincidence
  # nobody wrote down", and then the coincidence is what every driver relied on:
  # the perturbed build is newer than the last commit, so the guard happens not
  # to fire. This row DOES intend to test a deliberately perturbed build; saying
  # so is the difference between a guard that is satisfied and one that is
  # merely not provoked.
  nested_matrix MATRIX="$TWO_IMAGES" LM_MATRIX_STALE_OK=1
  case "$NESTED_MATRIX_VERDICT" in
    green)   echo "| $id | test-matrix | $desc | **STILL GREEN ✗** |"; fail=$((fail+1)) ;;
    refused) echo "| $id | test-matrix | $desc | **HARNESS BUG — the matrix REFUSED (rc=$NESTED_MATRIX_RC), it did not go red: ${NESTED_MATRIX_WHY:-no reason captured}** (log: $NESTED_MATRIX_LOG) |"
             fail=$((fail+1)); integrity_empty_row "$HOST_TS" ;;
    *)       echo "| $id | test-matrix | $desc | went red ✓ |"; pass=$((pass+1)) ;;
  esac
}

# plain_row <id> <desc> <mutator> — the gate stuck OPEN. Only a flagless launch
# sees it; the matrix cannot.
plain_row() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" mutator="$3"
  [ -n "$ONLY" ] && [ "$ONLY" != "$id" ] && return
  restore; "$mutator" || { echo "| $id | — | $desc | **HARNESS BUG — mutator failed** |"; fail=$((fail+1)); integrity_empty_row "$HOST_TS"; return; }
  if cmp -s "$HOST_TS" "$HOST_BAK" && cmp -s "$APP_RS" "$APP_BAK"; then
    echo "| $id | flagless launch | $desc | **HARNESS BUG — mutation did not apply** |"; fail=$((fail+1)); integrity_empty_row "$HOST_TS"; return
  fi
  if ! build; then
    echo "| $id | flagless launch | $desc | **HARNESS BUG — did not build** |"; fail=$((fail+1)); integrity_empty_row "$HOST_TS"; return
  fi
  if [ -n "$(plain_launch_verdict)" ]; then
    echo "| $id | flagless launch | $desc | went red ✓ (verdict printed unasked) |"; pass=$((pass+1))
  else
    echo "| $id | flagless launch | $desc | **STILL GREEN ✗** |"; fail=$((fail+1))
  fi
}

# ── PRE-FLIGHT ───────────────────────────────────────────────────────────────
#
# ⚠⚠ EVERY MUTATION APPLIED AND CHECKED BEFORE THE FIRST BUILD. Every row here
# costs an AppImage build and then either a two-image matrix run or a flagless
# launch, and a mutation that silently fails to apply buys all of it to test
# nothing — the row says `HARNESS BUG — mutation did not apply` only AFTER the
# build it did not need. That row has fired three sessions running.
#
# ⚠⚠ THE LIST IS SEPARATE FROM THE ROW CALLS HERE, deliberately: each row below
# carries a paragraph explaining why its mutation is spelled the way it is, and
# hoisting the rows into an array would move that prose away from the thing it
# explains. ❗ So the list is GUARDED instead of trusted — if a row is added
# below and not here, the count check refuses. A second list that nothing
# compares is exactly how the `# covers:` declarations went stale.
PREFLIGHT=(
  'G1|mutate_G1'
  'G2|mutate_G2'
  'G3|mutate_G3'
)
preflight() {
  local declared actual bad=0 spec id mut
  declared=${#PREFLIGHT[@]}
  actual=$(grep -c '^\(matrix_row\|plain_row\) ' "${BASH_SOURCE[0]}")
  if [ "$declared" -ne "$actual" ]; then
    lm_refuse \
      "the pre-flight list has $declared rows and this file calls $actual." \
      "A row that the pre-flight does not know about is a row whose mutation" \
      "is checked only after a build, which is what the pre-flight exists to stop."
  fi
  echo "==> pre-flight: every mutation applies, before any build" >&2
  for spec in "${PREFLIGHT[@]}"; do
    IFS='|' read -r id mut <<<"$spec"
    [ -n "$ONLY" ] && [ "$ONLY" != "$id" ] && continue
    restore
    if ! "$mut"; then
      echo "    $id  MUTATOR FAILED" >&2; bad=1; continue
    fi
    if cmp -s "$HOST_TS" "$HOST_BAK" && cmp -s "$APP_RS" "$APP_BAK"; then
      echo "    $id  MUTATION DID NOT APPLY" >&2; bad=1
    else
      echo "    $id  applies" >&2
    fi
  done
  restore
  [ "$bad" -eq 0 ] || lm_refuse \
    "a perturbation no longer applies to the source it targets." \
    "Nothing was built: the rows above say which, and a row whose mutation" \
    "does not apply tests nothing however green the run then looks."
}
preflight

echo "| # | Caught by | Perturbation | Result |"
echo "| --- | --- | --- | --- |"

# ⚠ BASELINE FIRST, and it is not ceremony: G3's probe asserts on the ABSENCE of
# output, and a probe that can only observe absence passes just as happily when
# the app failed to start, when the package list rotted, or when the grep is
# wrong. This proves the unperturbed build is silent — so the ✓ on G3 means the
# gate opened, not that the harness is broken.
if [ -z "$ONLY" ] || [ "$ONLY" = "B0" ]; then
  restore
  if ! build; then
    echo "| B0 | flagless launch | baseline: clean build stays silent | **HARNESS BUG — did not build** |"; fail=$((fail+1))
  elif [ -z "$(plain_launch_verdict)" ]; then
    echo "| B0 | flagless launch | baseline: clean build prints no verdict | silent ✓ |"; pass=$((pass+1))
  else
    echo "| B0 | flagless launch | baseline: clean build prints no verdict | **PRINTED ONE ✗ — the gate is not closed** |"; fail=$((fail+1))
  fi
fi

# G1 — the gate is stuck CLOSED in the frontend: the suite never runs, so
# nothing ever reports and the Rust watchdog exits 2.
#
# ⚠ BOTH answer paths have to be closed, and the first draft closed only one.
# It disabled the query-string branch and left the `invoke` branch intact — so
# under the matrix, which passes --selftest, the Rust command still said yes and
# the suite still ran. The row reported STILL GREEN, which was *correct*: that
# mutation genuinely breaks nothing the matrix can see. A perturbation that does
# not perturb is the failure mode this whole file exists to prevent, and it
# turned up inside the file itself on its first run.
#
# ⚠ Neither path can be closed with an early `return false`: TS then loses the
# `if (!invoke)` narrowing and the build dies on TS2722 rather than going red for
# the reason under test. A never-matching regex and a comparison that cannot hold
# keep the control flow — and therefore the type narrowing — exactly as shipped.
matrix_row G1 "frontend gate answers 'nobody asked' on BOTH paths" mutate_G1

# G2 — the same, one layer down: the Rust command lies about the flag. Catches a
# gate that trusts the host answer without the query-string escape hatch.
matrix_row G2 "Rust selftest_requested always returns false" mutate_G2

# G3 — ⚠ THE ONE THE MATRIX CANNOT SEE. The gate is stuck OPEN, which is the
# defect this whole change removed, and all nine images stay green because they
# all pass --selftest.
#
# ⚠ Spelled as an always-matching regex rather than an early `return true`, for
# the same TS2722 reason as G1: an early return strips the `if (!invoke)`
# narrowing and the perturbed source stops compiling, which this harness reports
# as a HARNESS BUG rather than a caught defect — correctly, because a mutation
# that does not build has tested nothing. `/(?:)/` matches every string, so the
# gate is forced open with the control flow left intact.
plain_row G3 "gate always answers 'yes' — the suite runs unasked" mutate_G3

restore
echo
echo "rows behaving correctly: $pass; misbehaving: $fail"
echo "NOTE: dist/ now holds a build from PERTURBED source — rebuild before trusting a matrix run."
[ "$fail" -eq 0 ]
