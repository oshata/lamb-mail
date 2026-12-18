#!/usr/bin/env bash
# Perturbation harness for threading — `lm-thread`, 04 §5.
#
# Break the thing deliberately, run the check that is supposed to be watching
# it, and require that check to go RED.
#
# WHY THIS ALGORITHM NEEDS IT. Threading has one step that can be WRONG rather
# than merely incomplete: subject grouping (04 §5 rule 3) is the only step that
# merges conversations which never referenced each other. Ungated, it turns
# "Re: Hi" from thirty strangers into one thread — and the user sees a mailbox
# that has silently eaten their mail into somebody else's conversation. Every
# other step follows `References`, which a sender had to have written.
#
# ⚠️ EXIT CODE ALONE IS NOT ENOUGH. Every row requires `0 passed; 1 failed` —
# proving the crate still COMPILED and the named test RAN and FAILED — and a
# specific message. A filter matching no test is its own verdict, because a
# renamed test is not a control that failed to fire.
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-thread.sh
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
#     bash packaging/harness-run.sh perturb-thread
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-thread
export PATH=/root/.cargo/bin:$PATH

SRC=crates/lm-thread/src/lib.rs
[ -f "$SRC" ] || { echo "FAIL: $SRC not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp "$SRC" "$BAK/lib.rs"
restore() { cp "$BAK/lib.rs" "$SRC"; }
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"
# ⚠⚠ The row scorer, adopted 2026-09-09 — see lib/verdict.sh. This file
# already required the named reason; what it gained is the ability to tell a
# HUNG run from a green one.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"
# ⚠ ONE literal for the clock and the message that reports it.
LIMIT=180

pass=0; fail=0

baseline() {
  local out
  out=$(timeout 180 cargo test -p lm-thread 2>&1)
  if echo "$out" | grep -q "0 failed" && ! echo "$out" | grep -q "FAILED"; then
    local n
    n=$(echo "$out" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' | awk '{t+=$1} END {print t}')
    echo "| BASE | unperturbed | — | $n passed ✓ |"
    pass=$((pass+1))
  else
    echo "| BASE | unperturbed | — | **HARNESS BUG — already red** |"
    echo "$out" | grep -E "^error|FAILED|panicked" | head -5 | sed 's/^/      /'
    fail=$((fail+1))
  fi
}

row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" expect="$4" mut="$5"
  restore
  perl -0777 -i -pe "$mut" "$SRC"
  if cmp -s "$SRC" "$BAK/lib.rs"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$SRC"; return
  fi
  local out rc
  out=$(timeout "$LIMIT" cargo test -p lm-thread "$filter" 2>&1)
  rc=$?
  if echo "$out" | grep -q "0 passed; 0 failed"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$SRC"; return
  fi
  # ⚠⚠ SCORED BY lib/verdict.sh SINCE 2026-09-09. What this file already did
  # well — requiring the named assertion's TEXT, not merely a red — is now the
  # scorer's `expect-string`. What it could not do is tell a HUNG run from a
  # green one: `timeout` prints no result line, so the old chain fell through
  # every branch to **STILL GREEN ✗** — a loud failure with the wrong cause,
  # which is the class this migration closes.
  #
  # ⚠ ONE DELIBERATE LOOSENING, STATED RATHER THAN SLIPPED IN. The old test was
  # exactly `0 passed; 1 failed` — a proxy for "the crate compiled and only the
  # named test ran", and WRONG for any filter selecting more than one test
  # (`perturb-store`'s P1 legitimately reports `6 passed, 1 failed`). The scorer
  # requires a failure AND the named text, which is the assertion this was
  # always reaching for.
  local cell
  if cell=$(perturb_verdict "$rc" "$LIMIT" RED "$out" "$expect"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"

  # ⚠ Context for the cells a reader cannot act on without it. From the function
  # body, never a subshell — lib/integrity.sh says why.
  case "$cell" in
    *"WRONG REASON"*) echo "$out" | grep -A3 "panicked at" | head -6 | sed 's/^/      /' ;;
    *"DID NOT COMPILE"*)
      echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
      integrity_empty_row "$SRC" ;;
    *"FILTER MATCHED NO TEST"*) integrity_empty_row "$SRC" ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- rule 1: the reference graph -------------------------------------------

