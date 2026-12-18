#!/usr/bin/env bash
# Perturbation harness for the Secret Service probe and its self-test gate.
#
# The probe's normal answer on every one of the nine support images is `absent`,
# because none of them has a Secret Service. That means the matrix ALONE cannot
# tell a working probe from `fn probe() -> Absent`. Rows S3 and S4 are the ones
# that close that hole: they break the probe's ability to detect a provider and
# require packaging/keyring-matrix.sh — which puts a real gnome-keyring in front
# of it — to go red.
#
# Run from the repo root, on the HOST (it drives docker itself):
#   bash packaging/perturb-secrets.sh
#
# Restores both source files on exit, including on interrupt.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# ❗❗ ADDED 2026-08-29, AND IT IS THE THIRD TIME THIS SAME MISS WAS MADE.
# `46b5e88` locked six host harnesses and skipped this one. `a82aaab` then
# caught `perturb-collate`, whose comment says in as many words that session 21
# "locked six harnesses and missed this one" — and skipped this one again.
# `ceb0397` afterwards EDITED this file, adding the nested-matrix driver, and
# still did not add a lock. This file existed at all three commits.
#
# ❗ NOT A SHAPE. This harness backs up `crates/lm-app/src/main.rs` and
# perturbs it in place (see $APP below) — the EXACT file harness-lock.sh's own
# header names as the 2026-08-28 casualty, when a second session's `git add -A`
# committed a live perturbation to the branch. It reproduces the precondition of
# the recorded incident, which is why this is a finding and not a resemblance.
#
# ⚠ NOTHING EXEMPTED IT, and that was checked rather than assumed. The reason
# a harness might legitimately skip the lock is the nesting deadlock in
# harness-lock.sh's header — but this harness's only child, `keyring-matrix.sh`,
# takes no lock, so there is nothing to deadlock against; and the
# LM_HARNESS_LOCK / `kill -0` nesting rule would cover it even if there were.
# No wrapper covered it either: `harness-run.sh` is container-only and does not
# mention this harness.
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock perturb-secrets
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

SEC=crates/lm-secrets/src/lib.rs
APP=crates/lm-app/src/main.rs
SEC_BAK=$(mktemp); APP_BAK=$(mktemp)
cp "$SEC" "$SEC_BAK"; cp "$APP" "$APP_BAK"
restore() { cp "$SEC_BAK" "$SEC"; cp "$APP_BAK" "$APP"; }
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
trap 'restore; rm -f "$SEC_BAK" "$APP_BAK"' EXIT

IN_BUILD=(docker run --rm --network host -v "$ROOT:/work"
          -v lm-mail-cargo:/root/.cargo-reg -w /work
          -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 bash -lc)

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

# ⚠⚠ A REFUSAL FROM `keyring-matrix.sh` IS NOT A CAUGHT PERTURBATION. This
# harness read any non-zero exit as `went red ✓`, and keyring-matrix exits 1
# when its probe binary has not been built - so a run against an unbuilt tree
# scored every row as caught. The same defect as the three test-matrix
# drivers, one file over, found only by asking the question the right way.
. "$(dirname "${BASH_SOURCE[0]}")/lib/nested-matrix.sh"
# ⚠⚠ The row scorer, adopted 2026-09-09 — see lib/verdict.sh. `unit_perturbation`
# discarded its output and scored on a nested exit status alone, which is the
# same question this file already learned to stop asking of keyring-matrix.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"
# ⚠ ONE literal for the clock and the message that reports it.
LIMIT=300

pass=0; fail=0

# unit_perturbation <id> <desc> <test-filter> <mutator>
unit_perturbation() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" mutator="$4"
  restore
  eval "$mutator"
  if cmp -s "$SEC" "$SEC_BAK" && cmp -s "$APP" "$APP_BAK"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$SEC"; return
  fi
  # ⚠⚠ THE OUTPUT USED TO BE THROWN AWAY — `>/dev/null 2>&1` — and the row was
  # scored on the nested `docker run`'s exit status ALONE. That is the worst
  # form of the `rc != 0` hole this estate closed on 2026-09-09: with nothing
  # captured there was not even a count to notice was missing, so a HUNG test
  # and a mutation that DID NOT COMPILE both read `went red ✓`, indefinitely and
  # invisibly.
  # ❗ This file's own header already records the sibling defect — a refusal from
  # `keyring-matrix.sh` being read as a caught perturbation — and the fix there
  # was the same one: ask what actually happened instead of what the exit code
  # implies.
  # ⚠ `timeout` runs INSIDE the container, and `docker run` propagates the
  # command's status, so 124 reaches the scorer intact.
  local out rc
  out=$("${IN_BUILD[@]}" "export PATH=/root/.cargo/bin:\$PATH; timeout $LIMIT cargo test --all $filter" 2>&1)
  rc=$?

  local cell
  if cell=$(perturb_verdict "$rc" "$LIMIT" RED "$out"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"
  # ❗ From the function body, never a subshell — lib/integrity.sh says why.
  case "$cell" in
    *"DID NOT COMPILE"*)
      echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
      integrity_empty_row "$SEC" ;;
    *"FILTER MATCHED NO TEST"*) integrity_empty_row "$SEC" ;;
  esac
}

