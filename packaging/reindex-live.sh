#!/usr/bin/env bash
# covers: crates/lm-app crates/lm-ingest
#
# (d)'s `--reindex-once` CLI PATH, end to end against a real store.
#
# ❗❗ WHY THIS EXISTS. `reindex.rs`'s unit tests exercise `reindex_blocked()`
# thoroughly, and NONE of them touches the flag. The CLI path — `store_path()`,
# deriving the blob directory as `store.db`'s sibling, the printed counts, the
# exit code — had never been executed when it was written. A function with tests
# and no caller is the exact shape this estate keeps finding, and it was built
# an hour after a HANDOFF note about that shape.
#
# ⚠ TRACKED (`# covers:` above), unlike the Dovecot-dependent live harnesses.
# It needs no server and no display: `--reindex-once` runs before Tauri, so it
# CAN be run on demand, which is the whole test `harness-staleness.sh` applies
# when deciding whether tracking a harness produces a red light anyone can clear.
#
# ⚠⚠ SCRATCH XDG_DATA_HOME, AND THAT IS LOAD-BEARING RATHER THAN TIDY.
# `--reindex-once` resolves its store from `$XDG_DATA_HOME/lm-mail/store.db` and
# then WRITES to it. Run without this, it would rewrite `fts_body` on the real
# store on this machine.
#
# Usage:  bash packaging/reindex-live.sh
set -uo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

. "$repo/packaging/harness-lock.sh"
lm_harness_lock reindex-live

work="$(mktemp -d)"
# ⚠⚠ CHOWN BEFORE REMOVING. The container writes the store and its blobs as
# ROOT, so a plain `rm -rf` fails with "Permission denied" on every file and
# LEAKS a root-owned tree under /tmp on every run — measured on this harness's
# first outing, which passed 6/0 while quietly leaving 13 undeletable files.
# ⚠ Errors ignored: if docker is gone the chown cannot run, and a cleanup that
# fails loudly would turn a successful run into a confusing one.
cleanup(){
  docker run --rm -v "$work:$work" lm-mail/build-base:22.04 \
    chown -R "$(id -u):$(id -g)" "$work" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

XDG="$work/xdg"
mkdir -p "$XDG/lm-mail"
pass=0; fail=0
row(){ # row <name> <ok?> <detail>
  if [ "$2" = 1 ]; then echo "  ok    $1 — $3"; pass=$((pass+1))
  else echo "  WRONG $1 — $3"; fail=$((fail+1)); fi
}

IN=(docker run --rm --network host -v "$repo:/work" -v lm-mail-cargo:/root/.cargo-reg
    -w /work -e CARGO_HOME=/root/.cargo-reg
    -v "$work:$work"
    -e "XDG_DATA_HOME=$XDG" -e "XDG_CACHE_HOME=$work/cache" -e "XDG_RUNTIME_DIR=$work/run"
    lm-mail/build-base:22.04 bash -lc)

echo "==> building a store of blocked rows, exactly as an upgraded pre-0008 store holds them"
# ⚠ The SAME example that measured feasibility, reused rather than reimplemented:
#   it ingests through the real path and then applies 0008's own UPDATE.
"${IN[@]}" "export PATH=/root/.cargo/bin:\$PATH; cargo run -q --example reindex-feasibility -p lm-ingest -- '$XDG/lm-mail'" \
  > "$work/seed.log" 2>&1
seed_rc=$?
sed 's/^/    /' "$work/seed.log"
[ "$seed_rc" -eq 0 ] && row "the fixture built a store of blocked rows" 1 "rc=0" \
                     || row "the fixture built a store of blocked rows" 0 "rc=$seed_rc — nothing below tests anything"

echo
echo "==> running the REAL binary: lm-mail --reindex-once"
"${IN[@]}" "export PATH=/root/.cargo/bin:\$PATH; cargo run -q -p lm-app --bin lm-mail -- --reindex-once" \
  > "$work/reindex.log" 2>&1
rc=$?
sed 's/^/    /' "$work/reindex.log"

# ⚠ Asserted on the OUTPUT, not merely the exit code. A flag that exits 0 while
#   recovering nothing is the failure this harness exists to catch.
grep -qE 'reindex-once: blocked 12 -> 0' "$work/reindex.log" \
  && row "the CLI recovered every blocked row" 1 "blocked 12 -> 0" \
  || row "the CLI recovered every blocked row" 0 "expected 'blocked 12 -> 0', got: $(grep -m1 'blocked' "$work/reindex.log" || echo '<no such line>')"
[ "$rc" -eq 0 ] && row "--reindex-once exits 0" 1 "rc=0" || row "--reindex-once exits 0" 0 "rc=$rc"
grep -q "run --housekeeping-once" "$work/reindex.log" \
  && row "it says the rows are queued, not indexed" 1 "the follow-up is named" \
  || row "it says the rows are queued, not indexed" 0 "a user is left thinking search already improved"

echo
echo "==> the rows must now be 'pending' — the queue's work, not this pass's"
# ⚠ HOST sqlite3, not the container's. The build image is not guaranteed to
#   ship one, and a missing binary here would fail a row for a reason that has
#   nothing to do with the code under test — a red light that means "the image
#   changed", read as "the reindex is broken".
if ! command -v sqlite3 >/dev/null; then
  lm_refuse "no sqlite3 on the host; this harness cannot check the resulting states." \
    "Nothing was learned about whether --reindex-once queued the rows."
fi
sqlite3 "$XDG/lm-mail/store.db" "SELECT attach_text_state, count(*) FROM messages GROUP BY 1;" \
  > "$work/states.log" 2>&1
sed 's/^/    /' "$work/states.log"
grep -qE '^pending\|12' "$work/states.log" \
  && row "every recovered row is queued as 'pending'" 1 "12 pending" \
  || row "every recovered row is queued as 'pending'" 0 "got: $(tr '\n' ' ' < "$work/states.log")"
grep -qE '^blocked\|' "$work/states.log" \
  && row "no row is left blocked" 0 "$(grep -E '^blocked\|' "$work/states.log")" \
  || row "no row is left blocked" 1 "none"

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ]
