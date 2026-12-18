#!/usr/bin/env bash
# How does ingest cost scale with mailbox size? — a MEASUREMENT, not a harness.
#
# ⚠⚠ WHY IT EXISTS. NFR-1/2/3 are specified against a 200,000-message store and
# the largest real store on this machine holds THREE messages, so M1's exit gate
# has never been measured against anything. Before a fixture at that scale could
# be built, somebody had to find out what building one costs.
#
# ⚠ NOT A HARNESS, and deliberately has no `# covers:` line: it asserts nothing
# and cannot go red. It prints numbers. Treating it as a gate would put a
# performance figure — the most environment-sensitive thing in this tree — into
# a pass/fail column where a slow afternoon reads as a defect.
#
# ⚠⚠ THE PROFILE IS NOW A PARAMETER, AND IT DEFAULTS TO `release`. Session 25
# measured the exponent at ~1.94 on a DEBUG build and stated plainly that a
# release build changes the constant while whether it changes the EXPONENT was
# not measured. That is the question this default exists to answer.
#   LM_PROFILE=release   (default) — product-shaped constant
#   LM_PROFILE=debug               — reproduces session 25's rig exactly
# ❗ `debug` is kept, not deleted. Session 25's numbers are the comparison, and
# a comparison you can no longer re-run is an assertion.
#
# ⚠ WHICHEVER PROFILE, THE ABSOLUTE NUMBERS ARE ENVIRONMENT FIGURES, not a
# product claim on someone else's hardware. The EXPONENT is the finding.
#
# ⚠ Runs in the container because the binary links the container's ICU:
# `libicui18n.so.70` is absent on this host, so neither `target/debug/lm-mail`
# nor `target/release/lm-mail` can be executed here at all. Found by trying it.
#
# ⚠ Takes the harness lock: it runs cargo against the shared tree and the shared
# cargo volume.
#
# ⚠ The profile reaches the container through `docker run -e`, NOT through
# string interpolation into the `bash -c` body. That body is SINGLE-QUOTED and
# must stay that way — this estate has been bitten twice by a shell body that
# expanded on the host when it was read as if it expanded in the container.
#
# Run from the repo root, on the HOST (it drives docker itself):
#
#   bash packaging/measure-ingest-scale.sh 450 1500 5000
set -uo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

. "$repo/packaging/harness-lock.sh"
lm_harness_lock measure-ingest-scale

# ⚠ Refuse an unknown profile rather than silently measuring the wrong binary.
# `target/$LM_PROFILE/lm-mail` would simply not exist for a typo, and the run
# would report a seed failure — a rig error wearing a result's clothes, which
# is the exact failure this script's own root-owned-store comment describes.
profile="${LM_PROFILE:-release}"
case "$profile" in
  release|debug) ;;
  *) echo "REFUSING: LM_PROFILE must be 'release' or 'debug', got '$profile'" >&2
     exit 2 ;;
esac

# ⚠⚠ CONVERSATION SIZE. Default 1 — every message a SINGLETON, which is what
# sessions 25 and 26 measured and is byte-for-byte reproducible. Raising it is
# the DISCRIMINATING experiment: `threading_closure`'s thread-closure step
# returns only the batch when threads are singletons, so on the default corpus
# per-batch threading work is CONSTANT and cannot be the quadratic term.
# If the exponent barely moves as this rises, threading is not the cost.
threads="${LM_THREAD:-1}"
case "$threads" in
  ''|*[!0-9]*) echo "REFUSING: LM_THREAD must be a positive integer, got '$threads'" >&2
               exit 2 ;;
esac
[ "$threads" -ge 1 ] || { echo "REFUSING: LM_THREAD must be >= 1" >&2; exit 2; }
echo "profile: $profile   thread size: $threads"

