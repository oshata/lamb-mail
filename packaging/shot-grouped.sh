#!/usr/bin/env bash
# Photograph 03 §5's DEFAULT VIEW actually rendering collapsed rows — the
# grouped list, against a store that has real threads in it.
#
# ⚠⚠ WHY THIS EXISTS. On 2026-09-02 the roadmap said the grouped list was "not
# yet wired to the UI"; reading `store.ts` showed it had been wired since
# migration 0010, and a tripwire now proves both ends ship. But NOTHING HAD
# PHOTOGRAPHED IT. `screenshot.sh` and `shot-onboarding.sh` both run against an
# EMPTY store, so neither can show a list at all, and a list is the one thing
# this feature is.
#
# ❗ THE PAIRED SHOT IS THE POINT, not the single one. The same store is
# photographed twice — grouped (the default) and flat — so the difference is
# visible rather than asserted. One screenshot of a list proves the list
# renders; two prove the COLLAPSE is what changed.
#
# ⚠⚠ AND THE CONTROL IS IN THE STORE, NOT THE PIXELS. Before either shot, the
# rig reads `count(*) FROM messages` and `count(*) FROM mailbox_threads` and
# REFUSES unless the second is strictly smaller. Without that, a fixture whose
# messages did not thread would produce two identical screenshots and they would
# look exactly like a working grouped view of an unthreaded mailbox.
# ❗ `ready in ... rows=N` is NOT usable as that control: grouping is switched
# off AFTER mount, so both launches report the grouped count at ready time.
# measure-nfr2.sh records the same trap.
#
# ⚠ Runs under Xvfb in a container, never on :94 — the OAuth escalation in
# .devenv/viewport.env is in force and that display is the owner's desktop.
# The store is scratch and is seeded through the REAL ingest path.
#
# Usage: bash packaging/shot-grouped.sh [path-to-appimage]
#        MSGS=60 THREAD=4 bash packaging/shot-grouped.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPIMAGE="${1:-$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage}"
IMAGE="${SHOT_IMAGE:-ubuntu:22.04}"
OUT="$ROOT/dist/shots"
MODE="${LM_MAIL_THEME:-light}"
MSGS="${MSGS:-60}"
THREAD="${THREAD:-4}"

