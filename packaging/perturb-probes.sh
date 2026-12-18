#!/usr/bin/env bash
# covers: packaging/build-appimage.sh packaging/Dockerfile.build-base crates/lm-store
# ⚠ Declared rather than inferred: `harness-staleness.sh` reads `-p <crate>`
# and `CRATE=crates/<c>`, and this harness's subject is not named either way.
# Perturbation harness for the five schema probes written on 2026-08-13.
#
# For each perturbation: break the thing deliberately, run the control that is
# supposed to be watching it, and require that control to FAIL. A control that
# still passes against a broken probe is not a control.
#
# These probes need this more than most, because NOTHING ELSE CHECKS THEM. The
# store's perturbation harness protects code with tests; these are one-shot
# measurement programs whose output became schema decisions in 06 §3 — index
# shapes, two key slots, a published flip. If a control here is decorative, the
# number it guards is decorative, and the decision built on the number is a
# decision built on nothing. Two of them have already caught real defects:
#
#   * probe-offset-mailbox's depth-0 guard caught its own fixture putting no
#     label-only message in the target mailbox, which made the control that
#     disqualifies the denormalised shape pass while measuring nothing.
#   * probe-offset-mailbox's date section was measuring a schema carrying an
#     index the probe itself had added, while claiming 06 §3 as written.
#
# Run it INSIDE the build container, from the repo root, with a built AppDir and
# a built target/ tree:
#
#   docker run --rm -v "$PWD:/work" -w /work \
#     lm-mail/build-base:22.04 bash packaging/perturb-probes.sh
#
# It never edits the repo: each perturbation is applied to a COPY under /tmp.
#
# A mutation that no longer applies is reported as a HARNESS BUG rather than
# passed over — a perturbation that silently fails to perturb would report the
# control as sound when nothing was tested.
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
#     bash packaging/harness-run.sh perturb-probes
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-probes

L=/work/dist/Lm-mail.AppDir/usr/lib
A=$(find /work/target -name libsqlite3.a -path "*release*" 2>/dev/null | head -1)
[ -n "$A" ] || { echo "FAIL: no bundled libsqlite3.a in target/ — build first"; exit 1; }
[ -d "$L" ] || { echo "FAIL: no AppDir at $L — build the AppImage first"; exit 1; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. ⚠ This harness never edits the repo (mutations go to a /tmp copy),
# so the destroyed-restore mode cannot reach it. The subject here is the
# AppDir it LINKS against, which a concurrent rebuild can move under it.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

pass=0; fail=0

build_run() { # <src> -> prints output, returns the probe's exit code
  local src="$1" bin="$WORK/probe.$$"
  if ! gcc -O2 -std=gnu99 -o "$bin" "$src" "$A" \
        -L"$L" -licui18n -licuuc -licudata -Wl,-rpath,"$L" \
        -lpthread -ldl -lm 2>"$WORK/cc.log"; then
    echo "__COMPILE_FAILED__"
    head -3 "$WORK/cc.log"
    return 99
  fi
  "$bin" 2>&1
}

# BASELINE: the probe must PASS unperturbed. Without this row, a probe broken for
# an unrelated reason would make every perturbation below look like a working
# control. This is the row that keeps the harness honest about itself.
baseline() {
  local name="$1" src="packaging/$1"
  local out rc
  out=$(build_run "$src"); rc=$?
  if [ "$rc" -eq 0 ]; then
    printf '  BASE  %-28s exits 0 unperturbed                     ✓\n' "$name"
    pass=$((pass+1))
  else
    printf '  BASE  %-28s exits %-3s unperturbed — HARNESS BUG     ✗\n' "$name" "$rc"
    echo "$out" | tail -4 | sed 's/^/          /'
    fail=$((fail+1))
  fi
}

# PERTURBATION: break it, and require BOTH a non-zero exit AND the specific
# message. Exit code alone is not enough — a probe that crashed for an unrelated
# reason also exits non-zero, and would be indistinguishable from a control
# firing.
# ⚠⚠ THIS HARNESS MUTATES WITH `sed`, NOT `perl` — IT IS THE ONLY ONE THAT DOES.
# Session 16 swept `or die` onto the multi-substitution mutators in perturb-imap,
# -relocate and -sync: `perl -i` renames on clean exit, so a die leaves the file
# untouched and `cmp` can then report "mutation did not apply" instead of scoring
# a row against half-perturbed source. The same transform was applied HERE and
# CORRUPTED IT — sed has no `or die`, so P2 died with
# `sed: unknown option to 's'` and was then scored against a file that had never
# been perturbed at all: SURVIVED, with a link error for a missing `main`.
# ❗ Caught only by RE-RUNNING it. An unverified edit to a verification tool is
# the worst kind of unverified edit.
# ⚠ If a guard is ever wanted here it must be built from sed's own exit status.
# Note `cmp` below already catches a no-op mutation, which is the single-
# substitution half of the same problem.
perturb() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  local id="$1" name="$2" desc="$3" sed_expr="$4" expect="$5"
  local src="packaging/$name" mut="$WORK/$id-$name"
  sed "$sed_expr" "$src" > "$mut"
  if cmp -s "$src" "$mut"; then
    printf '  %-5s %-28s %-42s HARNESS BUG (no-op mutation)\n' "$id" "$name" "$desc"
    fail=$((fail+1)); integrity_empty_row "$L"; return
  fi
  local out rc
  out=$(build_run "$mut"); rc=$?
  if [ "$rc" -ne 0 ] && echo "$out" | grep -qF "$expect"; then
    printf '  %-5s %-28s %-42s RED ✓\n' "$id" "$name" "$desc"
    pass=$((pass+1))
  else
    printf '  %-5s %-28s %-42s SURVIVED ✗ (exit %s)\n' "$id" "$name" "$desc" "$rc"
    echo "$out" | tail -4 | sed 's/^/          /'
    fail=$((fail+1))
  fi
}