# ── ENVIRONMENT PRECONDITION ────────────────────────────────────────────────
# REFUSES on a loaded machine. Added 2026-09-01 after every frame measurement
# that day turned out to be contaminated: the host was a working desktop at load
# 12-24 on 16 CPUs, and four different causes were proposed and disproved before
# anyone read /proc/loadavg.
#
# This rig reports MILLISECONDS PER MESSAGE and the whole point is comparing
# them across sizes and across sessions. A number taken on a busy machine is not
# comparable with session 26 baselines taken on a quiet one, and the failure
# mode is a "regression" that is really someone else compiling.
#
# It refuses rather than warns, and records the load beside the result.
# LM_LOAD_MAX overrides for a deliberate measurement of a busy machine.
#
# ⚠⚠ THIS GUARD WAS INCOMPLETE UNTIL 2026-09-02, AND THE GAP WAS MEASURED
# RATHER THAN SUSPECTED. It read /proc/loadavg ONCE, here, before the loop —
# so it stopped a run that STARTED bad and was blind to one that WENT bad.
# Session 32's run began at load 3.20, passed this check, and ended at 13.91.
# It produced 0.49-0.77 ms/msg against session 26's 0.34/0.31/0.32 and nobody
# could say which points were contaminated, so the whole run was uninterpretable
# as a level — the exponent survived only because a slope is robust to a scale
# factor the constant is not.
#
# ❗ THE FIX RECORDS PER POINT; IT DOES NOT ABORT. Aborting mid-run throws away
# the clean points already gathered, and this rig's own comment below says a
# measurement that silently drops its failed points "draws a clean curve through
# the cases that happened to work". The same objection applies to discarding the
# good half of a run because the machine got busy during the bad half.
# ⚠ So: load is sampled immediately BEFORE and immediately AFTER each timed
# point, both are printed as columns, a row that exceeded `maxload` at either
# end is flagged, and the closing banner counts them. The reader discards
# points; the rig does not do it for them.
load1=$(cut -d" " -f1 /proc/loadavg)
cpus=$(nproc)
maxload="${LM_LOAD_MAX:-$(awk -v c="$cpus" "BEGIN{printf \"%.2f\", c*0.35}")}"
echo "host: ${cpus} cpus, load ${load1} (refusing above ${maxload})"
if awk -v l="$load1" -v m="$maxload" "BEGIN{exit !(l>m)}"; then
  echo "REFUSING: load ${load1} exceeds ${maxload} on ${cpus} cpus." >&2
  echo "  ms/message here would describe the MACHINE, not ingest, and would not" >&2
  echo "  be comparable with the baselines this rig exists to compare against." >&2
  echo "  Wait for an idle machine, or set LM_LOAD_MAX to measure anyway." >&2
  exit 3
fi