case "$MSGS$THREAD" in *[!0-9]*) echo "REFUSING: MSGS and THREAD must be integers" >&2; exit 2 ;; esac
[ "$THREAD" -ge 2 ] || { echo "REFUSING: THREAD must be >= 2 or nothing collapses" >&2; exit 2; }
[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE" >&2; exit 1; }
mkdir -p "$OUT"

# ⚠ Host-run and it builds nothing, but it drives docker against the shared
# dist/ and writes dist/shots — the lock keeps it off a perturbation harness
# that is rebuilding the very AppImage it mounts.
. "$ROOT/packaging/harness-lock.sh"
lm_harness_lock shot-grouped
cd "$ROOT"

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/lm-shot-grouped.XXXXXX")"
# ⚠ Removes EVERYTHING under the scratch dir rather than a named list: the app
# creates `data` and `cache` as ROOT, and a cleanup that names what it expects
# to find cleans up only what you thought of.
cleanup() {
  docker run --rm -v "$SCRATCH:/scratch" "$IMAGE" \
    find /scratch -mindepth 1 -maxdepth 1 -exec rm -rf {} + >/dev/null 2>&1 || true
  rmdir "$SCRATCH" 2>/dev/null || true
}
trap cleanup EXIT

echo "==> generating a transcript: ${MSGS} messages, ${THREAD} per conversation"
python3 "$ROOT/packaging/gen_sync_transcript.py" "$MSGS" "$SCRATCH/gen.imap" "$THREAD" >/dev/null

# ⚠⚠ THE INNERMOST LAUNCH IS ITS OWN FILE. `xvfb-run … dbus-run-session -- bash -c
# '…'` nests two levels of single quotes, and an apostrophe in a comment ends the
# outer one silently. Session 32 settled this by mounting inner scripts read-only;
# this takes it one step further so there is NO nested quoting anywhere.
cat > "$SCRATCH/launch.sh" <<'LAUNCH'
#!/usr/bin/env bash
# $1 = shot name. Grouping is controlled by LM_MAIL_GROUP_BY_THREAD in the env.
set -eu
name="$1"
/opt/app.AppImage >"/tmp/${name}.log" 2>&1 &
app=$!
# ⚠ Cold WebKit start on a CPU-only container, plus the list query and the
# on_page_load eval. Photograph early and you capture an empty list that has
# simply not answered yet, which looks exactly like a broken one.
sleep 18
xwd -root -silent | convert xwd:- "png:/out/${name}.png"
chmod 0644 "/out/${name}.png" || true
kill "$app" 2>/dev/null || true
sleep 1
LAUNCH
chmod 0755 "$SCRATCH/launch.sh"

cat > "$SCRATCH/drive.sh" <<'INNER'
#!/usr/bin/env bash
set -eu
apt-get update -qq >/dev/null 2>&1 || true
apt-get install -y -qq --no-install-recommends \
  xvfb xauth dbus-x11 x11-apps imagemagick sqlite3 xdotool \
  libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3 \
  libgl1-mesa-dri libegl-mesa0 \
  libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0 \
  libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 \
  libxi6 libxinerama1 libxrandr2 libxrender1 >/tmp/apt.log 2>&1 \
  || { echo "apt-get install failed:"; tail -20 /tmp/apt.log; exit 1; }

export HOME=/scratch
export XDG_DATA_HOME=/scratch/data
export XDG_CACHE_HOME=/scratch/cache
unset DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR || true
mkdir -p "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

# 1. Seed through the REAL ingest path. Headless — --seed-from runs before
#    Tauri, so it needs no X at all.
echo "== seeding =="
/opt/app.AppImage --seed-from /scratch/gen.imap 2>&1 | tail -3

DB=$(find "$XDG_DATA_HOME" -name store.db | head -1)
[ -n "$DB" ] || { echo "FAIL: no store.db was created"; exit 1; }

# 2. THE CONTROL, before any pixels. If the fixture did not thread, the two
#    shots below are the same picture and prove nothing.
msgs=$(sqlite3 "$DB" "SELECT count(*) FROM messages;")
thr=$(sqlite3 "$DB" "SELECT count(*) FROM mailbox_threads;")
echo "store: ${msgs} messages, ${thr} collapsed rows"
[ "${msgs:-0}" -gt 0 ] || { echo "FAIL: nothing was seeded"; exit 1; }
if [ "${thr:-0}" -ge "${msgs:-0}" ]; then
  echo "REFUSING: ${thr} collapsed rows for ${msgs} messages - nothing threaded,"
  echo "  so a grouped shot and a flat shot would be the same picture."
  exit 4
fi

# 3. Grouped is the DEFAULT, so the variable is left unset for it.
echo "== shooting grouped (default view) =="
unset LM_MAIL_GROUP_BY_THREAD || true
LM_MAIL_THEME="$MODE" xvfb-run -a --server-args="-screen 0 1400x900x24" \
  dbus-run-session -- bash /launch.sh "${TAG}grouped"

echo "== shooting flat (same store) =="
export LM_MAIL_GROUP_BY_THREAD=0
LM_MAIL_THEME="$MODE" xvfb-run -a --server-args="-screen 0 1400x900x24" \
  dbus-run-session -- bash /launch.sh "${TAG}flat"

echo "== app log, grouped launch =="
grep -E "ready in|rows=" "/tmp/${TAG}grouped.log" 2>/dev/null || true

# 4. REFUSE IF NOTHING WAS WRITTEN. A rig that photographs nothing and exits 0
#    is not hypothetical: shot-onboarding.sh did exactly that on 2026-09-02,
#    because a nested bash -c does not inherit shell functions and the last
#    command was a `kill ... || true` that returned 0.
missing=0
for n in "${TAG}grouped" "${TAG}flat"; do
  f="/out/${n}.png"
  if [ ! -s "$f" ]; then echo "MISSING: $f"; missing=$((missing + 1)); continue; fi
  sz=$(stat -c %s "$f")
  if [ "$sz" -lt 10000 ]; then
    echo "SUSPECT: $f is only ${sz} bytes"; missing=$((missing + 1))
  else
    echo "ok: ${n}.png (${sz} bytes)"
  fi
done
[ "$missing" -eq 0 ] || { echo "REFUSING: ${missing} shot(s) absent or empty." >&2; exit 5; }
echo "CONTROL: ${msgs} messages collapsed to ${thr} rows"
INNER
chmod 0755 "$SCRATCH/drive.sh"

echo "scratch: $SCRATCH"
docker run --rm --network host \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
  -e MODE="$MODE" -e TAG="${SHOT_TAG:-}" \
  -v "$APPIMAGE:/opt/app.AppImage:ro" \
  -v "$SCRATCH:/scratch" \
  -v "$SCRATCH/drive.sh:/drive.sh:ro" \
  -v "$SCRATCH/launch.sh:/launch.sh:ro" \
  -v "$OUT:/out" \
  "$IMAGE" bash /drive.sh

echo "shots in $OUT"
