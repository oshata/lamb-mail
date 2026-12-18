#!/usr/bin/env bash
# Does `threading_closure` step 1 cost grow with STORE SIZE? — a MEASUREMENT.
#
# ⚠⚠ WHY IT EXISTS. Session 26 measured ingest as super-linear and then wrote
# down TWO causes, both wrong:
#   · reading 1 — this query, a per-batch full scan of `messages` whose
#     double-wildcard LIKE no index can serve — was DISCARDED on a false
#     premise (that bundled SQLite is compiled identically under both cargo
#     profiles; it is not, debug is -O0) and was NEVER ACTUALLY TESTED;
#   · reading 2 — Rust-side re-threading of the closure — was published and
#     then refuted by the threaded-corpus run, in the opposite direction.
# This script tests reading 1 directly instead of arguing about it.
#
# ⚠ NOT A HARNESS. No `# covers:` line: it asserts nothing and cannot go red.
# It prints numbers and a query plan.
#
# ⚠ IT TOUCHES NO `crates/` CODE. The query is pure SQL, lifted verbatim from
# crates/lm-ingest/src/lib.rs (threading_closure, step 1), so it can be timed
# against a seeded store with sqlite3 alone. Nothing here reddens a harness.
# ❗ Lifted VERBATIM is load-bearing. A paraphrased query would measure a
# question nobody asked — the failure this estate keeps finding.
#
# ⚠ Runs in the container: the binary links the container's ICU, and the store
# is written there as root.
#
# ⚠ Takes the harness lock: it builds and runs cargo against the shared tree.
#
# WHAT A RESULT MEANS
#   query time RISES with N  -> the scan is the growing term. Reading 1 stands.
#   query time FLAT with N   -> reading 1 is dead too, and neither published
#                               explanation was right.
#
# Run from the repo root, on the HOST:
#
#   bash packaging/measure-closure-query.sh 450 1500 5000
set -uo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

. "$repo/packaging/harness-lock.sh"
lm_harness_lock measure-closure-query

profile="${LM_PROFILE:-release}"
case "$profile" in
  release|debug) ;;
  *) echo "REFUSING: LM_PROFILE must be 'release' or 'debug', got '$profile'" >&2
     exit 2 ;;
esac

# ⚠ Conversation size, as in measure-ingest-scale.sh. Default 1 matches the
# corpus the super-linear curve was measured on.
threads="${LM_THREAD:-1}"
case "$threads" in
  ''|*[!0-9]*) echo "REFUSING: LM_THREAD must be a positive integer" >&2; exit 2 ;;
esac

# ⚠⚠ THE ID LIST THE CLOSURE IS ASKED ABOUT. DEFAULT `all`, AND THE FIRST
# VERSION OF THIS SCRIPT DEFAULTED TO 200, WHICH WAS WRONG AND CHANGED THE
# ANSWER BY ~2.7x.
#
# ❗ The reasoning that produced 200: "04 §2.4 chunks the envelope pass at 200
# UIDs, so a pass over N messages calls the closure N/200 times." ENVELOPE_CHUNK
# does chunk — the FETCH, in sync.rs::envelope_pass:663 — and NOTHING chunks the
# APPLY. lm_sync::apply (lib.rs:303) loops the whole pass into ONE batch, calls
# ingest ONCE, and calls threading_closure ONCE on all of its message_ids.
# seed.rs:96-121 does one sync_mailbox then one apply, and driver.rs:1038 is the
# same shape. FetchLimits caps message SIZE, not message COUNT, so nothing bounds
# a pass either.
#
# ⚠⚠ SO THE REAL CALL IS ONE QUERY WITH ALL N IDS AGAINST AN N-ROW TABLE, and
# `all` is the only default that models the product. A fixed 200 measures a call
# structure that does not exist.
# ❗ Credit where due: this was caught by another session reading the call path
# while I was arguing from ENVELOPE_CHUNK. The per-call COST was measured; the
# call COUNT was a reading, and I published it as though it were arithmetic.
#
#   LM_BATCH=all  (default) — one call, every id: what the product does
#   LM_BATCH=200            — the counterfactual I wrongly assumed. Kept so the
#                             mistake stays re-derivable rather than asserted.
batch="${LM_BATCH:-all}"
case "$batch" in
  all) ;;
  ''|*[!0-9]*) echo "REFUSING: LM_BATCH must be 'all' or a positive integer" >&2
               exit 2 ;;
esac

echo "profile: $profile   thread size: $threads   batch: $batch"
echo

