#!/usr/bin/env bash
# Perturbation harness for 06 §5's retention sweep and 06 §4's snapshot rule.
#
# For each perturbation: break the thing deliberately, run the check that is
# supposed to be watching it, and require that check to FAIL. A check that
# still passes against a broken implementation is not a check.
#
# ⚠⚠ THIS MODULE IS THE MOST DESTRUCTIVE CODE IN THE STORE. `lm_sync::reconcile`
# holds that title for the mail engine; this one actually issues the `DELETE`.
# Its inputs are a timestamp and an absence — "no row in `message_mailboxes`" —
# and both are easy to get subtly wrong in the direction that deletes mail the
# user still has. R1, R2 and R5 are the rows that exist for that direction; the
# rest guard the state left behind, which is the direction where nothing errors
# and the store simply becomes wrong.
#
# ⚠ TWO OF THESE ROWS ARE ABOUT TIME, NOT ABOUT ROWS. The mark-and-sweep design
# means a message's fate depends on WHICH VISIT stamped it, and every row count
# after any individual sweep is identical whether or not the clock is reset on
# re-filing. R2 is asserted through the clock for exactly that reason — it is
# the shape of defect the `Message-ID` dedupe bug had in session 13, where row
# counts were identical either way and only a count of RE-LINKS could see it.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" \
#     -v lm-mail-cargo:/root/.cargo-reg -e CARGO_HOME=/root/.cargo-reg \
#     -w /work lm-mail/build-base:22.04 bash packaging/perturb-retention.sh
#
# It edits crates/lm-store/src/retention.rs in place and restores it on exit,
# including on interrupt. If it is ever killed with -9, `git diff` that file.
#
# ⚠⚠ EVERY SUBSTITUTION BELOW ENDS IN `or die`, AND THAT IS NOT DECORATION.
# `cmp` against the backup catches a mutator that changed nothing, which is all
# a single-substitution row needs. It does NOT catch a mutator with TWO
# substitutions where only the first still matches: the file differs, the row is
# scored, and it reports STILL GREEN against an implementation that was only
# half broken. That happened to R3 here on 2026-08-21, after an unrelated clippy
# fix re-anchored one of its two patterns.
#
# `perl -i` writes to a temp file and renames on clean exit, so a `die` leaves
# the original untouched — which `cmp` then reports as "mutation did not apply".
# Verified rather than assumed before being relied on.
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
#     bash packaging/harness-run.sh perturb-retention
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-retention

LIB=crates/lm-store/src/retention.rs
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
# ⚠⚠ The row scorer, adopted 2026-09-09. This file's own comment already
# named half the hole — "a perturbation that cannot be built proves nothing
# about the check" — and guarded it with a test on `n_run`. That test cannot
# tell a compile failure from a HANG, because neither prints a result line.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"
# ⚠ ONE literal for the clock and the message that reports it.
LIMIT=300

pass=0; fail=0

