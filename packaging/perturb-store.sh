#!/usr/bin/env bash
# Perturbation harness for the lm-store reader pool and cancellation.
#
# For each perturbation: break the thing deliberately, run the check that is
# supposed to be watching it, and require that check to FAIL. A check that
# still passes against a broken implementation is not a check.
#
# Two of these have been worth their cost already. P5 is the one that matters
# most: `queued_writes_finish_before_shutdown_returns` passed for a whole
# commit against a shutdown path that discarded the queue, because the test
# awaited every write and so never had anything queued. P3 and P7 found the
# unbounded-shutdown hang. See docs/spike/store-concurrency-2026-08-12.md.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -w /work \
#     lm-mail/build-base:22.04 bash packaging/perturb-store.sh
#
# It edits crates/lm-store/src/lib.rs in place and restores it on exit,
# including on interrupt. If it is ever killed with -9, `git diff` that file.
#
# A mutation that no longer applies is reported as a HARNESS BUG rather than
# passed over: a perturbation that silently fails to perturb would report the
# check as sound when nothing was tested. Refactoring lib.rs will break these
# patterns, and that is the intended failure mode.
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
#     bash packaging/harness-run.sh perturb-store
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-store

LIB=crates/lm-store/src/lib.rs
# ⚠⚠ ONE literal, used by the `timeout` AND by the message that reports it —
# `lib/baseline.sh` records what two of them cost: a row saying "TIMED OUT after
# 600s" two seconds in.
LIMIT=300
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
# ⚠⚠ The row scorer. Before this, every row here was scored on `rc != 0`, which
# credits a control with firing when the test hung, failed to compile, or was
# never selected — see lib/verdict.sh. P3 and P7 printed `went red ✓ ()` in 24
# committed logs, the empty parentheses being the tests that ran.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"

pass=0; fail=0

