#!/usr/bin/env bash
# Perturbation harness for the blob store — `lm-blob`, 06 §1.
#
# Break the thing deliberately, run the check that is supposed to be watching
# it, and require that check to go RED.
#
# WHY THIS SUBSYSTEM NEEDS IT. Every failure here is SILENT. A sweep that
# deletes a referenced blob leaves a store that looks perfect and a reading
# pane that is empty; a `put` that skips the mtime touch loses a race that only
# happens under a particular history; a hash computed over the wrong bytes
# produces a file that exists, is correctly named for its contents, and is the
# wrong part. None of these raises an error, and the two that involve the sweep
# only present hours later.
#
# ⚠️ EXIT CODE ALONE IS NOT ENOUGH. Every row requires `0 passed; 1 failed` —
# proving the crate still COMPILED and the named test RAN and FAILED — and a
# specific message. A filter matching no test is its own verdict, because a
# renamed test is not a control that failed to fire.
#
# ⚠️ AND A NO-OP MUTATION IS INDISTINGUISHABLE FROM A CONTROL THAT DID NOT FIRE.
# `row` `cmp`s the file after mutating and calls an unchanged file a harness
# bug. That happened four times in session 8 before it was checked.
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-blob.sh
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
#     bash packaging/harness-run.sh perturb-blob
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-blob
export PATH=/root/.cargo/bin:$PATH

SRC=crates/lm-blob/src/lib.rs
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
  out=$(timeout 180 cargo test -p lm-blob 2>&1)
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
  out=$(timeout "$LIMIT" cargo test -p lm-blob "$filter" 2>&1)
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

# --- the two the spec itself gets wrong ------------------------------------

# ⚠⚠ 06 §1 words the refcount as "row count in message_parts". raw_blob lives on
# `messages`. Implemented exactly as specified, this deletes every retained
# RFC822 source 24 hours after it is written.
row B1 "the refcount is message_parts alone, as 06 §1 words it" \
  a_raw_blob_referenced_only_from_messages_survives_the_sweep \
  'swept a referenced raw source' \
  's/        "SELECT blob_hash FROM message_parts WHERE blob_hash IS NOT NULL\n         UNION\n         SELECT raw_blob FROM messages WHERE raw_blob IS NOT NULL",/        "SELECT blob_hash FROM message_parts WHERE blob_hash IS NOT NULL",/'

# ⚠⚠ The dedup that walks through the 24-hour delay. Returning early on a hit
# leaves the FIRST write mtime, so a blob stored long ago and since dereferenced
# is old and unreferenced at the moment an uncommitted insert points at it.
row B2 "a dedup hit returns without touching mtime" \
  sweep_will_not_delete_a_blob_a_dedup_hit_just_refreshed \
  'is not touching mtime on a dedup hit' \
  's/        if path\.exists\(\) \{\n            touch\(&path\)\?;\n            return Ok\(hash\);\n        \}/        if path.exists() { return Ok(hash); }/'

# --- the delay itself -------------------------------------------------------

# ⚠ The delay is a correctness bound, not a tuning knob. Zero means the sweep
# can run between a blob being written and its row being committed.
row B3 "the sweep has no minimum age" \
  the_sweep_removes_only_what_is_unreferenced_and_old \
  'the 24-hour delay is not holding' \
  's/pub const SWEEP_MIN_AGE: Duration = Duration::from_secs\(24 \* 60 \* 60\);/pub const SWEEP_MIN_AGE: Duration = Duration::from_secs(0);/'

# ⚠ The comparison inverted. Sweeps exactly the blobs it must not.
row B4 "the age comparison is inverted" \
  the_sweep_removes_only_what_is_unreferenced_and_old \
  'the 24-hour delay is not holding' \
  's/            if mtime > cutoff \{/            if mtime < cutoff {/'

# --- what may become a path -------------------------------------------------

# ⚠ blob_hash is a TEXT column. A traversal in it must not become a path.
row B5 "any non-empty string may be turned into a blob path" \
  a_hash_that_is_not_a_hash_never_becomes_a_path \
  'must not resolve to a path' \
  's/    let ok = hash\.len\(\) == 64\n.*?\n.*?\n.*?contains\(&b\)\);/    let ok = !hash.is_empty();/s'

# ⚠ Uppercase hex is the same digest spelled differently. Accepting both means
# one blob under two names, and dedup silently doubles.
row B6 "uppercase hex is accepted as well as lowercase" \
  a_hash_that_is_not_a_hash_never_becomes_a_path \
  'must not resolve to a path' \
  's/is_ascii_digit\(\)/is_ascii_hexdigit()/'

# --- the name is a claim about the contents ---------------------------------

# ⚠ Without the verify, a corrupted or substituted file is served as though it
# were the part that was parsed and sized. A wrong body is worse than none.
row B7 "a blob is returned without checking it hashes to its name" \
  a_blob_whose_contents_changed_is_refused_rather_than_returned \
  'assertion' \
  's/        if blake3::hash\(&bytes\)\.to_hex\(\)\.as_str\(\) != hash \{/        if false {/'

# --- what the sweep is allowed to delete ------------------------------------

# ⚠ A sweep that deletes what it cannot explain eventually deletes something
# that mattered. The blob root is a directory on a user'"'"'s disk.
row B8 "files whose names are not hashes are swept too" \
  the_sweep_never_deletes_a_file_it_cannot_explain \
  'assertion' \
  's/            if fanout\(&self\.root, &name\)\.is_err\(\) \{\n                report\.unrecognised \+= 1;\n                continue;\n            \}//'

# ⚠⚠ THERE IS NO ROW FOR THE `tmp/` SKIP, and its absence is the finding.
# Written as B9, it scored STILL GREEN — so the guard was checked by removing
# it, and `the_scratch_directory_is_not_swept` stayed green. `walk` requires TWO
# directory levels before it looks at a file and `tmp/` holds files directly, so
# its contents are already unreachable. The skip is defence against a future
# walk, not against anything today; `lib.rs` now says so, and a row asserting a
# control that cannot fail would have been the opposite of this harness's point.

# --- durability -------------------------------------------------------------

# ⚠ NOT "no fsync" — that is unobservable in-process, and a row claiming to test
# it would be a row testing something else under a better-sounding name. What
# this perturbs is the property fsync + rename exists to protect: that a file
# under a blob name holds the bytes that name is the hash of. Content addressing
# turns a violation from "missing" into "lying", which is why `get` verifies.
row B9 "the file under a blob's name does not hash to it" \
  the_hash_is_blake3_of_the_bytes_and_the_path_is_the_spec_fanout \
  'Corrupt' \
  's/            f\.sync_all\(\)\.map_err\(\|e\| io\(&tmp, e\)\)\?;/            f.sync_all().map_err(|e| io(\&tmp, e))?;\n            std::fs::write(\&tmp, b"not the bytes").map_err(|e| io(\&tmp, e))?;/'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