# run_perturbation <id> <description> <test-filter> <mutator-command>
run_perturbation() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" mutator="$4"
  restore
  eval "$mutator"
  if cmp -s "$LIB" "$BAK"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$LIB"; return
  fi

  local out rc n_run
  out=$(timeout "$LIMIT" cargo test -p lm-store --locked "$filter" 2>&1)
  rc=$?
  n_run=$(sed -n 's/^test result: .* \([0-9]\+\) passed; \([0-9]\+\) failed.*/\1 passed, \2 failed/p' <<<"$out" | head -1)

  # ⚠⚠ TWO WAYS TO SCORE A ROW GREEN WITHOUT TESTING ANYTHING, AND THE FIRST
  # VERSION OF THIS HARNESS HAD BOTH.
  #
  # 1. The mutation does not COMPILE. There is then no `test result:` line at
  #    all and `rc` is non-zero, which the branch below reads as "went red ✓".
  #    A perturbation that cannot be built proves nothing about the check.
  # 2. The filter matches NO tests. That exits 0 with "0 passed, 0 failed".
  #
  # ⚠ The guard for (2) was first written as `0 passed*`, which also matches
  # "0 passed, 1 failed" — the exact shape of a row working perfectly. It
  # reported twelve correct rows as harness bugs. Both zeros are required.
  # ⚠⚠ THE TWO GUARDS THIS FILE USED TO CARRY ARE NOW THE SHARED ONES, and the
  # migration is not a tidy-up: both were keyed on `n_run` being empty, so a run
  # killed by the clock — which also prints no `test result:` line — was reported
  # as **mutation did not compile**. A true refusal with a false cause, which is
  # the reading this estate has paid for twice in one day.
  local cell
  if cell=$(perturb_verdict "$rc" "$LIMIT" "${expect:-RED}" "$out"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"
  # ❗ From the function body, never a subshell — lib/integrity.sh says why.
  case "$cell" in
    *"DID NOT COMPILE"*|*"FILTER MATCHED NO TEST"*) integrity_empty_row "$LIB" ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
perturb_baseline -p lm-store --locked

# --- the direction that deletes mail the user still has ---------------------

# R1 — the delay removed entirely: collect on the visit that marks. This is the
# whole 04 §2.3 step 2 hazard, since a reset leaves every message in a mailbox
# orphaned for the length of one pass.
run_perturbation R1 "The 24h delay is removed (collect on the marking visit)" \
  "retention::tests::an_orphan" \
  "perl -0777 -i -pe 's/let cutoff = now\.saturating_sub\(UNFILED_MIN_AGE\.as_secs\(\) as i64\);/let cutoff = now;/ or die q(R1)' $LIB"

# R2 — ⚠⚠ THE MTIME-TOUCH BUG. Drop the unmark step, so a stamp records the
# FIRST unfiling rather than the latest. Every row count after every individual
# sweep is unchanged; only the clock moves.
run_perturbation R2 "Re-filing does not clear the stamp (\`lm_blob::put\`'s bug in SQL)" \
  "retention::tests::a_refiled_message_does_not_keep_its_unfiled_stamp" \
  "perl -0777 -i -pe 's/\"UPDATE messages SET unfiled_at = NULL/\"UPDATE messages SET unfiled_at = unfiled_at/ or die q(R2)' $LIB"

# R3 — ⚠⚠ A ROW THAT MUTATES TWO THINGS, AND IT HAS TO. The collection query
# re-checks membership, and that guard CANNOT BE OBSERVED ON ITS OWN: step 1
# has already cleared every stamp that could reach it, so removing the re-check
# alone changes no outcome and the row scored STILL GREEN, correctly. This is
# `perturb-oauth` O7's shape — a property no assertion over inputs and outputs
# can see. What IS observable is that the two guards are not both removable, so
# the mutation takes the unmark step out as well. Read the row as "at least one
# of these two must survive", not as "the re-check is tested".
run_perturbation R3 "Neither guard stops a stamped, still-filed message being collected" \
  "retention::tests::a_hand_written_stamp_cannot_collect_a_filed_message" \
  "perl -0777 -i -pe 's/\"UPDATE messages SET unfiled_at = NULL/\"UPDATE messages SET unfiled_at = unfiled_at/ or die q(R3a); s/                AND unfiled_at <= \\?1\\n                AND NOT EXISTS \\(SELECT 1 FROM message_mailboxes WHERE message_id = messages\\.id\\)\",/                AND unfiled_at <= ?1\",/ or die q(R3b)' $LIB"

# R4 — the mark step stops excluding filed messages, so everything is stamped
# and R3's membership check becomes the only thing between the sweep and the
# whole mailbox. ⚠ Deliberately paired with R3: either guard alone is enough to
# keep the tests green, which is exactly why both rows exist.
run_perturbation R4 "The mark step stamps filed messages too" \
  "retention::tests::a_filed_message_is_never_marked" \
  "perl -0777 -i -pe 's/          WHERE unfiled_at IS NULL\\n            AND NOT EXISTS \\(SELECT 1 FROM message_mailboxes WHERE message_id = messages\\.id\\)\",/          WHERE unfiled_at IS NULL\",/ or die q(R4)' $LIB"

