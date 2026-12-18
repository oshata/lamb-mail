#!/usr/bin/env bash
# Perturbation harness for message ingest, migration 0002, and the recompute.
#
# For each row: break the thing deliberately, run the check that is supposed to
# be watching it, and require that check to go RED. A check that stays green
# against broken code is not a check.
#
# WHY THIS EXISTS FOR THIS CODE IN PARTICULAR. Everything here fails quietly.
# A membership row written without its denormalised columns inserts fine,
# satisfies every foreign key, and produces a mailbox list ordered as NULL —
# which reads as missing mail. A key written into the inactive slot is invisible
# to the ordering. A recompute that flips before it has filled shows the user a
# list sorted in an order their alphabet does not produce. None of these throws.
#
# ⚠️ EXIT CODE ALONE IS NOT ENOUGH, and session 5 paid for that lesson twice:
# two of eight perturbations in `perturb-probes.sh` died for unrelated reasons
# and both exited non-zero, so an exit-code-only harness scored two broken
# perturbations as working controls. Every row here therefore requires
#
#   * `0 passed; 1 failed` — proving the crate still COMPILED and the named
#     test actually RAN and FAILED, rather than the build breaking, and
#   * a specific message from the assertion that was supposed to fire.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-ingest.sh
#
# It edits two files IN PLACE and restores them on exit, including on Ctrl-C.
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
#     bash packaging/harness-run.sh perturb-ingest
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-ingest
export PATH=/root/.cargo/bin:$PATH

ING=crates/lm-ingest/src/lib.rs
STORE=crates/lm-store/src/lib.rs
SQL=crates/lm-store/migrations/0002_message_ordering.sql

for f in "$ING" "$STORE" "$SQL"; do
  [ -f "$f" ] || { echo "FAIL: $f not found — run from the repo root"; exit 1; }
done

BAK=$(mktemp -d)
cp "$ING" "$BAK/ing"; cp "$STORE" "$BAK/store"; cp "$SQL" "$BAK/sql"
restore() { cp "$BAK/ing" "$ING"; cp "$BAK/store" "$STORE"; cp "$BAK/sql" "$SQL"; }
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
LIMIT=300

pass=0; fail=0

# BASELINE. Without it, code broken for its own reasons makes every row below
# look like a firing control — `perturb-probes.sh` learned this the hard way.
baseline() {
  local out
  out=$(cargo test -p lm-ingest -p lm-store 2>&1)
  if echo "$out" | grep -q "0 failed" && ! echo "$out" | grep -q "FAILED"; then
    local n
    n=$(echo "$out" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' | awk '{t+=$1} END {print t}')
    echo "| BASE | unperturbed, both crates green | — | $n passed ✓ |"
    pass=$((pass+1))
  else
    echo "| BASE | unperturbed, both crates green | — | **HARNESS BUG — already red** |"
    echo "$out" | grep -E "^error|FAILED|panicked" | head -5 | sed 's/^/      /'
    fail=$((fail+1))
  fi
}

# row <id> <file-var> <description> <crate> <test-filter> <expected-message> <perl-mutation>
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" file="$2" desc="$3" crate="$4" filter="$5" expect="$6" mut="$7"
  restore
  perl -0777 -i -pe "$mut" "$file"
  if cmp -s "$file" "$BAK/$(basename_key "$file")"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$ING"; return
  fi

  local out rc
  out=$(timeout "$LIMIT" cargo test -p "$crate" "$filter" 2>&1)
  rc=$?

  # ⚠ A filter that matches NOTHING is a harness bug, not a control that failed
  # to fire. Ported from `perturb-mime.sh`, where a renamed test made a row
  # match no test and the old scoring named the wrong cause.
  if echo "$out" | grep -q "0 passed; 0 failed"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$ING"; return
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
      integrity_empty_row "$ING" ;;
    *"FILTER MATCHED NO TEST"*) integrity_empty_row "$ING" ;;
  esac
}

basename_key() {
  case "$1" in
    *lm-ingest*) echo ing ;;
    *migrations*) echo sql ;;
    *) echo store ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- sub-decision 1: sender_display and the security fact under it ---------

row P1 "$ING" "sender_display always takes the address" lm-ingest \
  sender_display_prefers_the_name_and_falls_back_to_the_address \
  'left: "a@e.example"' \
  's/        Some\(n\) if !n\.is_empty\(\) => n\.to_string\(\),/        Some(n) if false => n.to_string(),/'

row P2 "$ING" "a whitespace-only name counts as a display name" lm-ingest \
  sender_display_prefers_the_name_and_falls_back_to_the_address \
  'left: "   "' \
  's/    match sender_name\.map\(str::trim\) \{/    match sender_name.map(|s| s) {/'