# run_perturbation <id> <description> <test-filter> <mutator-command>
run_perturbation() {
  # ⚠ Every row, including ones that return early — see lib/integrity.sh.
  integrity_row_start
  # ⚠ `expect` defaults to RED so every existing row keeps its meaning. Only a
  # row that can go red NO OTHER WAY declares HANG, and it declares it here
  # rather than being inferred from an exit code — a hang nobody declared is
  # indistinguishable from a harness that broke.
  local id="$1" desc="$2" filter="$3" mutator="$4" expect="${5:-RED}"
  restore
  eval "$mutator"
  if ! cmp -s "$LIB" "$BAK"; then
    :
  else
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$LIB"; return
  fi

  local out rc cell
  out=$(timeout "$LIMIT" cargo test -p lm-store "$filter" 2>&1)
  rc=$?

  # ⚠⚠ SCORED ON WHY, NOT ON rc. `perturb_verdict` returns 0 only when the row
  # did what it declared — a test that RAN and FAILED, or, for a row declared
  # HANG, a run the clock had to kill. Everything else is named in the cell.
  if cell=$(perturb_verdict "$rc" "$LIMIT" "$expect" "$out"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"

  # ⚠ The two outcomes where NOTHING RAN feed the consecutive-empty-row guard,
  # exactly as the mutation-did-not-apply branch above does. A hang does not:
  # the process was alive and doing something, which is a different failure and
  # `integrity.sh`'s streak is about rows that produced no signal at all.
  # ❗ Called from the function body, never from a subshell — `integrity.sh`
  # says why, and the `cell=$(…)` above is the subshell it is warning about.
  case "$cell" in
    *"DID NOT COMPILE"*|*"FILTER MATCHED NO TEST"*) integrity_empty_row "$LIB" ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
perturb_baseline -p lm-store

# P1 — reader connections skip the pragma set. foreign_keys is per-connection
# and off by default, so this is the silent one.
run_perturbation P1 "Reader connections skip \`apply_pragmas\`" \
  "reader" \
  "perl -0777 -i -pe 's/            let conn = Connection::open\(path\)\?;\n            apply_pragmas\(&conn\)\?;/            let conn = Connection::open(path)?;/' $LIB"

# P2 — the pool is built with one thread, so reads cannot overlap.
run_perturbation P2 "Pool runs reads serially (1 thread, not 8)" \
  "every_reader_connection_has_the_verified_pragmas_and_they_run_concurrently" \
  "perl -0777 -i -pe 's/        let threads = threads\.max\(1\);/        let threads = 1;/' $LIB"

# P3 — the progress handler is armed but never reports cancellation, so a
# query already running cannot be stopped.
# ⚠⚠ DECLARED `HANG`, 2026-09-09. Removing the cancellation report means the
# progress handler never tells SQLite to stop, so the query does not end and the
# clock kills it. That IS the defect manifesting — but under the old `rc != 0`
# scoring it was indistinguishable from a crate that stopped compiling, and this
# row printed `went red ✓ ()` in 24 committed logs, the empty parentheses being
# the number of tests that ran.
run_perturbation P3 "Progress handler never reports cancellation" \
  "a_read_already_running_is_interrupted_mid_query" \
  "perl -0777 -i -pe 's/tok\.is_cancelled\(\) \|\| stopping\.load\(Ordering::SeqCst\)/{ let _ = (\&tok, \&stopping); false }/' $LIB" \
  HANG

# P4 — the pre-dequeue short-circuit is removed, so a cancelled read reaches
# SQLite instead of being discarded.
run_perturbation P4 "Cancelled-before-start check removed" \
  "a_read_cancelled_before_it_starts_never_touches_sqlite" \
  "perl -0777 -i -pe 's/let out = if checked\.is_cancelled\(\) \{/let out = if false \{/' $LIB"

# P5 — shutdown goes back to breaking out of the loop instead of draining, the
# behaviour the ORIGINAL version of this test could not detect.
run_perturbation P5 "Writer shutdown discards queued writes" \
  "queued_writes_finish_before_shutdown_returns" \
  "perl -0777 -i -pe 's/                        rx\.close\(\);\n                        while let Some\(queued\) = rx\.blocking_recv\(\) \{\n                            queued\(&mut conn\);\n                        \}\n                        break;/                        break;/' $LIB"

# P6 — the interrupt is no longer translated, so cancellation surfaces as a
# raw SQL error and a caller cannot tell the two apart.
run_perturbation P6 "Interrupt not mapped to \`Cancelled\`" \
  "a_read_already_running_is_interrupted_mid_query" \
  "perl -0777 -i -pe 's/                        Ok\(r\) => map_interrupt\(r\),/                        Ok(r) => r,/' $LIB"

# P7 — the progress handler ignores the shutdown flag, so a query nobody
# cancelled pins its reader thread and shutdown waits for it.
# ⚠⚠ DECLARED `HANG`, 2026-09-09, for the same reason as P3: ignoring the
# shutdown flag means the running query is never interrupted, so the test waits
# for something that will not happen. ❗ If this row ever starts TERMINATING,
# the scorer now says so instead of ticking it.
run_perturbation P7 "Handler ignores the shutdown flag" \
  "shutdown_interrupts_a_running_query_instead_of_waiting_for_it" \
  "perl -0777 -i -pe 's/tok\.is_cancelled\(\) \|\| stopping\.load\(Ordering::SeqCst\)/{ let _ = \&stopping; tok.is_cancelled() }/' $LIB" \
  HANG

# P8 — `read_blocking` reaches for `try_send`, which is the plausible "fix" for
# the panic these tests pin. It stops the panic and silently discards the queue
# bound `PoolConfig::read_depth` exists to impose, so it must not pass.
run_perturbation P8 "\`read_blocking\` uses \`try_send\` (no panic in a runtime)" \
  "read_blocking_inside_a_runtime_panics_instead_of_stalling_a_worker" \
  "perl -0777 -i -pe 's/            \.blocking_send\(job\)\n            \.map_err\(\|_\| StoreError::ReaderGone\)\?;/            .try_send(job)\n            .map_err(|_| StoreError::ReaderGone)?;/' $LIB"

# P9 — the same on the writer. Separate rows rather than one, because the two
# call sites are textually identical apart from the error variant and a mutation
# that hit only one would look like a pass for both.
run_perturbation P9 "\`write_blocking\` uses \`try_send\` (no panic in a runtime)" \
  "write_blocking_inside_a_runtime_panics_instead_of_stalling_a_worker" \
  "perl -0777 -i -pe 's/            \.blocking_send\(job\)\n            \.map_err\(\|_\| StoreError::WriterGone\)\?;/            .try_send(job)\n            .map_err(|_| StoreError::WriterGone)?;/' $LIB"

# P10 — P4's mutation, aimed at the BLOCKING check instead of the async one.
# `build` is shared so that the two forms cannot diverge; this is what makes
# that a check rather than a comment. If the blocking cancellation test were
# vacuous, P4 would still be green here and nothing would say so.
run_perturbation P10 "Cancelled-before-start check removed (blocking path)" \
  "read_blocking_honours_a_token_cancelled_before_the_call" \
  "perl -0777 -i -pe 's/let out = if checked\.is_cancelled\(\) \{/let out = if false \{/' $LIB"

echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
[ "$fail" -eq 0 ]