work="$(mktemp -d)"
cleanup() {
  # ⚠⚠ THE CONTAINER WRITES THE STORE AS ROOT, so a host-side `rm -rf` fails
  # with "Permission denied" and leaves it behind — and `--seed-from` then
  # REFUSES to seed over the survivor, so the next run measures nothing and
  # reports a fixture error as a result. engine-live records the same trap.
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

echo "N	ms	ms/msg	messages	threads	db_bytes	load_pre	load_post	load"

# ⚠ Counted so the closing banner can say how much of the run to distrust. A
# run with contaminated points is still worth having; a run that does not say
# which points those are is not.
dirty=0
clean=0

for N in "$@"; do
  docker run --rm -v "$work:/rig" lm-mail/build-base:22.04 \
    rm -rf /rig/data >/dev/null 2>&1 || true
  python3 "$repo/packaging/gen_sync_transcript.py" "$N" "$work/gen.imap" "$threads" >/dev/null

  # ⚠ AFTER the fixture generation, not before: generating a 200k-message
  # transcript is itself load, and sampling ahead of it would credit this rig's
  # own work to the machine's idle state.
  load_pre=$(cut -d" " -f1 /proc/loadavg)

  out=$(docker run --rm -v "$repo:/work" -v "$work:/rig" -w /work \
    -e LM_PROFILE="$profile" \
    lm-mail/build-base:22.04 bash -c '
      set -uo pipefail
      export PATH=/root/.cargo/bin:$PATH
      # ⚠ Empty for debug, --release for release. Unquoted on purpose so the
      # empty case contributes no argument at all; the value is checked against
      # a whitelist on the host, so there is nothing here to inject.
      flag=""
      [ "$LM_PROFILE" = release ] && flag="--release"
      cargo build -q -p lm-app $flag || { echo BUILD_FAILED; exit 2; }
      export XDG_DATA_HOME=/rig/data
      mkdir -p "$XDG_DATA_HOME"
      start=$(date +%s%N)
      "./target/$LM_PROFILE/lm-mail" --seed-from /rig/gen.imap >/dev/null 2>&1
      rc=$?
      end=$(date +%s%N)
      echo "RC=$rc"
      echo "MS=$(( (end - start) / 1000000 ))"
      DB="$XDG_DATA_HOME/lm-mail/store.db"
      command -v sqlite3 >/dev/null 2>&1 || {
        apt-get update -qq >/dev/null 2>&1
        apt-get install -y -qq sqlite3 >/dev/null 2>&1; }
      echo "MSGS=$(sqlite3 "$DB" "SELECT count(*) FROM messages;" 2>/dev/null)"
      # ⚠⚠ THE CONTROL FOR THE THREADING EXPERIMENT. With LM_THREAD=k the store
      # must end with about N/k threads. If it reports N, the headers did not
      # thread and the comparison proves NOTHING — a rig failure that would
      # otherwise read as "threading makes no difference".
      echo "THREADS=$(sqlite3 "$DB" "SELECT count(*) FROM threads;" 2>/dev/null)"
      echo "DB=$(stat -c %s "$DB" 2>/dev/null)"
    ')

  load_post=$(cut -d" " -f1 /proc/loadavg)
  # ⚠ EITHER end over the threshold marks the point. A run that starts quiet
  # and ends at 13.91 has a contaminated tail even though its opening sample
  # looked fine — which is precisely the case that produced this fix.
  if awk -v a="$load_pre" -v b="$load_post" -v m="$maxload" \
         "BEGIN{exit !(a>m || b>m)}"; then
    load_ok="BUSY"
    dirty=$((dirty + 1))
  else
    load_ok="ok"
    clean=$((clean + 1))
  fi

  rc=$(sed -n 's/^RC=//p'   <<<"$out")
  ms=$(sed -n 's/^MS=//p'   <<<"$out")
  msgs=$(sed -n 's/^MSGS=//p' <<<"$out")
  thr=$(sed -n 's/^THREADS=//p' <<<"$out")
  db=$(sed -n 's/^DB=//p'   <<<"$out")

  # ⚠ The row is printed even when the seed failed, with the failure visible.
  # A measurement that silently drops its failed points draws a clean curve
  # through the cases that happened to work.
  if [ "${rc:-1}" != 0 ] || [ "${msgs:-0}" != "$N" ]; then
    printf '%s\tFAILED rc=%s seeded=%s — see the output above\n' "$N" "${rc:-?}" "${msgs:-?}"
    echo "$out" | sed 's/^/    /'
    continue
  fi
  printf '%s\t%s\t%.2f\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$N" "$ms" "$(awk -v a="$ms" -v b="$N" 'BEGIN{print a/b}')" "$msgs" "${thr:-?}" "$db" \
    "$load_pre" "$load_post" "$load_ok"
done

echo
# ⚠⚠ SAID ON EVERY RUN, INCLUDING A CLEAN ONE. A banner that only appears when
# something is wrong is a banner a reader learns to skip, and its absence then
# has to be noticed rather than read. Session 32's log would have carried the
# BUSY line here and the constant would have been questioned in the same
# session that produced it.
if [ "$dirty" -gt 0 ]; then
  echo "⚠⚠ ${dirty} of $((dirty + clean)) POINTS WERE TAKEN ON A BUSY MACHINE (load > ${maxload})."
  echo "   They are flagged BUSY in the last column. The ms/msg CONSTANT from"
  echo "   those rows describes the machine as much as ingest and must not be"
  echo "   compared against a baseline taken on a quiet one. ⚠ The EXPONENT is"
  echo "   more robust — a slope survives a scale factor — but it is not immune"
  echo "   either, because the contamination was not uniform across sizes."
else
  echo "✅ all $((clean)) points were taken below load ${maxload}; the constant is comparable."
fi
echo
if [ "$profile" = debug ]; then
  echo "⚠ DEBUG BUILD. The exponent is the finding; the constant is not a product number."
else
  echo "⚠ RELEASE BUILD. The constant is now product-shaped ON THIS MACHINE only."
  echo "  The exponent is still the finding. Compare it against session 25's"
  echo "  debug 1.94 — that comparison is the whole point of this run."
fi
