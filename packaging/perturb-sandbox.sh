#!/usr/bin/env bash
# covers: crates/lm-app crates/lm-relocate
# ⚠ Declared rather than inferred: `harness-staleness.sh` reads `-p <crate>`
# and `CRATE=crates/<c>`, and this harness's subject is not named either way.
# Perturbation harness for the renderer-containment report — `sandbox_health()`
# in lm-app, and the two fixtures `test-matrix.sh` now asserts.
#
# WHY THIS EXISTS. Until 2026-08-13 the containment of the renderer had been
# measured exactly ONCE, by hand, on one desktop: real-desktop.md §4 recorded
# `WebKitWebProcess` sharing all five namespaces with its parent. ADR-0008 is
# blocked on a reproducible sandbox fixture, and a security property known from a
# single manual observation is the definition of not having one.
#
# ⚠⚠ WHAT IS AND IS NOT BEING GATED. `ok` does NOT mean the renderer is
# contained — it means the measurement is VALID. Requiring containment would fail
# all nine images for something the design does not yet claim. The renderer being
# unisolated is expected and correct today; being unable to TELL is not, because
# "not isolated" and "never looked" are the same string in a report and only one
# of them survives the sandbox being turned on.
#
# ⚠ S1 is not hypothetical. The first implementation identified the renderer by
# `/proc/<pid>/comm`, which the kernel truncates to 15 characters, and
# `WebKitWebProcess` is 16 — so it matched nothing on all nine images. The report
# refused to call that "not isolated" and failed the run instead. This row keeps
# that refusal honest.
#
# Run from the repo root, on the HOST (it drives docker itself):
#   bash packaging/perturb-sandbox.sh
#   ONLY=S2 bash packaging/perturb-sandbox.sh
#
# Restores the source on exit, including on interrupt.
set -uo pipefail


# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# Two Claude sessions drove this tree at once on 2026-08-28 and put a live
# perturbation into a commit. A nested call (perturb-* driving test-matrix)
# inherits the lock and proceeds; an unrelated second runner is refused.
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock perturb-sandbox
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

APP_RS=crates/lm-app/src/main.rs
APP_BAK=$(mktemp)
cp "$APP_RS" "$APP_BAK"
restore() { cp "$APP_BAK" "$APP_RS"; }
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
trap 'restore; rm -f "$APP_BAK"' EXIT

ONLY="${ONLY:-}"
# Mint is the ONLY image with bwrap, so it has to be in every run: it is the
# single positive case for the fixture S3 checks, and a run without it could not
# tell a working bwrap probe from `fn bwrap() -> false`.
TWO_IMAGES='ubuntu:24.04|apt
linuxmintd/mint22-amd64|apt'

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

# Literal string replacement, not regex — see perturb-selftest-gate.sh for why:
# perl one-liners through two layers of shell quoting silently collapsed into
# no-ops that built cleanly and scored the unperturbed binary.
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

CMDLINE_REAL='        .is_some_and(|base| base == "WebKitWebProcess")'
CMDLINE_COMM='        .is_some_and(|base| base == "WebKitWebProces")'
NS_REAL='            (Some(a), Some(b)) if a == b => shared.push(ns.to_string()),'
NS_INVERTED='            (Some(a), Some(b)) if a != b => shared.push(ns.to_string()),'
BWRAP_REAL='    let bwrap = std::path::Path::new(BWRAP_PATH).exists();'
BWRAP_FALSE='    let bwrap = false;'

# S4 — presence treated AS capability, which is precisely the defect the
# capability probe was added to close: `bwrap` existing at the compiled-in path
# says nothing about whether creating a namespace succeeds. Restoring that
# conflation must turn Mint from `denied` to `usable` and go red.
CAP_REAL='    if !bwrap.exists() {
        return ("absent".into(), String::new());
    }'
CAP_INFER='    if true {
        return if bwrap.exists() {
            ("usable".into(), String::new())
        } else {
            ("absent".into(), String::new())
        };
    }'

# S1 — the renderer can no longer be found, which is the truncated-`comm` bug
# restored. The report must refuse to answer rather than reporting "not
# isolated", so `ok` goes false and the run fails.
mutate_S1() { py_replace "$APP_RS" "$CMDLINE_REAL" "$CMDLINE_COMM"; }

# S2 — the namespace comparison is inverted, so shared namespaces are counted as
# unshared and the binary CLAIMS CONTAINMENT IT DOES NOT HAVE. This is the one
# direction a security report must never err in, and `ok` alone would not catch
# it — `ok` only says the measurement ran. It is caught by the matrix's pin that
# `iso=no` on every image, which cannot be true here pre-ADR-0008.
mutate_S2() { py_replace "$APP_RS" "$NS_REAL" "$NS_INVERTED"; }

