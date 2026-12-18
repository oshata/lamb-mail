#!/usr/bin/env bash
# What does 03 §5's thread-collapsed page COST at NFR-2 scale?
#
# The flat page is `WHERE mailbox_id = ? ORDER BY ... LIMIT ? OFFSET ?`, which
# `idx_mm_mailbox_date` serves directly. The thread page cannot be: collapsing
# to one row per thread needs a window function over the whole mailbox before
# anything can be limited, and no index serves a partition.
#
# ❗ SO THIS IS THE MEASUREMENT THAT DECIDES WHETHER A MIGRATION IS NEEDED.
# If the query is a few milliseconds at 200k, the virtualiser can page it while
# scrolling and 03 §5 costs nothing extra. If it is hundreds, a materialised
# per-mailbox thread index (a 0010 migration, maintained by ingest) is the only
# way the DEFAULT view scrolls at 60 fps — and that is a much larger change.
# Measure first: session 29 spent its NFR-1 work on the relocation cache because
# it diagnosed before optimising, and the store turned out to be 4 ms of it.
#
# ⚠ DEEP OFFSETS ARE THE POINT. A virtualiser scrolled to the end asks for the
# LAST page, and `LIMIT/OFFSET` costs grow with the offset. Measuring offset 0
# only would report the cheapest case as though it were the shape.
#
# Run from the repo root, on the HOST (it drives docker itself).
# Usage:  bash packaging/measure-thread-page.sh [N]        (default 200000)
#         LM_THREAD=20 bash packaging/measure-thread-page.sh 200000
set -uo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

N="${1:-200000}"
threads="${LM_THREAD:-20}"
case "$N$threads" in *[!0-9]*) echo "REFUSING: N and LM_THREAD must be integers" >&2; exit 2 ;; esac