# ⚠ 03 §272: "was there a display name at all?" is a SECURITY fact. The collapse
# must not be destructive, and the destructive version is the tempting one.
row P3 "$ING" "the collapse overwrites the faithful sender_name" lm-ingest \
  the_collapse_does_not_overwrite_the_faithful_header_fields \
  'a NULL display name was invented from the address' \
  's/                    m\.sender_name,\n                    m\.sender_addr,\n                    display,/                    Some(display.clone()),\n                    m.sender_addr,\n                    display,/'

# --- the residual: ingest before the UI has ever run -----------------------

row P4 "$ING" "ingest invents a locale when there is no stamp" lm-ingest \
  ingest_without_a_stamp_writes_null_keys_rather_than_guessing_a_locale \
  'an ingestor invented a collation' \
  's/            None => Ok\(Ingestor \{\n                collator: None,\n                slot: None,\n            \}\),/            None => Ok(Ingestor {\n                collator: Some(Collator::open("en-US")?),\n                slot: Some(Slot::A),\n            }),/'

# --- invariant 3: the active slot ------------------------------------------

row P5 "$ING" "ingest writes the INACTIVE slot" lm-ingest \
  ingest_writes_the_slot_the_stamp_names_and_leaves_the_other_null \
  'the live slot was left empty' \
  's/                Some\(Slot::A\) => \(key, None\),\n                Some\(Slot::B\) => \(None, key\),/                Some(Slot::A) => (None, key),\n                Some(Slot::B) => (key, None),/'

# --- invariant 2: the denormalisation --------------------------------------

# The plain INSERT a future caller will reach for. It succeeds, satisfies every
# foreign key, and orders the mailbox-filtered list as NULL.
row P6 "$ING" "membership rows drop their ordering columns" lm-ingest \
  adding_a_message_to_a_mailbox_carries_the_ordering_columns \
  'DenormalisationDrifted { column: "sender_display", rows: 2 }' \
  's/        "INSERT INTO message_mailboxes\n           \(message_id, mailbox_id, sender_sort_key_a, sender_sort_key_b,\n            sender_display, date_received\)\n         SELECT \?1, \?2, m\.sender_sort_key_a, m\.sender_sort_key_b,\n                m\.sender_display, m\.date_received\n           FROM messages m WHERE m\.id = \?1",/        "INSERT INTO message_mailboxes (message_id, mailbox_id)\n         SELECT ?1, ?2 FROM messages m WHERE m.id = ?1",/'

row P7 "$ING" "insert_membership stops noticing a missing parent" lm-ingest \
  a_message_with_no_parent_cannot_be_added_to_a_mailbox \
  'called `Result::unwrap_err()` on an `Ok` value: ()' \
  's/    if n == 0 \{/    if false \{ let _ = n;/'

# --- verify: the controls for the controls ---------------------------------

row P8 "$ING" "verify's ICU comparison always agrees" lm-ingest \
  a_key_that_is_not_icu_of_its_display_name_is_caught \
  'verify missed a key that no longer matches its display name' \
  's/        if collator\.sort_key\(&display\) != key \{/        if false { let _ = (\&collator, \&display, \&key);/'

row P9 "$ING" "verify stops comparing the denormalised columns" lm-ingest \
  the_obvious_wrong_membership_insert_is_caught \
  'verify missed a drifted denormalisation' \
  's/        if rows > 0 \{\n            out\.push\(Violation::DenormalisationDrifted \{ column, rows \}\);\n        \}/        if false {\n            out.push(Violation::DenormalisationDrifted { column, rows });\n        }/'

row P10 "$ING" "verify stops checking the live slot is populated" lm-ingest \
  the_obvious_wrong_membership_insert_is_caught \
  'verify missed a row with no key in the live slot' \
  's/        if rows > 0 \{\n            out\.push\(Violation::MissingKeyInActiveSlot \{ table: name, rows \}\);\n        \}/        if false {\n            out.push(Violation::MissingKeyInActiveSlot { table: name, rows });\n        }/'

# --- the recompute ---------------------------------------------------------

# The whole two-slot design in one line: fill the slot the reader is reading.
row P11 "$ING" "the recompute fills the LIVE slot instead of the spare" lm-ingest \
  a_reader_mid_recompute_sees_the_old_order_intact \
  'the live ordering changed under a reader mid-recompute' \
  's/        let collator = Collator::open\("sv"\)\.unwrap\(\);\n        fill\(s\.conn\(\), &collator, Slot::B, DEFAULT_CHUNK_ROWS\)\.unwrap\(\);/        let collator = Collator::open("sv").unwrap();\n        fill(s.conn(), \&collator, Slot::A, DEFAULT_CHUNK_ROWS).unwrap();/'

