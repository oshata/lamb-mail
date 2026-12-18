#!/usr/bin/env bash
# WHY ARE EARLY SCROLL BURSTS ~5x SLOWER THAN LATER ONES?
#
# Measured 2026-09-01 across three launches: p50 goes ~90 ms early to ~18 ms
# later, at every page size, and nothing explains it. It is not a benchmark
# curiosity - THE USER'S FIRST SCROLL IS ALWAYS THE COLD CASE, so this is the
# frame rate people actually meet.
#
# Three arms on ONE seeded store, so the store, the corpus and the machine are
# constant and only the named variable moves:
#
#   A  baseline   18 s after launch, sync engine live   (reproduces the effect)
#   B  patience   75 s after launch, sync engine live   (is it TIME since launch?)
#   C  quiet      18 s after launch, engine has nothing (is it the ENGINE?)
#
# If B's first burst is fast, the cause is something that settles with time.
# If C's first burst is fast, the cause is the sync engine competing for CPU.
# If both stay slow, it is driven by SCROLLING itself - JIT or WebKit building
# compositing layers - and neither of those is ruled out by this rig.
#
# WARNING: arm C sets kind='local', it does NOT disable the account.
# `Account::from_columns` rejects any kind that is not 'imap', so the driver
# holds no account and polls nothing - while `setup_state` still counts an
# ENABLED account, so onboarding stays away. Setting enabled=0 would make
# `needs_onboarding` true and cover the list with the onboarding overlay, and
# the run would measure a modal instead of a mailbox.
#
# WARNING: plain `xdotool click`, never --window. --window is XSendEvent and the
# WebKit webview ignores synthetic events silently - see .devenv/viewport.env.
#
# Usage:  bash packaging/measure-coldwarm.sh [N]     (default 200000)
set -uo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"
N="${1:-200000}"
APPIMAGE="${LM_APPIMAGE:-$repo/dist/Lamb-Mail-0.0.1-x86_64.AppImage}"
IMAGE="${SHOT_IMAGE:-ubuntu:22.04}"
NOTCHES="${LM_NOTCHES:-240}"
BURSTS="${LM_BURSTS:-6}"
case "$N$NOTCHES$BURSTS" in *[!0-9]*) echo "REFUSING: integers only" >&2; exit 2 ;; esac
[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE" >&2; exit 1; }


# ── ENVIRONMENT PRECONDITION ────────────────────────────────────────────────
# REFUSES on a loaded machine, and this is the whole reason the rig exists in
# the shape it does.
#
# On 2026-09-01 every frame number this rig produced was contaminated: the host
# was a working desktop at load 12-24 on 16 CPUs, the container had no CPU
# limit, and llvmpipe rasterises every pixel on CPU threads. Available CPU swung
# by a factor of several DURING the runs, and four different causes were
# proposed and disproved - the virtualiser, page fetches, page size, warm-up -
# before anyone read /proc/loadavg.
#
# It REFUSES rather than warns. A warning in a log nobody reads is how that day
# happened. The load is also recorded beside the result so a reader can judge a
# number instead of trusting it.
# Override with LM_LOAD_MAX for a deliberate measurement of a busy machine.
load1=$(cut -d" " -f1 /proc/loadavg)
cpus=$(nproc)
maxload="${LM_LOAD_MAX:-$(awk -v c="$cpus" "BEGIN{printf \"%.2f\", c*0.35}")}"
echo "host: ${cpus} cpus, load ${load1} (refusing above ${maxload})"
if awk -v l="$load1" -v m="$maxload" "BEGIN{exit !(l>m)}"; then
  echo "REFUSING: load ${load1} exceeds ${maxload} on ${cpus} cpus." >&2
  echo "  Frame times measured here describe the MACHINE, not the app - llvmpipe" >&2
  echo "  rasterises on CPU threads and this container has no CPU limit." >&2
  echo "  Wait for the machine to be idle, or set LM_LOAD_MAX to measure anyway." >&2
  exit 3
fi

# ── CPU BUDGET ──────────────────────────────────────────────────────────────
# `--cpus` does two jobs at once, and the second is the interesting one.
#
#   1. It bounds what this run can take, so a measurement is comparable with the
#      next one instead of depending on what the desktop happened to be doing.
#   2. ⚠ NFR-2 is specified against a "4-core 2020-class CPU". Handing the
#      container FOUR CPUs measures the core count the requirement actually
#      names, rather than whatever this 16-core machine has spare.
#
# ⚠⚠ IT IS A CEILING, NOT A RESERVATION. Docker's `--cpus` is a CFS quota: it
# caps how much the container may use and promises nothing about availability.
# On a saturated host the run still degrades — which is why the load guard above
# STAYS. The two together are "a bounded share of an unloaded machine"; either
# alone is not.
CPUS="${LM_CPUS:-4}"