row P1 "References is never consulted" \
  a_reply_chain_threads_through_references \
  'assertion' \
  's/            if let Some\(&j\) = by_msgid\.get\(r\.as_str\(\)\) \{\n                uf\.union\(i, j\);\n                linked = true;\n            \}/            let _ = r;/'

# ⚠ A list that rewrote In-Reply-To must not split a thread References holds.
row P2 "In-Reply-To is used even when References already linked" \
  references_wins_over_a_rewritten_in_reply_to \
  'References did not win over the rewritten In-Reply-To' \
  's/        if !linked \{/        if true { let _ = linked;/'

row P3 "a duplicated Message-ID resolves to the last occurrence" \
  a_duplicated_message_id_resolves_to_the_first_occurrence \
  'the reference resolved to the LAST duplicate' \
  's/            by_msgid\.entry\(id\)\.or_insert\(i\);/            by_msgid.insert(id, i);/'

# --- rule 3: the gates that stop subject grouping being a disaster ----------

# ⚠⚠ THE ONE THAT MATTERS. Ungated, "Re: Hi" from thirty strangers is one thread.
row P4 "the participant gate is removed" \
  thirty_strangers_replying_to_hi_do_not_become_one_thread \
  'the subject gate did not hold' \
  's/        if !shares_participant\(&ra\.participants, &rb\.participants\) \{\n            continue;\n        \}//'

row P5 "the 90-day window is removed" \
  the_same_subject_outside_the_ninety_day_window_does_not_group \
  'assertion' \
  's/        if \(ra\.newest - rb\.newest\)\.abs\(\) > SUBJECT_WINDOW_SECS\n            && \(ra\.oldest - rb\.oldest\)\.abs\(\) > SUBJECT_WINDOW_SECS\n        \{\n            continue;\n        \}//'

row P6 "messages with no base subject group together" \
  a_missing_base_subject_never_groups \
  'assertion' \
  's/        if ra\.base_subject\.is_none\(\) \|\| ra\.base_subject != rb\.base_subject \{/        if ra.base_subject != rb.base_subject {/'

# ⚠ Precedence that can be added to is not precedence.
row P7 "subject grouping may extend a server-named thread" \
  subject_grouping_does_not_extend_a_server_named_thread \
  'assertion' \
  's/        if ra\.remote_thread_id\.is_some\(\) \|\| rb\.remote_thread_id\.is_some\(\) \{\n            continue;\n        \}//'

# --- rule 4 ----------------------------------------------------------------

row P8 "the server thread id is ignored" \
  a_server_thread_id_groups_messages_that_reference_nothing \
  'assertion' \
  's/                match by_remote\.get\(t\) \{\n                    Some\(&j\) => uf\.union\(i, j\),/                match None::<\&usize> {\n                    Some(\&j) => uf.union(i, j),/'

# --- the shape of the result -----------------------------------------------

row P9 "members are not ordered oldest-first" \
  the_root_is_the_oldest_message_and_members_are_oldest_first \
  'not oldest-first' \
  's/            members\.sort_by_key\(\|&i\| \(messages\[i\]\.date, i\)\);/            members.sort_by_key(|\&i| (-messages[i].date, i));/'

row P10 "participants accumulate duplicates" \
  participants_are_deduped_across_the_thread \
  'assertion' \
  's/                    if !participants\.iter\(\)\.any\(\|q\| q == p\) \{\n                        participants\.push\(p\.clone\(\)\);\n                    \}/                    participants.push(p.clone());/'

# ⚠ A threading algorithm that shuffles between runs makes every regression test
# flap and a "the thread changed" bug impossible to bisect. This is the realistic
# version of that bug: an optimisation that only compares neighbouring roots.
# ⚠ Retargeted: `membership_does_not_depend_on_input_order` could not see this,
# because its fixture had every same-subject pair already linked by References —
# so subject grouping did no work in it at all and the mutation was invisible.
row P11 "subject grouping only compares adjacent roots" \
  subject_grouping_compares_every_pair_of_roots_not_just_neighbours \
  'non-adjacent roots were never compared' \
  's/        for b in \(a \+ 1\)\.\.roots\.len\(\) \{\n            out\.push\(\(a, b\)\);\n        \}/        if a + 1 < roots.len() { out.push((a, a + 1)); }/'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