# ⚠ THE ONLY THING THAT SHOWS `publish` CALLS ITS GUARD. The guard cannot fire
# through any reachable path — the sweep repairs every state the crate can
# produce — so without this row it is an assertion nobody has ever seen fire.
row P12 "$ING" "the publish sweep is removed — the guard must refuse" lm-ingest \
  a_message_ingested_behind_the_cursor_is_swept_up_by_the_publish \
  'WouldPublishNullKeys { messages: 1, mailboxes: 2 }' \
  's/    let stragglers: Vec<\(i64, String\)> = \{/    let stragglers: Vec<(i64, String)> = if true { Vec::new() } else {/'

row P13 "$ING" "a chunked fill stops after the first chunk" lm-ingest \
  a_one_row_chunk_produces_the_same_result_as_one_pass \
  'assertion `left == right` failed' \
  's/    \}\n\n    \/\/ Phase 2/        break;\n    }\n\n    \/\/ Phase 2/'

row P14 "$ING" "the stamp ignores the ICU version" lm-ingest \
  the_first_stamp_fills_the_active_slot_and_leaves_the_store_consistent \
  'ICU version is part of the key' \
  's/        self\.locale == locale && self\.icu_version == icu_version/        self.locale == locale/'

# --- migration 0002 --------------------------------------------------------

# The defect 06 §3 names in a warning: an index whose NAME promises an ordering
# its DEFINITION cannot supply. Nothing could tell before this check existed.
row P15 "$SQL" "the ordering index reverts to mailbox_id alone" lm-store \
  ordering_a_mailbox_by_date_uses_an_index_rather_than_a_sort \
  'the mailbox is being sorted, not walked' \
  's/CREATE INDEX idx_mm_mailbox_date    ON message_mailboxes\(mailbox_id, date_received, message_id\);/CREATE INDEX idx_mm_mailbox_date    ON message_mailboxes(mailbox_id);/'

row P16 "$SQL" "the sender index loses its leading mailbox_id" lm-store \
  ordering_a_mailbox_by_sender_uses_an_index_rather_than_a_sort \
  'is being sorted, not walked' \
  's/CREATE INDEX idx_mm_sender_a        ON message_mailboxes\(mailbox_id, sender_sort_key_a,\n                                                         sender_display, message_id\);/CREATE INDEX idx_mm_sender_a        ON message_mailboxes(sender_sort_key_a,\n                                                         sender_display, message_id);/'

# The ALTER TABLE shortcut this migration exists to avoid, in one line: a
# DEFAULT that lets an INSERT omit the display name the key is built from.
row P17 "$SQL" "sender_display gains a DEFAULT ''" lm-store \
  sender_display_cannot_be_omitted \
  'called `Result::unwrap_err()` on an `Ok` value: 1' \
  "s/  sender_display    TEXT NOT NULL,        -- sender_name/  sender_display    TEXT NOT NULL DEFAULT '', -- sender_name/"

row P18 "$SQL" "0002 drops two tables without checking they are empty" lm-store \
  the_0002_guard_refuses_a_non_empty_messages_table \
  '0002 ran over a non-empty messages table' \
  's/INSERT INTO _0002_guard SELECT count\(\*\) FROM messages;\nINSERT INTO _0002_guard SELECT count\(\*\) FROM message_mailboxes;/INSERT INTO _0002_guard SELECT 0;/'

# --- the bridge from lm-mime -----------------------------------------------

# ⚠⚠ THE SORTING-SECURITY PROPERTY. date_received is the SERVER's clock. Taking
# the header for it lets a sender choose where their mail lands in a
# date-ordered list.
row P19 "$ING" "date_received is taken from the Date: header" lm-ingest \
  date_received_comes_from_the_server_and_never_from_the_header \
  'the header overrode the server' \
  's/        date_received: delivery\.date_received,/        date_received: msg.headers.get("date").and_then(|h| lm_mime::parse_date(\&h.value)).unwrap_or(delivery.date_received),/'

# 03 §272 across the seam.
row P20 "$ING" "the bridge fills a missing display name from the address" lm-ingest \
  the_bridge_does_not_collapse_the_display_name_into_the_address \
  'assertion' \
  's/        sender_name: first\.name,/        sender_name: first.name.or_else(|| first.addr.clone()),/'

row P21 "$ING" "base subjects are stored unnormalised" lm-ingest \
  raw_rfc822_bytes_reach_the_list_query_in_the_right_order \
  'assertion' \
  's/    let base = subject\.as_deref\(\)\.map\(lm_mime::base_subject\);/    let base = subject.clone();/'

row P22 "$ING" "an absent display name becomes an empty string in JSON" lm-ingest \
  address_lists_are_json_with_null_rather_than_empty_names \
  'an empty name is not null' \
  's/                "name": a\.name,/                "name": a.name.clone().unwrap_or_default(),/'