work="$(mktemp -d)"
# EXIT alone - `INT TERM` makes an interrupted run exit 0 with a partial table.
cleanup() {
  docker run --rm -v "$work:/rig" "$IMAGE" \
    find /rig -mindepth 1 -maxdepth 1 -exec rm -rf {} + >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

echo "generating a $N-message dialogue"
python3 "$repo/packaging/gen_sync_transcript.py" "$N" "$work/gen.imap" 20 >/dev/null

docker run --rm --network host --cpus="$CPUS" \
  -e APPIMAGE_EXTRACT_AND_RUN=1 -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
  -e HOST_LOAD="$load1" -e HOST_CPUS="$cpus" -e CONTAINER_CPUS="$CPUS" \
  -e NOTCHES="$NOTCHES" -e BURSTS="$BURSTS" \
  -v "$APPIMAGE:/opt/app.AppImage:ro" -v "$work:/rig" \
  "$IMAGE" bash -c '
    set -eu
    apt-get update -qq >/dev/null 2>&1 || true
    apt-get install -y -qq --no-install-recommends \
      xvfb xauth dbus-x11 x11-apps imagemagick sqlite3 xdotool \
      libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3 \
      libgl1-mesa-dri libegl-mesa0 libx11-6 libx11-xcb1 libxcb1 \
      libxcb-render0 libxcb-shm0 libxcomposite1 libxcursor1 libxdamage1 \
      libxext6 libxfixes3 libxi6 libxinerama1 libxrandr2 libxrender1 \
      >/tmp/apt.log 2>&1 || { echo "apt failed:"; tail -20 /tmp/apt.log; exit 1; }

    export HOME=/rig XDG_DATA_HOME=/rig/data XDG_CACHE_HOME=/rig/cache
    unset DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR || true
    mkdir -p "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

    echo "measured at host load ${HOST_LOAD:-?} on ${HOST_CPUS:-?} host cpus, container capped at ${CONTAINER_CPUS:-?}"
    echo "== seeding =="
    /opt/app.AppImage --seed-from /rig/gen.imap 2>&1 | tail -2
    DB=$(find "$XDG_DATA_HOME" -name store.db | head -1)
    echo "messages: $(sqlite3 "$DB" "SELECT count(*) FROM messages;")"
    echo "account kind/enabled: $(sqlite3 "$DB" "SELECT kind||\"/\"||enabled FROM accounts;")"

    arm() {   # arm <name> <settle-seconds>
      local name="$1" settle="$2"
      echo
      echo "########## ARM $name  (settle ${settle}s) ##########"
      LM_MAIL_GROUP_BY_THREAD=0 LM_MAIL_FRAME_PROBE=1 \
      xvfb-run -a --server-args="-screen 0 1400x900x24" \
        dbus-run-session -- bash -c "
          /opt/app.AppImage >/tmp/arm-$name.log 2>&1 &
          app=\$!
          sleep $settle
          xdotool mousemove 440 450
          for b in \$(seq 1 \$BURSTS); do
            xdotool click --repeat \$NOTCHES --delay 18 5
            sleep 2
            xdotool click --repeat \$NOTCHES --delay 18 4
            sleep 2
          done
          sleep 2
          kill \$app 2>/dev/null || true
          sleep 1
        "
      echo "--- frames ---"
      grep -E "NFR2_FRAMES|NFR2_PHASES" /tmp/arm-$name.log || echo "NO REPORT"
      echo "--- everything the app said (this is what was missing before) ---"
      grep -vE "NFR2_FRAMES|NFR2_PHASES" /tmp/arm-$name.log | head -30
    }

    arm A 18
    arm B 75

    # Arm C: the engine gets nothing to poll. See the header for why this is
    # kind=local and NOT enabled=0.
    sqlite3 "$DB" "UPDATE accounts SET kind = \"local\";"
    echo "account kind/enabled now: $(sqlite3 "$DB" "SELECT kind||\"/\"||enabled FROM accounts;")"
    arm C 18
  '