# probe_perturbation <id> <desc> <mutator> — rebuilds the example, then requires
# keyring-matrix.sh (which has a REAL provider in rows 3, 4 and 6) to fail.
probe_perturbation() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" mutator="$3"
  restore
  eval "$mutator"
  if cmp -s "$SEC" "$SEC_BAK"; then
    echo "| $id | $desc | \`keyring-matrix.sh\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$SEC"; return
  fi
  if ! "${IN_BUILD[@]}" "export PATH=/root/.cargo/bin:\$PATH; cargo build -p lm-secrets --example probe" >/dev/null 2>&1; then
    echo "| $id | $desc | \`keyring-matrix.sh\` | **HARNESS BUG — perturbed probe did not compile** |"
    fail=$((fail+1)); integrity_empty_row "$SEC"; return
  fi
  docker run --rm -v "$ROOT:/work" -w /work lm-mail/build-base:22.04 \
    chown -R "$(id -u):$(id -g)" /work/target >/dev/null 2>&1
  nested_harness keyring-matrix.sh
  case "$NESTED_MATRIX_VERDICT" in
    green)   echo "| $id | $desc | \`keyring-matrix.sh\` | **STILL GREEN ✗** |"; fail=$((fail+1)) ;;
    refused) echo "| $id | $desc | \`keyring-matrix.sh\` | **HARNESS BUG — keyring-matrix REFUSED (rc=$NESTED_MATRIX_RC), it did not go red: ${NESTED_MATRIX_WHY:-no reason captured}** |"
             fail=$((fail+1)); integrity_empty_row "$SEC" ;;
    *)       echo "| $id | $desc | \`keyring-matrix.sh\` | went red ✓ |"; pass=$((pass+1)) ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"

# S1 — absence starts counting as availability, so credentials would be routed
# to a keyring that is not there.
unit_perturbation S1 "\`is_available\` also returns true for \`Absent\`" \
  "a_probe_result_always_names_a_backend" \
  "perl -0777 -i -pe 's/matches!\(self, Keyring::Available \| Keyring::Activatable\)/matches!(self, Keyring::Available | Keyring::Activatable | Keyring::Absent)/' $SEC"

# S2 — the self-test gate stops distinguishing "there is no keyring" from "we
# could not find out", which is the distinction the gate exists to make.
unit_perturbation S2 "Self-test gate accepts \`Unknown\` as ok" \
  "an_absent_keyring_passes_the_gate_but_an_undeterminable_one_does_not" \
  "perl -0777 -i -pe 's/ok: !matches!\(k, lm_secrets::Keyring::Unknown\(_\)\),/ok: true,/' $APP"

# S3 — a timed-out probe reports a definite answer it never obtained.
unit_perturbation S3 "Timeout reports \`Absent\` rather than \`Unknown\`" \
  "an_impossibly_short_deadline_reports_unknown_not_absent" \
  "perl -0777 -i -pe 's/Keyring::Unknown\(format!\(\"the session bus did not answer within \{ms\}ms\"\)\)/Keyring::Absent/' $SEC"

# S4 — THE IMPORTANT ONE. The probe stops detecting a running provider. Every
# unit test still passes and all nine matrix images still say `absent`, because
# `absent` is the right answer there. Only a session with a real Secret Service
# can catch this.
probe_perturbation S4 "Probe never detects a running provider" \
  "perl -0777 -i -pe 's/Ok\(true\) => return Keyring::Available,/Ok(true) => {}/' $SEC"

# S5 — activation is ignored, so a fresh GNOME session before anything has asked
# for a secret is misreported as having no keyring at all.
probe_perturbation S5 "Probe ignores activatable names" \
  "perl -0777 -i -pe 's/\n                Keyring::Activatable\n/\n                Keyring::Absent\n/' $SEC"

echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
[ "$fail" -eq 0 ]