# R5 — ⚠ THE BOUND IS SHORTENED, NOT LENGTHENED, AND THE FIRST ATTEMPT AT THIS
# ROW HAD IT BACKWARDS. It mutated `as_secs()` to `as_millis()`, which makes the
# cutoff a thousand times FURTHER in the past — a delay of 24,000 days. That is
# more conservative than the real one, so nothing was collected early and the
# row stayed green, correctly. Only a shorter delay can lose mail.
run_perturbation R5 "The delay is shortened to a minute" \
  "retention::tests::an_orphan_exactly_at_the_bound_is_not_yet_old_enough_to_be_early" \
  "perl -0777 -i -pe 's/Duration::from_secs\(24 \* 60 \* 60\)/Duration::from_secs(60)/ or die q(R5)' $LIB"

# --- the direction where nothing errors and the store becomes wrong ---------

# R6 — ⚠⚠ ORDERING RULE 2. Delete the messages before the FTS rows. `fts_map`
# cascades away with the message, so the rowid that was the only handle on the
# index row is gone: the searchable body of every deleted message stays on disk
# with nothing left that can name it. No error, ever.
run_perturbation R6 "\`messages\` deleted before \`messages_fts\` (the index outlives its map)" \
  "retention::tests::the_index_row_goes_even_though_fts_map_cascades" \
  "perl -0777 -i -pe 's/    let fts_rows_removed = tx\\.execute\\(/    let messages_removed = tx.execute(\&format!(\"DELETE FROM messages WHERE id IN ({ids})\"), [])?;\\n    let fts_rows_removed = tx.execute(/ or die q(R6)' $LIB"

# R7 — the FTS delete is dropped altogether. Separate row from R6 because R6 is
# about ORDER and this is about PRESENCE, and the migration that made the
# statement legal at all (0005) is what a future refactor would most plausibly
# revert.
run_perturbation R7 "The \`messages_fts\` delete is dropped" \
  "retention::tests::collecting_a_message_removes_its_indexed_text" \
  "perl -0777 -i -pe 's/WHERE message_id IN \(\{ids\}\)\)\"/WHERE message_id IN (-1))\"/ or die q(R7)' $LIB"

# R8 — the thread rollup is not recomputed, so `unread_count` keeps counting
# deleted mail. This is `perturb-sync` R2's defect arriving by a second route:
# a bold thread beside a list with nothing unread in it.
run_perturbation R8 "Thread rollups are not recomputed after a deletion" \
  "retention::tests::the_thread_rollup_stops_counting_a_collected_message" \
  "perl -0777 -i -pe 's/let threads_recounted = recount_threads\(&tx, &threads\)\?;/let threads_recounted = 0;/ or die q(R8)' $LIB"

# R9 — `last_date` is left out of the recompute while everything else in it is
# kept. ⚠ The row exists because this is the column that would have been
# forgotten: 06 §3.2 indexes it and 03 orders the list by it, so the symptom is
# a thread pinned to the top of the mailbox and looks like a UI bug.
run_perturbation R9 "\`last_date\` is left out of the thread recompute" \
  "retention::tests::a_collected_newest_message_stops_dragging_its_thread_to_the_top" \
  "perl -0777 -i -pe 's/                 last_date     = coalesce\(\n.*?\n.*?\n                                   last_date\)/                 last_date     = last_date/s or die q(R9)' $LIB"