# S3 — bwrap detection always says absent. Nothing about the app breaks; the
# FIXTURE breaks, and ADR-0008 M4's "eight negative, one positive" split is what
# makes the degradation path gateable without a desktop. ⚠ Only Mint can catch
# this, which is why it is pinned into TWO_IMAGES above.
mutate_S3() { py_replace "$APP_RS" "$BWRAP_REAL" "$BWRAP_FALSE"; }

# S4 — the capability is INFERRED from the file existing instead of measured by
# attempting the unshare. This is the state the report was in until 2026-08-13,
# and it is wrong in the direction that matters: it reports a usable sandbox on a
# machine where one can never come up. Ubuntu 24.04 is that machine in the real
# world (`kernel.apparmor_restrict_unprivileged_userns=1`); default Docker is
# that machine here, which is what makes it gateable without a desktop.
mutate_S4() { py_replace "$APP_RS" "$CAP_REAL" "$CAP_INFER"; }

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

row() {  # row <id> <desc> <mutator>
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" mutator="$3"
  [ -n "$ONLY" ] && [ "$ONLY" != "$id" ] && return
  restore
  "$mutator" || { echo "| $id | $desc | **HARNESS BUG — mutator failed** |"; fail=$((fail+1)); integrity_empty_row "$APP_RS"; return; }
  if cmp -s "$APP_RS" "$APP_BAK"; then
    echo "| $id | $desc | **HARNESS BUG — mutation did not apply** |"; fail=$((fail+1)); integrity_empty_row "$APP_RS"; return
  fi
  if ! build; then
    echo "| $id | $desc | **HARNESS BUG — did not build** |"; fail=$((fail+1)); integrity_empty_row "$APP_RS"; return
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
    green)   echo "| $id | $desc | **STILL GREEN ✗** |"; fail=$((fail+1)) ;;
    refused) echo "| $id | $desc | **HARNESS BUG — the matrix REFUSED (rc=$NESTED_MATRIX_RC), it did not go red: ${NESTED_MATRIX_WHY:-no reason captured}** (log: $NESTED_MATRIX_LOG) |"
             fail=$((fail+1)); integrity_empty_row "$APP_RS" ;;
    *)       echo "| $id | $desc | went red ✓ |"; pass=$((pass+1)) ;;
  esac
}

# ⚠⚠ ONE LIST, DRIVEN TWICE. The pre-flight below and the real run read the
# SAME array, because two lists of rows are two lists that can disagree — and
# the one that goes stale is always the cheap one nobody watches.
ROWS=(
  'S1|renderer identified by truncated `comm` — cannot be found|mutate_S1'
  'S2|namespace comparison inverted — claims containment it lacks|mutate_S2'
  'S3|bwrap always reported absent — M4'"'"'s fixture silently rots|mutate_S3'
  'S4|capability INFERRED from presence instead of attempted|mutate_S4'
)

# ── PRE-FLIGHT ───────────────────────────────────────────────────────────────
#
# ⚠⚠ EVERY MUTATION IS APPLIED AND CHECKED BEFORE THE FIRST BUILD. Each row
# below costs a full AppImage build plus a two-image matrix run, and a mutation
# that silently fails to apply buys all of that to test nothing — the row prints
# `HARNESS BUG — mutation did not apply` only AFTER the build it did not need.
# ❗ That row has fired three sessions running. This makes it cost seconds.
#
# ⚠ It REFUSES rather than skipping the bad row: a harness that cannot apply its
# own perturbation is not a harness reporting a result, and exit 2 is what this
# estate already means by "could not do its job".
preflight() {
  local bad=0 spec id desc mut
  echo "==> pre-flight: every mutation applies, before any build" >&2
  for spec in "${ROWS[@]}"; do
    IFS='|' read -r id desc mut <<<"$spec"
    [ -n "$ONLY" ] && [ "$ONLY" != "$id" ] && continue
    restore
    if ! "$mut"; then
      echo "    $id  MUTATOR FAILED" >&2; bad=1; continue
    fi
    if cmp -s "$APP_RS" "$APP_BAK"; then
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

echo "| # | Perturbation | Result |"
echo "| --- | --- | --- |"

for spec in "${ROWS[@]}"; do
  IFS='|' read -r id desc mut <<<"$spec"
  row "$id" "$desc" "$mut"
done

restore
echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
echo "NOTE: dist/ now holds a build from PERTURBED source — rebuild before trusting a matrix run."
[ "$fail" -eq 0 ]