row P23 "$ING" "every parse is recorded as complete" lm-ingest \
  a_truncated_parse_is_recorded_as_partial \
  'assertion' \
  's/    if quirks\.0 & TRUNCATING != 0 \{/    if false {/'

row P24 "$ING" "parse quirks never reach the row" lm-ingest \
  parse_quirks_reach_the_stored_row \
  'no BARE_LF in the stored row' \
  's/        quirks: i64::from\(quirks\.0\),/        quirks: 0,/'

# ⚠ The text-part PREFERENCE lives in `lm-mime`, so its control is
# `perturb-mime.sh` P40. What this row covers is the bridge's own step: the
# preview is a collapsed, character-counted extract, not the raw body.
row P25 "$ING" "the preview is the raw body rather than an extract" lm-ingest \
  a_multipart_message_yields_parts_a_preview_and_an_attachment_flag \
  'assertion' \
  's/        preview: body_text\.as_deref\(\)\.map\(\|t\| lm_mime::preview\(t, 200\)\),/        preview: body_text.clone(),/'

row P26 "$ING" "the parsed body never reaches the search index" lm-ingest \
  raw_rfc822_bytes_reach_the_list_query_in_the_right_order \
  'the parsed body never reached FTS' \
  's/            \(Some\(decoded\.text\.clone\(\)\), Some\(decoded\.text\)\)/            (Some(decoded.text), None)/'

# --- threading against the store, 04 §5 ------------------------------------

# ⚠⚠ Threading a SUBSET splits threads. A reply arriving alone that references a
# stored conversation must be threaded WITH that conversation, or the user sees
# the reply go missing into a second thread.
row P27 "$ING" "the threading closure is not expanded" lm-ingest \
  a_reply_arriving_alone_joins_the_thread_already_stored \
  'the late reply started its own thread' \
  's/pub fn threading_closure\(conn: &Connection, ids: &\[i64\]\) -> Result<Vec<i64>, IngestError> \{/pub fn threading_closure(conn: \&Connection, ids: \&[i64]) -> Result<Vec<i64>, IngestError> {\n    if true { let _ = conn; return Ok(ids.to_vec()); }/'

# ⚠ `messages.thread_id` is a plain REFERENCES with no ON DELETE, and lm-store
# sets AND verifies foreign_keys=ON — so the order of these statements is not a
# style question. The first version deleted first and only ever ran against
# messages with no thread yet.
row P28 "$ING" "threads are deleted before the messages let go of them" lm-ingest \
  a_reply_arriving_alone_joins_the_thread_already_stored \
  'FOREIGN KEY constraint failed' \
  's/    tx\.execute\(\n        &format!\("UPDATE messages SET thread_id = NULL WHERE id IN \(\{list\}\)"\),\n        \[\],\n    \)\?;//'

# ⚠ The pattern below was re-anchored 2026-08-19: adding `store_bodies` and
# `raw_blob` to this crate pushed the `format!` past rustfmt's width and it
# reflowed onto four lines. The row scored "mutation did not apply", which is
# the `cmp` guard doing its job — a reflowed target reads exactly like a
# control that did not fire, and without that check it would have scored green.
row P29 "$ING" "old thread rows are left behind" lm-ingest \
  a_reply_arriving_alone_joins_the_thread_already_stored \
  're-threading left an orphan thread row' \
  's/        tx\.execute\(\n            &format!\(\n                "DELETE FROM threads WHERE id IN \(\{\}\)",\n                id_list\(&old_threads\)\n            \),\n            \[\],\n        \)\?;//'

row P30 "$ING" "angle brackets survive into the reference list" lm-ingest \
  summaries_unwrap_message_ids_and_collect_participants \
  'angle brackets survived into the reference list' \
  's/    s\.trim\(\)\.trim_matches\(\[.<., .>.\]\)\.to_string\(\)/    s.trim().to_string()/'

# --- migration 0006: what the search index is given for To and Cc -----------

# ⚠⚠ THE SECOND DEFECT 0006 FIXED, PUT BACK. `messages.to_addrs` is JSON, and
# the index was given that string LITERALLY — `unicode61` drops the punctuation
# and keeps the words, so `name` and `addr` became tokens on every message with
# any recipient, and `null` on every one whose recipient had no display name.
# ❗ Nothing errors and nothing looks wrong: searches return MORE mail, which is
# the direction a user reads as a fuzzy match rather than as a bug.
# ⚠ 03 §272 makes "was there a display name at all?" a security fact, and the
# old column published it as a common surname.
row P31 "$ING" "the raw address JSON reaches the search index" lm-ingest \
  addresses_render_as_display_and_address_never_as_json \
  'assertion `left == right` failed' \
  's/        if addr != display \{\n            push\(addr\);\n        \}\n    \}\n    out\n\}/        if addr != display {\n            push(addr);\n        }\n    }\n    let _ = out;\n    raw.to_string()\n}/'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