echo "Baselines — each probe must exit 0 with nothing broken"
baseline probe-offset.c
baseline probe-offset-mailbox.c
baseline probe-recompute.c
baseline probe-recompute-full.c
baseline probe-mm-churn.c

echo
echo "Perturbations — each must go RED with the right message"

# --- probe-offset.c -------------------------------------------------------
perturb P1 probe-offset.c "C1: plan that sorts must be rejected" \
  's/ORDER BY sender_sort_key, sender_display, id LIMIT 30 OFFSET ?/ORDER BY sender_display, sender_sort_key, id LIMIT 30 OFFSET ?/g' \
  "C1 FAILED"

# ⚠ Neutralising the DROP alone is NOT enough: the probe re-creates the index a
# line later, that CREATE then fails on an index that still exists, and the probe
# dies before C2 ever renders a verdict. It exits non-zero for an unrelated
# reason, which is exactly what an exit-code-only harness would have scored as a
# working control. Hence `IF NOT EXISTS` as well, and hence the message match.
perturb P2 probe-offset.c "C2: index must really be dropped" \
  's/run(db, "DROP INDEX idx_msg_sender_sort;");/;/; s/CREATE INDEX idx_msg_sender_sort/CREATE INDEX IF NOT EXISTS idx_msg_sender_sort/g' \
  "C2 FAILED"

# --- probe-offset-mailbox.c ----------------------------------------------
# ⚠ Reordering S3's ORDER BY does NOT test this control — it makes the plan sort,
# so the temp-b-tree check (P5's control) fires first and the probe stops before
# comparing anything. The mutation has to change S3's ROWS while leaving its PLAN
# intact, so offsetting by one is the right break.
perturb P3 probe-offset-mailbox.c "shapes must return the SAME rows" \
  's/" LIMIT 30 OFFSET ?2";/" LIMIT 30 OFFSET ?2+1";/' \
  "disagree at row"

# The exact fixture defect this probe shipped with, re-induced: labels that can
# never land on the target mailbox, so the denormalised shape looks complete.
perturb P4 probe-offset-mailbox.c "S2 disqualification must be TESTED" \
  's/int second = (int) (1 + rnd(12));/int second = (int) (3 + rnd(10));/' \
  "UNTESTED"

perturb P5 probe-offset-mailbox.c "S3's index must not need a sort" \
  's/"(mailbox_id, sender_sort_key, sender_display, message_id);");/"(sender_display, sender_sort_key, mailbox_id, message_id);");/' \
  "S3 sorts into a temp b-tree"

# --- probe-mm-churn.c -----------------------------------------------------
perturb P6 probe-mm-churn.c "configs must really differ" \
  's/if (sender_index)/if (0 \&\& sender_index)/' \
  "was not created"

# --- probe-recompute.c / -full.c ------------------------------------------
# If the two locales order the fixture identically there is nothing to observe,
# and every "reader mid-flight" verdict below would be vacuously reassuring.
perturb P7 probe-recompute.c "endpoints must differ" \
  's/UCollator \*sv = ucol_open("sv", &ec);/UCollator *sv = ucol_open("en", \&ec);/' \
  "same top-30"

perturb P8 probe-recompute-full.c "endpoints must differ" \
  's/\*sv = ucol_open("sv", &ec);/*sv = ucol_open("en", \&ec);/' \
  "same top-30"

echo
echo "  $pass passed, $fail failed"
[ "$fail" -eq 0 ] || exit 1
