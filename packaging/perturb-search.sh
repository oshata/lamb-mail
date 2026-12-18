#!/usr/bin/env bash
# Perturbation harness for `lm-search` — 04 §6's query layer.
#
# ⚠⚠ WHY THIS CRATE NEEDS ONE, AND WHY IT IS OWED RATHER THAN OPTIONAL.
# `is:unread` compiles to `(m.flags & 1) = 0`. That makes this the FIFTH home
# for 06 §3.2's bitfield — after `idx_msg_unread`, `lm_ingest::thread_messages`,
# `lm_sync::reconcile::recount_threads` and `lm_store::retention` — and HANDOFF
# records that sharing it through a `pub fn` was REJECTED on architectural
# grounds, because it would invert the deliberate lm-sync/lm-store
# non-dependency. The rule it settled on is *"guarded by perturbation, not by
# construction"*, and *"a fifth home needs a row of its own"*. These are it.
#
# ❗ EVERY ROW HERE PRODUCES A SEARCH THAT WORKS. None is an error:
#
#   * a wrong flag bit returns a plausible list of the WRONG messages;
#   * bm25 weights in the wrong order rank by the wrong column, and the results
#     merely look badly chosen;
#   * DESC instead of ASC puts the WORST match first — bm25 is negative and
#     smaller is better — which reads as "search is bad", not as a bug;
#   * dropping the FTS quoting lets a user typing `AND` rewrite their own query;
#   * dropping the prefix `*` makes search find nothing until the last
#     keystroke, which is the defect THE RIG caught on 2026-08-21 while 828
#     unit tests passed, because every one of them searched for a whole word.
#
# ⚠ Mutators end in `or die`: `perl -i` renames on clean exit, so a die leaves
# the file untouched and `cmp` reports "mutation did not apply" rather than
# scoring a row against half-perturbed source.
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-search.sh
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
#     bash packaging/harness-run.sh perturb-search
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-search
export PATH=/root/.cargo/bin:$PATH