work="$(mktemp -d)"
# ⚠ EXIT alone. `INT TERM` here makes an interrupted run exit 0 with a partial
# table — measured, docs/spike/trap-rigs-2026-08-30-s26.log.
cleanup() {
  docker run --rm -v "$work:/rig" lm-mail/build-base:22.04 rm -rf /rig/data >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

echo "seeding $N messages, conversation size $threads"
python3 "$repo/packaging/gen_sync_transcript.py" "$N" "$work/gen.imap" "$threads" >/dev/null

docker run --rm -v "$repo:/work" -v "$work:/rig" -w /work \
  lm-mail/build-base:22.04 bash -c '
    set -uo pipefail
    export PATH=/root/.cargo/bin:$PATH
    cargo build -q -p lm-app --release || { echo BUILD_FAILED; exit 2; }
    export XDG_DATA_HOME=/rig/data
    mkdir -p "$XDG_DATA_HOME"
    # WARNING: not >/dev/null. A silent seed is how a run reported
    # "messages: 0" with no clue why - the store failing to migrate looks
    # exactly like a slow query once the count is the only thing printed.
    ./target/release/lm-mail --seed-from /rig/gen.imap 2>&1 | tail -5
    DB="$XDG_DATA_HOME/lm-mail/store.db"
    command -v sqlite3 >/dev/null 2>&1 || {
      apt-get update -qq >/dev/null 2>&1
      apt-get install -y -qq sqlite3 >/dev/null 2>&1; }

    echo "messages: $(sqlite3 "$DB" "SELECT count(*) FROM messages;")"
    echo "threads:  $(sqlite3 "$DB" "SELECT count(*) FROM threads;")"
    MB=$(sqlite3 "$DB" "SELECT id FROM mailboxes ORDER BY id LIMIT 1;")
    echo "mailbox:  $MB"
    echo

    # The two totals. The scrollbar reads one of these on every mailbox change.
    # WARNING: `.timer on` MUST arrive on stdin, not as a second argument.
    # `sqlite3 DB ".timer on" "SELECT ..."` runs the query and prints NO timing
    # at all - the first version of this rig did exactly that and produced a
    # table of empty cells that still looked like a result.
    timed() {  # timed <label> <sql>
      local out
      out=$(printf ".timer on\n%s\n" "$2" | sqlite3 "$DB" 2>&1)
      local t
      t=$(printf "%s\n" "$out" | grep -i "^Run Time" | tail -1)
      [ -n "$t" ] || t="NO TIMING - the timer did not take"
      printf "%-22s %s\n" "$1" "$t"
    }

    echo "== totals =="
    timed "flat total" "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = $MB;"
    timed "thread total" "SELECT count(*) FROM (
        SELECT COALESCE(m.thread_id, -m.id) AS k
          FROM message_mailboxes mm JOIN messages m ON m.id = mm.message_id
         WHERE mm.mailbox_id = $MB GROUP BY k);"
    echo

    THREADPAGE=" \
      SELECT mm.id, mm.sender_display, mm.date_received, mm.n FROM ( \
        SELECT m.id AS id, mm0.sender_display AS sender_display, \
               mm0.date_received AS date_received, m.id AS message_id, \
               COUNT(*) OVER (PARTITION BY COALESCE(m.thread_id, -m.id)) AS n, \
               ROW_NUMBER() OVER (PARTITION BY COALESCE(m.thread_id, -m.id) \
                 ORDER BY mm0.date_received DESC, m.id DESC) AS rn \
          FROM message_mailboxes mm0 JOIN messages m ON m.id = mm0.message_id \
         WHERE mm0.mailbox_id = $MB) AS mm \
       WHERE mm.rn = 1 ORDER BY mm.date_received DESC, mm.message_id DESC LIMIT 30 OFFSET "

    FLATPAGE=" \
      SELECT m.id, mm.sender_display, mm.date_received \
        FROM message_mailboxes mm JOIN messages m ON m.id = mm.message_id \
       WHERE mm.mailbox_id = $MB \
       ORDER BY mm.date_received DESC, mm.message_id DESC LIMIT 30 OFFSET "

    # ⚠ Each page timed TWICE and the SECOND reported: the first touches cold
    # pages and measures the page cache, not the plan.
    # The INDEXED page - migration 0010 and its mailbox_threads table. Same
    # answer as the
    # window query below, different cost; both timed on the same store in the
    # same run, so the comparison is not across machines or loads.
    # NOTE: no apostrophes in comments here - this whole block is one
    # single-quoted argument to bash -c and an apostrophe ends it.
    INDEXED=" \
      SELECT mm.id, mm.sender_display, mm.date_received, mm.n FROM ( \
        SELECT m.id AS id, mmx.sender_display AS sender_display, \
               t.last_date AS date_received, t.last_message AS message_id, \
               t.message_count AS n \
          FROM mailbox_threads t \
          JOIN messages m ON m.id = t.last_message \
          JOIN message_mailboxes mmx ON mmx.message_id = t.last_message AND mmx.mailbox_id = t.mailbox_id \
         WHERE t.mailbox_id = $MB) AS mm \
       ORDER BY mm.date_received DESC, mm.message_id DESC LIMIT 30 OFFSET "

    echo "== is the index populated? =="
    timed "index total" "SELECT count(*) FROM mailbox_threads WHERE mailbox_id = $MB;"
    echo

    echo "== pages (30 rows), warmed once then timed =="
    for OFF in 0 1000 5000; do
      for LABEL in flat thread indexed; do
        case "$LABEL" in
          flat)    Q="$FLATPAGE$OFF;" ;;
          thread)  Q="$THREADPAGE$OFF;" ;;
          indexed) Q="$INDEXED$OFF;" ;;
        esac
        sqlite3 "$DB" "$Q" >/dev/null 2>&1
        timed "$LABEL offset $OFF" "$Q"
      done
    done
    echo
    echo "== query plan, thread page =="
    sqlite3 "$DB" "EXPLAIN QUERY PLAN ${THREADPAGE}0;" 2>&1 | head -12
    echo
    echo "== query plan, INDEXED page =="
    sqlite3 "$DB" "EXPLAIN QUERY PLAN ${INDEXED}0;" 2>&1 | head -12
  '