work="$(mktemp -d)"
cleanup() {
  docker run --rm -v "$work:/rig" lm-mail/build-base:22.04 \
    rm -rf /rig/data >/dev/null 2>&1 || true
  rm -rf "$work"
}
# ⚠⚠ `EXIT` ALONE, AND `INT TERM` WAS REMOVED RATHER THAN ADDED — MEASURED,
# docs/spike/trap-remedy-2026-08-30-s26.log. Bash runs the EXIT trap on an
# untrapped SIGTERM: it defers, finishes the foreground command, then exits
# THROUGH the trap, giving 143 with cleanup run once.
# ❗❗ WITH `INT TERM` THIS RIG EXITED **0** WHEN INTERRUPTED and printed its
# closing banner, so a chain script scraped `EXIT_RC=0` and a PARTIAL TABLE was
# committed as a completed measurement. Measured, not argued:
# docs/spike/trap-rigs-2026-08-30-s26.log.
# ⚠ The obvious remedy — `trap 'cleanup; exit 143' TERM` — is WRONG here: it
# runs cleanup twice, in the handler and again through EXIT.
trap cleanup EXIT

echo "N	store_msgs	old_ms	new_ms	speedup	old_rows	new_rows	new_plan"

for N in "$@"; do
  docker run --rm -v "$work:/rig" lm-mail/build-base:22.04 \
    rm -rf /rig/data >/dev/null 2>&1 || true
  python3 "$repo/packaging/gen_sync_transcript.py" "$N" "$work/gen.imap" "$threads" >/dev/null

  out=$(docker run --rm -v "$repo:/work" -v "$work:/rig" -w /work \
    -e LM_PROFILE="$profile" -e LM_BATCH="$batch" \
    lm-mail/build-base:22.04 bash -c '
      set -uo pipefail
      export PATH=/root/.cargo/bin:$PATH
      flag=""
      [ "$LM_PROFILE" = release ] && flag="--release"
      cargo build -q -p lm-app $flag || { echo BUILD_FAILED; exit 2; }
      export XDG_DATA_HOME=/rig/data
      mkdir -p "$XDG_DATA_HOME"
      "./target/$LM_PROFILE/lm-mail" --seed-from /rig/gen.imap >/dev/null 2>&1 \
        || { echo SEED_FAILED; exit 3; }
      DB="$XDG_DATA_HOME/lm-mail/store.db"
      command -v sqlite3 >/dev/null 2>&1 || {
        apt-get update -qq >/dev/null 2>&1
        apt-get install -y -qq sqlite3 >/dev/null 2>&1; }

      echo "MSGS=$(sqlite3 "$DB" "SELECT count(*) FROM messages;")"

      # ⚠ `all` means every id in the store — the shape apply() actually
      # passes. The numeric branch takes ids from the END of the table, which
      # is where a late batch would sit if the apply were chunked. It is not.
      if [ "$LM_BATCH" = all ]; then
        LIST=$(sqlite3 "$DB" "SELECT group_concat(id) FROM messages;")
      else
        LIST=$(sqlite3 "$DB" \
          "SELECT group_concat(id) FROM (SELECT id FROM messages ORDER BY id DESC LIMIT $LM_BATCH);")
      fi

      # ⚠⚠ QUOTED heredoc delimiter. The SQL contains % and | and must reach
      # sqlite3 exactly as written; an unquoted delimiter would let the shell
      # at it. This estate has been bitten by that twice.
      cat > /tmp/step1.sql <<SQLEOF
.timer on
SELECT m.id FROM messages m
  WHERE m.message_id_hdr IS NOT NULL AND EXISTS (
        SELECT 1 FROM messages o WHERE o.id IN ($LIST)
         AND (o.in_reply_to LIKE (char(37) || m.message_id_hdr || char(37))
           OR o.references_hdr LIKE (char(37) || m.message_id_hdr || char(37))))
     OR EXISTS (
        SELECT 1 FROM messages o WHERE o.id IN ($LIST)
         AND o.message_id_hdr IS NOT NULL
         AND (m.in_reply_to LIKE (char(37) || o.message_id_hdr || char(37))
           OR m.references_hdr LIKE (char(37) || o.message_id_hdr || char(37))));
SQLEOF

      ROWS=$(sqlite3 "$DB" < /tmp/step1.sql 2>/dev/null | grep -cE "^[0-9]+$")
      TIMING=$(sqlite3 "$DB" < /tmp/step1.sql 2>&1 | grep -m1 "^Run Time")
      echo "ROWS=$ROWS"
      echo "TIMING=$TIMING"

      # ⚠⚠ THE SAME QUESTION THROUGH 0009s `message_refs`, ON THE SAME STORE,
      # IN THE SAME RUN. Comparing todays number against a number from another
      # session on another day is how a machine difference becomes a finding;
      # A/B in one process is what makes the ratio mean the change.
      # ❗ Lifted verbatim from threading_closure step 1, exactly as the old
      # query above was. If those two drift apart this rig measures a question
      # nobody asked.
      cat > /tmp/step1new.sql <<SQLEOF
.timer on
SELECT m.id FROM messages m
  WHERE m.message_id_hdr IS NOT NULL
    AND m.message_id_hdr IN (
        SELECT ref_msgid FROM message_refs WHERE message_id IN ($LIST))
 UNION
SELECT r.message_id FROM message_refs r
  WHERE r.ref_msgid IN (
        SELECT message_id_hdr FROM messages
         WHERE id IN ($LIST) AND message_id_hdr IS NOT NULL);
SQLEOF

      NEWROWS=$(sqlite3 "$DB" < /tmp/step1new.sql 2>/dev/null | grep -cE "^[0-9]+$")
      NEWTIMING=$(sqlite3 "$DB" < /tmp/step1new.sql 2>&1 | grep -m1 "^Run Time")
      echo "NEWROWS=$NEWROWS"
      echo "NEWTIMING=$NEWTIMING"
      echo "REFROWS=$(sqlite3 "$DB" "SELECT count(*) FROM message_refs;")"

      cat > /tmp/plan.sql <<SQLEOF
EXPLAIN QUERY PLAN
SELECT m.id FROM messages m
  WHERE m.message_id_hdr IS NOT NULL
    AND m.message_id_hdr IN (
        SELECT ref_msgid FROM message_refs WHERE message_id IN ($LIST))
 UNION
SELECT r.message_id FROM message_refs r
  WHERE r.ref_msgid IN (
        SELECT message_id_hdr FROM messages
         WHERE id IN ($LIST) AND message_id_hdr IS NOT NULL);
SQLEOF
      echo "PLAN=$(sqlite3 "$DB" < /tmp/plan.sql 2>&1 | tr "\n" " | ")"
    ')

  msgs=$(sed -n 's/^MSGS=//p' <<<"$out")
  rows=$(sed -n 's/^ROWS=//p' <<<"$out")
  timing=$(sed -n 's/^TIMING=//p' <<<"$out")
  newrows=$(sed -n 's/^NEWROWS=//p' <<<"$out")
  newtiming=$(sed -n 's/^NEWTIMING=//p' <<<"$out")
  refrows=$(sed -n 's/^REFROWS=//p' <<<"$out")
  plan=$(sed -n 's/^PLAN=//p' <<<"$out")

  # ⚠ `Run Time: real 0.123 user ...` — take the real seconds, in ms.
  secs=$(sed -n 's/.*real \([0-9.]*\).*/\1/p' <<<"$timing")
  newsecs=$(sed -n 's/.*real \([0-9.]*\).*/\1/p' <<<"$newtiming")

  if [ "${msgs:-0}" != "$N" ] || [ -z "${secs:-}" ] || [ -z "${newsecs:-}" ]; then
    printf '%s\tFAILED seeded=%s timing=%s new=%s\n' \
      "$N" "${msgs:-?}" "${timing:-none}" "${newtiming:-none}"
    echo "$out" | sed 's/^/    /'
    continue
  fi
  # ⚠⚠ THE ROW COUNTS ARE A CONTROL, NOT DECORATION. The two queries must find
  # the same messages on a real corpus; a speedup over a query answering a
  # different question is not a speedup. `message_refs` being EMPTY would make
  # the new query instant and wrong, and `refs=0` beside a fast time is exactly
  # what that looks like.
  same=same
  [ "${rows:-?}" = "${newrows:-!}" ] || same="DIFFER ❗"
  printf '%s\t%s\t%.1f\t%.1f\t%.1fx\t%s\t%s\t%s\trefs=%s %s\n' \
    "$N" "$msgs" \
    "$(awk -v s="$secs" 'BEGIN{print s*1000}')" \
    "$(awk -v s="$newsecs" 'BEGIN{print s*1000}')" \
    "$(awk -v a="$secs" -v b="$newsecs" 'BEGIN{if (b>0) print a/b; else print 0}')" \
    "${rows:-?}" "${newrows:-?}" "$same" "${refrows:-?}" "${plan:-?}"
done

echo
echo "⚠ This times ONE step-1 query against a store of the given size."
echo "  With LM_BATCH=all that IS the per-pass cost: apply() calls the closure"
echo "  exactly once, with every id in the pass. Compare it against the total"
echo "  ingest time for the same N from measure-ingest-scale.sh."