CRATE=crates/lm-search
[ -d "$CRATE/src" ] || { echo "FAIL: $CRATE not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp -a "$CRATE" "$BAK/lm-search"
restore() {
  rm -rf "$CRATE"
  cp -a "$BAK/lm-search" "$CRATE"
  find "$CRATE" -type f -exec touch {} +
}
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

pass=0; fail=0
TIMEOUT=90

baseline() {
  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-search 2>&1); rc=$?
  if [ $rc -eq 124 ]; then
    echo "| BASE | unperturbed | — | **HARNESS BUG — the suite HANGS unperturbed** |"
    fail=$((fail+1)); return
  fi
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

# row <id> <desc> <file> <filter> <expected> <perl-mutation>
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" file="$3" filter="$4" expect="$5" mut="$6"
  restore
  perl -0777 -i -pe "$mut" "$CRATE/$file"
  if cmp -s "$CRATE/$file" "$BAK/lm-search/$file"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-search "$filter" 2>&1); rc=$?

  # ⚠⚠ ONE ROW GOES RED BY HANGING AND CAN GO RED NO OTHER WAY. `wait`'s
  # timeout is the thing under test, so removing it makes the test never
  # return — an assertion cannot catch a wait that does not end. Same handling
  # `perturb-imap` gives its two unterminated-read rows, and the same shape
  # that found `lm-mime`'s infinite loop.
  if [ "$expect" = "HANG" ]; then
    if [ $rc -eq 124 ]; then
      echo "| $id | $desc | \`$filter\` | RED ✓ (hung, as it must) |"
      pass=$((pass+1))
    else
      echo "| $id | $desc | \`$filter\` | **STILL TERMINATES ✗** |"
      fail=$((fail+1))
    fi
    return
  fi

  if [ $rc -eq 124 ]; then
    echo "| $id | $desc | \`$filter\` | **HUNG — not the failure under test ✗** |"
    fail=$((fail+1)); return
  fi

  local totals totp totf
  totals=$(echo "$out" | grep -oE "[0-9]+ passed; [0-9]+ failed" \
            | awk -F"[ ;]+" "{p+=\$1; f+=\$3} END{print p+0, f+0}")
  totp=${totals%% *}; totf=${totals##* }

  if [ "$totp" = 0 ] && [ "$totf" = 0 ]; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local ran=0 said=0
  [ "$totp" = 0 ] && [ "$totf" = 1 ] && ran=1
  echo "$out" | grep -qF "$expect" && said=1

  if [ "$ran" = 1 ] && [ "$said" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | RED ✓ |"
    pass=$((pass+1))
  elif [ "$ran" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | **RED, WRONG REASON ✗** — no \"$expect\" |"
    echo "$out" | grep -A3 "panicked at" | head -6 | sed 's/^/      /'
    fail=$((fail+1))
  elif echo "$out" | grep -qE "^error(\[|:)"; then
    echo "| $id | $desc | \`$filter\` | **DID NOT COMPILE ✗** (not a control firing) |"
    echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
    fail=$((fail+1)); integrity_empty_row "$CRATE"
  else
    echo "| $id | $desc | \`$filter\` | **STILL GREEN ✗** |"
    fail=$((fail+1))
  fi
}

# ⚠ The header and `baseline` were BOTH DUPLICATED here until 2026-08-21, along
# with three lines of `perturb-oauth`'s PKCE commentary that a paste had carried
# in — the second header ran onto the end of the comment, so the file read as
# one block and the table printed two BASE rows. Harmless and shipped: an
# unperturbed run costs a minute and the row it prints is true twice.
echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- 06 §3.2's bitfield, the fifth home ------------------------------------

# ⚠⚠ Bit 0 is SEEN, the bit `idx_msg_unread` pins with `WHERE (flags & 1) = 0`.
# Off by one and every "unread" search returns read mail, plausibly.
row S1 "is:unread reads the wrong flag bit" src/compile.rs \
  the_flag_bits_are_06_3_2s \
  '(want ' \
  's/"unread" => "\(m\.flags & 1\) = 0"\.into\(\),/"unread" => "(m.flags \& 2) = 0".into(),/ or die'

# ⚠ `read` is the complement of `unread`. Inverting it is invisible in any
# single result — the list is simply the other half of the mailbox.
row S2 "is:read is inverted" src/compile.rs \
  the_flag_bits_are_06_3_2s \
  '(want ' \
  's/"read" => "\(m\.flags & 1\) != 0"\.into\(\),/"read" => "(m.flags \& 1) = 0".into(),/ or die'

# ⚠ FLAGGED is bit 2 and ANSWERED is bit 1. Swapping them makes `is:flagged`
# return replied mail, which looks like a working feature.
row S3 "is:flagged and is:replied swap bits" src/compile.rs \
  the_flag_bits_are_06_3_2s \
  '(want ' \
  's/"flagged" => "\(m\.flags & 4\) != 0"\.into\(\),/"flagged" => "(m.flags \& 2) != 0".into(),/ or die'

# --- 04 §6.1's ranking ------------------------------------------------------

# ⚠⚠ Weights are positional. Reversing them ranks by attachment text above
# subject — the results are still relevant, just ordered by the wrong column.
row S4 "the bm25 weights are in the wrong order" src/compile.rs \
  ranking_uses_04_6_1s_weights_and_sorts_best_first \
  'bm25(messages_fts' \
  's/const BM25_WEIGHTS: &str = "4\.0, 3\.0, 2\.0, 2\.0, 1\.0, 0\.5";/const BM25_WEIGHTS: \&str = "0.5, 1.0, 2.0, 2.0, 3.0, 4.0";/ or die'

# ⚠⚠ bm25() is NEGATIVE and smaller is better, so DESC puts the WORST match
# first. Nothing errors; the ranking simply appears not to work.
# ⚠ The expected message is the assertion's own, not the word "assertion". It
# was the latter, and when the check was rewritten to stop naming the weights it
# gained a message — so the row went RED, WRONG REASON. Fourth time today that a
# guess about what a failure would PRINT was wrong.
row S5 "ranking sorts worst-match first" src/compile.rs \
  ranking_uses_04_6_1s_weights_and_sorts_best_first \
  'bm25 is best-first ASC' \
  's/format!\(" ORDER BY bm25\(messages_fts, \{BM25_WEIGHTS\}\)"\)/format!(" ORDER BY bm25(messages_fts, {BM25_WEIGHTS}) DESC")/ or die'

# --- the FTS expression -----------------------------------------------------

# ⚠⚠ Without quoting, a user typing `AND`, `NOT` or `*` rewrites their own
# query, and an unbalanced `"` makes the whole expression a syntax error — so
# the search reports a failure rather than results.
row S6 "user input reaches MATCH unquoted" src/compile.rs \
  fts_syntax_typed_by_a_user_is_text_not_operators \
  'assertion' \
  's/format!\("\\"\{\}\\"\*", v\.replace\(.\"., "\\"\\""\)\)/v.to_string()/ or die'

# ⚠⚠ THE ONE THE RIG CAUGHT AND 828 TESTS DID NOT. Without the trailing `*` a
# term is an exact phrase, so `Newslet` never matches `newsletter` and search
# finds nothing until the last keystroke. 06 §3.3 configures `prefix='2 3 4'`
# for exactly this.
row S7 "a term is an exact phrase instead of a prefix" src/compile.rs \
  a_partial_word_is_a_prefix_query_so_search_works_while_typing \
  'assertion' \
  's/format!\("\\"\{\}\\"\*", v\.replace/format!("\\"{}\\"", v.replace/ or die'

# ⚠⚠ **THE PARAMETER-NUMBERING CLASS, AND IT COST A RIG SESSION.** SQLite
# numbers anonymous `?` sequentially, so a `?1` anywhere in the statement refers
# to the FIRST parameter — which is the FTS match expression whenever the query
# also has text. `account:` mixed the two, so its display-name arm compared an
# account name against `"figures"*` and could only ever match by email. Every
# unit test passed, because none combined `account:` with a text term — which is
# exactly what 03 §9's scope chip produces.
# ⚠ The row goes red as `InvalidParameterCount`, not as a wrong result, and that
# is correct: with no text term the mutated statement collapses to ONE distinct
# parameter while two are bound. It is a sharper failure than the original bug,
# which passed the count and merely compared the wrong values.
row S10 "account: mixes an anonymous ? with a numbered ?1" src/compile.rs \
  account_matches_by_display_name_even_alongside_a_text_term \
  'InvalidParameterCount' \
  's/a\.email = \? OR a\.display_name = \?/a.email = ? OR a.display_name = ?1/ or die'

# --- the split that keeps an empty index from looking like a bug ------------

# ⚠⚠ `messages_fts` is EMPTY on every store older than 2026-08-21, so routing a
# structured query through MATCH returns nothing at all — and reads as a broken
# search rather than a missing backfill.
row S8 "a structured-only query is sent through the index" src/lib.rs \
  a_structured_only_query_does_not_need_the_index \
  'assertion' \
  's/            Term::Field \{ field, \.\. \} => \!field\.is_full_text\(\),/            Term::Field { .. } => false,/ or die'

# ⚠ Only a LEADING `-` negates. Treating any hyphen as negation would invert
# the most ordinary searches in mail — well-known, mailing-list, a-b@c.
row S9 "any hyphen negates, not just a leading one" src/lib.rs \
  an_interior_hyphen_is_not_negation \
  'assertion' \
  "s/            '-' if fresh && \!quoted => \{/            '-' if !quoted => {/ or die"

# --- migration 0006: the column `to:` and `cc:` stopped sharing --------------

# ⚠⚠ THE DEFECT 0006 EXISTS TO FIX, PUT BACK. Both fields mapping to one column
# is not an error and never was: `cc:alex` returns mail Alex was only in To on,
# which reads as a search that is being generous rather than one that is wrong.
# ⚠ This row is a control on the COMPILER half only. The schema half — a column
# that does not exist — cannot fail here, because `lm-search` checks its SQL
# against a hand-copied fixture. `lm-app`'s search tests are what run the same
# compiler against a store built by the real migrations.
row S11 "to: and cc: map to one column again" src/compile.rs \
  to_and_cc_reach_different_columns \
  'a field that means what it says' \
  's/        Field::To => "to_addrs",\n        Field::Cc => "cc_addrs",/        Field::To | Field::Cc => "to_addrs",/ or die'

# ⚠⚠ THE POSITIONAL TRAP, AS A MISSING WEIGHT RATHER THAN A REORDERED ONE. S4
# reverses the weights; this DROPS one, which is what actually happens when a
# column is added and the constant is not touched. Every weight after the gap
# lands on the wrong column and the last column gets none — and `bm25()` does
# not complain about being given fewer weights than there are columns.
row S12 "a column has no bm25 weight of its own" src/compile.rs \
  there_is_one_bm25_weight_per_indexed_column \
  'every messages_fts column needs its own weight' \
  's/const BM25_WEIGHTS: &str = "4\.0, 3\.0, 2\.0, 2\.0, 1\.0, 0\.5";/const BM25_WEIGHTS: \&str = "4.0, 3.0, 2.0, 1.0, 0.5";/ or die'

# --- 03 §9's `filename:`, added 2026-08-26 --------------------------------

# ⚠⚠ A `%` IN A FILENAME IS A CHARACTER, NOT A WILDCARD, and a filename is
# attacker-controlled text out of a MIME header. Unescaped, `filename:%` stops
# meaning "files whose name contains a percent sign" and starts meaning "every
# message with any attachment" — a term that silently matches vastly more than
# it says, which is the direction that leaks mail into a view nobody asked for.
# ⚠ The pattern is BOUND either way, so this is not injection; it is the LIKE
# metacharacter class, which binding does not neutralise. `perturb-app` C7 makes
# the identical argument for a display name.
row S13 "LIKE metacharacters in a filename are not escaped" src/compile.rs \
  like_metacharacters_in_a_filename_are_escaped \
  'was not escaped' \
  's/fn like_escape\(v: &str\) -> String \{/fn like_escape(v: \&str) -> String { return v.to_string();/ or die'

# ⚠⚠ `filename:` MATCHES ROWS IN `message_parts`, NOT THE INDEX. Routing it
# through FTS returns nothing on every store older than 2026-08-21 — whose
# index is empty — so the search would silently find less and look like a bug
# in the mail rather than in the query. Same argument S8 makes for structured
# terms generally, applied to the one field that reads a third table.
row S14 "filename: claims to be a full-text field" src/lib.rs \
  filename_is_a_subquery_and_never_a_full_text_match \
  'did not become a parts subquery' \
  's/            Field::From \| Field::To \| Field::Cc \| Field::Subject \| Field::Body/            Field::From | Field::To | Field::Cc | Field::Subject | Field::Body | Field::Filename/ or die'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
