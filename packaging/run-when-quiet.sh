#!/usr/bin/env bash
# Wait for a SUSTAINED quiet window, then run a command.
#
# ⚠⚠ WHY THIS EXISTS. Every perf rig here refuses above nproc*0.35, and this
# host is a working desktop that spent two whole sessions between load 2.7 and
# 54. The measurements are not blocked on the rigs; they are blocked on catching
# the machine at the right moment, and a person cannot sit and watch for it.
#
# ❗ SUSTAINED, NOT A SINGLE SAMPLE, and that distinction is measured rather than
# cautious. The 2026-09-02 page-size sweep was launched by hand at load 3.45 —
# a genuinely quiet reading — and hit 45.39 during its third phase. All four
# phases came back BUSY and every frame number was withdrawn. One lucky sample
# is exactly how that happened.
#
# ⚠ The default bar is nproc*0.25, DELIBERATELY BELOW the rigs' own nproc*0.35
# refusal, because the wrapped command ADDS load. Starting at 5.5 against a 5.60
# threshold crosses it immediately and wastes the window.
#
# Usage:
#   bash packaging/run-when-quiet.sh -- bash packaging/measure-nfr2.sh 200000
#   LM_QUIET_MINUTES=5 LM_QUIET_TIMEOUT=240 bash packaging/run-when-quiet.sh -- <cmd>
#
# Env:  LM_QUIET_BAR      1-min loadavg to stay under   (default nproc*0.25)
#       LM_QUIET_MINUTES  consecutive minutes required  (default 3)
#       LM_QUIET_TIMEOUT  give up after N minutes       (default 120)
#       LM_QUIET_DIR      where state files go          (default dist/quiet)
set -uo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo" || exit 9

# Everything after `--` is the command.
cmd=()
seen_sep=0
for a in "$@"; do
  if [ "$seen_sep" = 0 ] && [ "$a" = "--" ]; then seen_sep=1; continue; fi
  [ "$seen_sep" = 1 ] && cmd+=("$a")
done
# ⚠ `${#cmd[@]}` guarded because `set -u` makes an empty array expansion an
# error on bash 4.x — the same trap session 32 hit in the NFR-2 renderer report.
if [ "$seen_sep" = 0 ] || [ "${#cmd[@]}" -eq 0 ]; then
  echo "usage: bash packaging/run-when-quiet.sh [env...] -- <command...>" >&2
  exit 64
fi

cpus=$(nproc)
BAR="${LM_QUIET_BAR:-$(awk -v c="$cpus" 'BEGIN{printf "%.2f", c*0.25}')}"
NEEDED="${LM_QUIET_MINUTES:-3}"
TIMEOUT="${LM_QUIET_TIMEOUT:-120}"
DIR="${LM_QUIET_DIR:-$repo/dist/quiet}"
mkdir -p "$DIR" || exit 9

PIDF="$DIR/pid"; BEATF="$DIR/heartbeat"; LOGF="$DIR/log"; DONEF="$DIR/done"

# ⚠⚠ REFUSE IF ONE IS ALREADY WAITING. Two of these racing would fire the same
# expensive command twice into the same window, and the second would be the
# load that spoils the first.
# ⚠ Liveness is judged from the HEARTBEAT, not from the pid file alone: a stale
# pid file outlives the process and a recycled pid is worse than no check.
# ❗❗ `kill -0 0` SUCCEEDS, AND THAT MADE THE FIRST VERSION OF THIS GUARD FIRE
# ON NOTHING. A finished watcher removes its pid file, so `cat` produced no
# output, `|| echo 0` substituted **0**, and `kill -0 0` signals THE CALLER'S OWN
# PROCESS GROUP — which always exists. The second run was refused with "a watcher
# is already waiting" while none was. Caught by running it, not by reading it.
# ⚠ So the pid must EXIST, be numeric, and be greater than 1 before it is asked
# about; a missing pid file now means no watcher, which is what it always meant.
watcher_pid=$(cat "$PIDF" 2>/dev/null)
if [ -f "$BEATF" ] && [ -f "$PIDF" ] && [ -n "$watcher_pid" ] \
   && [ "$watcher_pid" -gt 1 ] 2>/dev/null; then
  age=$(( $(date +%s) - $(cat "$BEATF" 2>/dev/null || echo 0) ))
  if [ "$age" -lt 150 ] && kill -0 "$watcher_pid" 2>/dev/null; then
    echo "REFUSING: a watcher is already waiting (pid ${watcher_pid}, heartbeat ${age}s old)" >&2
    exit 3
  fi
fi

: > "$LOGF"; rm -f "$DONEF"
# ❗❗ THE REAL PID, WRITTEN BY THE PROCESS ITSELF. Reporting `$!` from a
# `setsid nohup ... &` launch gives the PID of the parent setsid forks FROM,
# which exits immediately — so the number handed to a human to `kill` belonged
# to nothing, while the watcher ran on under a different pid. That happened on
# 2026-09-02 and the watcher was declared dead while its log was still advancing.
echo "$$" > "$PIDF"

# ⚠⚠ `EXIT` ALONE, NOT `INT TERM`, and this repo has measured why twice. Bash
# runs the EXIT trap on an untrapped SIGTERM — it defers, finishes the current
# command, then exits THROUGH the trap — so EXIT alone covers both the normal
# end and a `kill`. Adding `INT TERM` here would run the handler and then EXIT
# would run it AGAIN. See the trap notes in measure-ingest-scale.sh.
# ❗ SIGKILL cannot be trapped, which is what the heartbeat is for: a watcher
# killed with -9 leaves no sentinel, and a heartbeat older than ~2 minutes is
# how a reader tells "still waiting" from "died".
finish() {
  local rc=$?
  [ -f "$DONEF" ] || echo "EXITED rc=${rc} after ${i:-0} samples, streak ${streak:-0}/${NEEDED}" > "$DONEF"
  rm -f "$PIDF"
}
trap finish EXIT

echo "watching: bar ${BAR} (1-min load), need ${NEEDED} consecutive min, timeout ${TIMEOUT} min, ${cpus} cpus"
echo "  pid $$ — stop with: kill $$"
echo "  state in $DIR"

streak=0
for (( i=1; i<=TIMEOUT; i++ )); do
  date +%s > "$BEATF"
  l=$(cut -d" " -f1 /proc/loadavg)
  if awk -v l="$l" -v b="$BAR" 'BEGIN{exit !(l<b)}'; then
    streak=$((streak + 1))
  else
    streak=0
  fi
  printf '%s min=%s load=%s streak=%s/%s\n' "$(date +%H:%M:%S)" "$i" "$l" "$streak" "$NEEDED" >> "$LOGF"
  if [ "$streak" -ge "$NEEDED" ]; then
    echo "FIRING at load ${l} after ${i} min" >> "$LOGF"
    echo "FIRING at load ${l} after ${i} min"
    "${cmd[@]}"
    rc=$?
    echo "FIRED rc=${rc} at load ${l} after ${i} min" > "$DONEF"
    exit "$rc"
  fi
  sleep 60
done
# ⚠ A timeout is a RESULT, not silence. Without this line an expired watcher and
# a killed one look identical, and so does one that is still waiting.
echo "GAVE_UP after ${TIMEOUT} min — never saw ${NEEDED} consecutive minutes under ${BAR}" > "$DONEF"
echo "GAVE_UP after ${TIMEOUT} min"
exit 4