# R10 — ⚠⚠ `threads.root_message_id` HAS NO FOREIGN KEY. Skip the repair and a
# thread points at an id that is not there, with no constraint to trip and no
# cascade to notice.
run_perturbation R10 "A collected root leaves \`threads.root_message_id\` dangling" \
  "retention::tests::a_thread_whose_root_was_collected_is_repointed_not_left_dangling" \
  "perl -0777 -i -pe 's/let roots_repaired = repair_roots\(&tx, &threads\)\?;/let roots_repaired = 0;/ or die q(R10)' $LIB"

# R11 — the repair stops asking whether the root actually went and rewrites
# every thread in the batch. 03's list takes a thread's subject from its root,
# so this renames threads because an unrelated message was collected.
run_perturbation R11 "The root repair rewrites intact roots too" \
  "retention::tests::a_thread_whose_root_survived_keeps_it" \
  "perl -0777 -i -pe 's/                AND root_message_id IS NOT NULL\n                AND NOT EXISTS \(SELECT 1 FROM messages WHERE id = threads\.root_message_id\)\"/\"/ or die q(R11)' $LIB"

# R12 — empty threads are left behind. The same unbounded growth this whole
# module exists to stop, one level up, and invisible for the same reason.
run_perturbation R12 "A thread that lost every message is kept" \
  "retention::tests::a_thread_that_loses_every_message_is_removed" \
  "perl -0777 -i -pe 's/              WHERE id IN \(\{\}\) AND message_count = 0\",/              WHERE id IN ({}) AND message_count = -1\",/ or die q(R12)' $LIB"

# R13 — the empty-thread delete stops checking the count and takes every thread
# the batch touched, including ones that still hold mail. Paired with R12 the
# way R3 is with R4: the "leaves too much" and "removes too much" halves of one
# statement need one row each.
run_perturbation R13 "The empty-thread delete drops its count check" \
  "retention::tests::a_thread_that_keeps_a_message_is_not_removed" \
  "perl -0777 -i -pe 's/              WHERE id IN \(\{\}\) AND message_count = 0\",/              WHERE id IN ({})\",/ or die q(R13)' $LIB"

# --- 06 §4's snapshot retention ---------------------------------------------

# R14 — the age check goes, so a snapshot is removed as soon as it is seen.
# 06 §4's seven days are what make a destructive migration recoverable; without
# them the rule writes a backup and deletes it before anyone could use it.
run_perturbation R14 "Snapshots are swept regardless of age" \
  "retention::tests::a_snapshot_older_than_seven_days" \
  "perl -0777 -i -pe 's/        if mtime > cutoff \{\n            continue;\n        \}/        if false {\n            continue;\n        }/ or die q(R14)' $LIB"

# R15 — ⚠⚠ THE ONE THAT DESTROYS THE STORE. Match on the prefix alone, without
# requiring `.pre-NNNN`. `store.db-wal` and `store.db-shm` share that prefix and
# ARE the live database.
run_perturbation R15 "The snapshot sweep matches on the prefix alone" \
  "retention::tests::the_sweep_never_touches_the_database_or_its_sidecars" \
  "perl -0777 -i -pe 's/        let Some\(v\) = rest\.strip_prefix\(\"\.pre-\"\) else \{\n            continue;\n        \};/        let v = rest.strip_prefix(\".pre-\").unwrap_or(\"0\");/ or die q(R15)' $LIB"

# R16 — the version is no longer required to be numeric, so a file a user
# renamed by hand is swept. Weaker than R15 and kept separate for that reason:
# it is the half of the guard that R15 does not exercise.
run_perturbation R16 "A non-numeric \`.pre-\` suffix is swept anyway" \
  "retention::tests::the_sweep_never_touches_the_database_or_its_sidecars" \
  "perl -0777 -i -pe 's/        if v\.is_empty\(\) \|\| !v\.bytes\(\)\.all\(\|b\| b\.is_ascii_digit\(\)\) \{\n            continue;\n        \}/        if false {\n            continue;\n        }/ or die q(R16)' $LIB"

echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
[ "$fail" -eq 0 ]
