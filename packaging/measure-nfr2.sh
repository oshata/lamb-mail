#!/usr/bin/env bash
# NFR-2 — "60 fps while scrolling a 200,000-message mailbox" (docs/02 NFR-2).
#
# THE BAR HAS NEVER BEEN MEASURED. Until 2026-08-31 it could not be: the list
# held 200 rows of the mailbox, so there was nothing to scroll. Virtualisation
# landed and the app still emitted no frame times, so the bar moved from
# unmeasurable to unmeasured. `lib/frames.ts` + the `frame_report` command are
# the emitter; this drives them.
#
# WARNING: LM_MAIL_GROUP_BY_THREAD=0 IS REQUIRED AND IS NOT A DETAIL.
# 03 section 5's list virtualises only when flat, and Group by Thread is ON by
# default, so without this the run measures a 200-row list and reports a
# beautiful frame rate that means nothing. The default view cannot be measured
# until a 0010 migration exists - see list::thread_page, whose window-function
# page costs 350 ms and is why.
#
# WARNING: the scroll is driven with plain `xdotool click`, never `--window`.
# `--window` sends XSendEvent and the WebKit webview ignores synthetic events
# SILENTLY - see .devenv/viewport.env. A driver using it would scroll nothing,
# collect no frames, and print no summary, which reads as a broken app.
#
# The store is scratch: HOME and XDG_DATA_HOME point inside a throwaway
# directory and DBUS/XDG_RUNTIME_DIR are unset, so the owner's real store is
# never opened. Seeded accounts come from --seed-from, which replays a recorded
# IMAP dialogue offline.
#
# THE CONTROL: LM_NFR2_CONTROL=1 leaves grouping ON, so the list is the OLD
# 200-row one, and everything else about the run is identical. This separates
# two explanations of a bad frame time that otherwise look the same:
#   - the VIRTUALISER is expensive at 200k rows, or
#   - this container has no GPU and llvmpipe rasterises every frame in software.
# If 200 rows and 200,000 rows scroll at the SAME frame time, the row count is
# not the cost and the number says more about the rasteriser than about NFR-2.
# WARNING: neither run is the requirement's environment. NFR-2 names a 4-core
# 2020-class machine; a software rasteriser is a FLOOR, not that machine.
#
# Run from the repo root, on the HOST (it drives docker itself).
# Usage:  bash packaging/measure-nfr2.sh [N]      (default 200000)
#         LM_BURSTS=5 - independent scroll samples per launch. The spread
#         between them is part of the result, not an inconvenience.
#         LM_NFR2_CONTROL=1 bash packaging/measure-nfr2.sh 200000
set -uo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

N="${1:-200000}"
APPIMAGE="${LM_APPIMAGE:-$repo/dist/Lamb-Mail-0.0.1-x86_64.AppImage}"
IMAGE="${SHOT_IMAGE:-ubuntu:22.04}"
NOTCHES="${LM_NOTCHES:-240}"
case "$N$NOTCHES" in *[!0-9]*) echo "REFUSING: N and LM_NOTCHES must be integers" >&2; exit 2 ;; esac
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
#
# THIS GUARD WAS INCOMPLETE UNTIL 2026-09-02, AND IT IS THE ONE THAT MATTERED
# MOST. It sampled /proc/loadavg ONCE, HERE, before the sweep - so it stopped a
# run that STARTED bad and was blind to one that WENT bad. The same defect was
# found and fixed in measure-ingest-scale.sh the same day, where a run began at
# 3.20 and ended at 13.91 with no way to say which points were contaminated.
#
# A page-size sweep is FIVE bursts times however many sizes, so it is a LONG
# run, and this desktop swung between 2.7 and 54 during the session that found
# this. A single opening sample cannot describe it.
#
# So each page-size phase now records the load before and after itself, prints
# both, and is flagged BUSY if either end exceeds the threshold. It RECORDS
# rather than aborting: a sweep that discards its clean phases because the
# machine got busy during one of them throws away the comparison the sweep
# exists to make.
#
# MEASURED, not assumed: /proc/loadavg is NOT namespaced by Docker, so the
# figure sampled inside the container is the HOST load. Checked directly on
# 2026-09-02 - host and container both reported 12.77 10.11 12.90 in the same
# second.
#
# WHAT IS PROVEN ABOUT THIS GUARD, AND WHAT IS NOT. Stated because "a guard that
# passes is not a guard that works" is this estate's own rule and half-testing
# it quietly would be worse than not claiming anything.
#   PROVEN: the condition below, extracted verbatim from this file and driven
#   against known inputs, returns BUSY for 3.20/13.91, 13.91/3.20 and 0.10/5.61
#   and ok for 3.20/3.40 and 5.60/5.60 - both branches, on the committed text.
#   PROVEN: the NFR2_LOAD line and the closing banner really are emitted by a
#   real run. Two plumbing runs on 2026-09-02 printed per-phase loads of
#   27.85/23.82 and 14.06/8.09. Those runs were NOT measurements and their
#   frame numbers are not recorded anywhere.
#   PROVEN, ON ITS FIRST REAL RUN: the BUSY branch fires. The page-size sweep of
#   2026-09-02 flagged ALL FOUR phases - loads 12.58, 14.06, 45.39, 13.55, 20.94
#   against a 5.60 threshold - and the run STARTED at 3.45, which the old
#   start-only guard would have admitted and then said nothing more about.
#   docs/spike/nfr2-page-sweep-2026-09-02-s33.log. The caveat that stood here
#   until that run - "the BUSY branch has never been seen firing inside a real
#   run" - is retired, by the run rather than by an argument.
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
# EXIT alone. `INT TERM` makes an interrupted run exit 0 with a partial result -
# measured, docs/spike/trap-rigs-2026-08-30-s26.log.
cleanup() {
  docker run --rm -v "$work:/rig" "$IMAGE" \
    find /rig -mindepth 1 -maxdepth 1 -exec rm -rf {} + >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

echo "generating a $N-message dialogue"
python3 "$repo/packaging/gen_sync_transcript.py" "$N" "$work/gen.imap" 20 >/dev/null

# ---------------------------------------------------------------------------
# RENDERER MODE. Until 2026-09-02 the two env vars below were UNCONDITIONAL, so
# this rig could not report anything but llvmpipe no matter what hardware it ran
# on - and the numbers it produced were read as a statement about the app.
# They are now a MODE, and software is still the DEFAULT so that every log this
# rig has already written stays comparable with the ones it writes next.
#
# LM_NFR2_GPU=1 asks for the real renderer instead. See
# docs/spike/gpu-nfr2-renderer-2026-09-02-s32.md for what that needs on a host
# and for the reason it does not yet work on this one.
# WARNING: asking for the GPU is not the same as getting it. Read the RENDERER
# line this rig now prints - do not infer the renderer from the flag.
#
# ❗❗ PASSING THE DEVICE NODES IS NOT ENOUGH, AND THAT IS WHY THIS DID NOT WORK
# UNTIL 2026-09-03. Device nodes alone give `nvidia-smi` a fighting chance and
# the GL stack nothing: the driver USERSPACE — libGLX_nvidia, libEGL_nvidia,
# libnvidia-glcore and about fifty more — lives on the host and has to be
# mounted in. That is exactly what a CDI spec lists, which is why the fix was
# always described as "regenerate the CDI spec".
#
# ⚠⚠ AND IT NEEDS NO ROOT AFTER ALL. Session 32 concluded this was one
# `sudo nvidia-ctk cdi generate` away. It is not: a CORRECT spec already exists
# at /var/run/cdi/nvidia.yaml (regenerated by the driver package), and only the
# one in /etc/cdi is stale. Measured:
#
#   /etc/cdi/nvidia.yaml      2026-08-11  libEGL_nvidia.so.610.43.03  <- ABSENT
#   /var/run/cdi/nvidia.yaml  2026-09-02  libEGL_nvidia.so.610.57.04  <- present
#
# So this reads the CURRENT spec and reconstructs its mounts and devices as
# plain docker arguments, bypassing whichever spec the daemon would have picked.
# ⚠ The sudo regeneration is still the CLEANER fix — it repairs CDI for every
# tool on the host, not just this rig — but it is no longer a blocker.
#
# ❗ TWO MORE THINGS CDI DOES THAT MOUNTS ALONE DO NOT, both found by probing:
#   1. `nvidia-cdi-hook create-symlinks` + `update-ldcache`. Every library
#      arrives under its VERSIONED name only, so nothing resolves `.so.1` and
#      `nvidia-smi` reports "couldn't find libnvidia-ml.so". The container half
#      below recreates the symlinks and runs ldconfig.
#   2. ⚠⚠ GLVND still picks MESA unless told otherwise.
#      `__GLX_VENDOR_LIBRARY_NAME=nvidia` is what moved the probe from
#      "llvmpipe (LLVM 15.0.7)" to "NVIDIA GeForce RTX 5090/PCIe/SSE2" with
#      every other argument identical.
CDI_SPEC="${LM_CDI_SPEC:-}"
if [ -z "$CDI_SPEC" ]; then
  for c in /var/run/cdi/nvidia.yaml /etc/cdi/nvidia.yaml; do
    [ -r "$c" ] && { CDI_SPEC="$c"; break; }
  done
fi

GPUARGS=()
if [ -n "${LM_NFR2_GPU:-}" ]; then
  RENDERENV=(-e LM_RENDERER_MODE=gpu -e __GLX_VENDOR_LIBRARY_NAME=nvidia
             -e NVIDIA_DRIVER_CAPABILITIES=all)
  if [ -n "$CDI_SPEC" ]; then
    echo "renderer mode: GPU REQUESTED, reconstructing $CDI_SPEC"
    # ⚠ `mapfile` rather than word-splitting: a mount path with a space would
    # otherwise become two arguments and docker would reject the run with an
    # error about the wrong thing.
    mapfile -t GPUARGS < <(python3 - "$CDI_SPEC" <<'CDIPY'
import os, re, sys
src = open(sys.argv[1]).read()
mounts, devs, cur = [], [], {}
for line in src.splitlines():
    t = line.strip()
    m = re.match(r"- hostPath: (.+)$", t)
    if m:
        cur = {"h": m.group(1).strip('"')}
        continue
    m = re.match(r"containerPath: (.+)$", t)
    if m and cur:
        cur["c"] = m.group(1).strip('"')
        mounts.append(cur)
        cur = {}
        continue
    m = re.match(r"- path: (/dev/\S+)$", t)
    if m:
        devs.append(m.group(1))
seen = set()
for d in devs:
    if d not in seen and os.path.exists(d):
        seen.add(d)
        print("--device"); print(d)
seen = set()
for mo in mounts:
    if mo["h"] not in seen and os.path.exists(mo["h"]):
        seen.add(mo["h"])
        print("-v"); print(mo["h"] + ":" + mo["c"] + ":ro")
CDIPY
)
    echo "  ${#GPUARGS[@]} docker arguments from the spec"
  else
    echo "WARNING: LM_NFR2_GPU set but no readable CDI spec was found" >&2
    for d in /dev/nvidia0 /dev/nvidiactl /dev/nvidia-modeset /dev/nvidia-uvm \
             /dev/dri/renderD128 /dev/dri/card1; do
      [ -e "$d" ] && GPUARGS+=(--device "$d")
    done
  fi
  [ -e /dev/dri ] || echo "WARNING: LM_NFR2_GPU set but this host has no /dev/dri" >&2
else
  RENDERENV=(-e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe -e LM_RENDERER_MODE=software)
  echo "renderer mode: SOFTWARE (llvmpipe forced) - set LM_NFR2_GPU=1 for the real renderer"
fi

docker run --rm --network host --cpus="$CPUS" \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  "${RENDERENV[@]}" "${GPUARGS[@]}" \
  -e HOST_LOAD="$load1" -e HOST_CPUS="$cpus" -e CONTAINER_CPUS="$CPUS" \
  -e MAXLOAD="$maxload" \
  -e NOTCHES="$NOTCHES" -e CONTROL="${LM_NFR2_CONTROL:-}" -e BURSTS="${LM_BURSTS:-5}" \
  -e PAGE_SIZES="${LM_PAGE_SIZES:-}" \
  -v "$APPIMAGE:/opt/app.AppImage:ro" \
  -v "$work:/rig" \
  -v "$repo/dist/shots:/out" \
  "$IMAGE" bash -c '
    set -eu
    apt-get update -qq >/dev/null 2>&1 || true
    apt-get install -y -qq --no-install-recommends \
      xvfb xauth dbus-x11 x11-apps imagemagick sqlite3 xdotool mesa-utils \
      libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3 \
      libgl1-mesa-dri libegl-mesa0 \
      libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0 \
      libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 \
      libxi6 libxinerama1 libxrandr2 libxrender1 >/tmp/apt.log 2>&1 \
      || { echo "apt-get install failed:"; tail -20 /tmp/apt.log; exit 1; }

    # ⚠⚠ THE CDI HOOKS, RECONSTRUCTED. The driver libraries are mounted under
    # their VERSIONED names only, so without this nothing resolves libEGL_nvidia
    # .so.1 and the GL stack silently falls back to Mesa - which is the failure
    # this whole mode exists to stop reporting as a result.
    if [ "${LM_RENDERER_MODE:-}" = gpu ]; then
      ver=$(ls /usr/lib64/libnvidia-ml.so.* 2>/dev/null | sed -n "s/.*\.so\.\([0-9.]*\)$/\1/p" | head -1)
      if [ -n "${ver:-}" ]; then
        for f in /usr/lib64/*.so."$ver"; do
          [ -e "$f" ] || continue
          b=$(basename "$f"); short=${b%.$ver}
          ln -sf "$f" "/usr/lib64/${short}.1" 2>/dev/null || true
          ln -sf "$f" "/usr/lib64/${short}" 2>/dev/null || true
        done
        echo /usr/lib64 > /etc/ld.so.conf.d/zz-nvidia.conf
        ldconfig 2>/dev/null || true
        echo "GPU mode: driver ${ver}, symlinks and ldcache rebuilt"
      else
        echo "GPU mode: NO DRIVER LIBRARIES FOUND under /usr/lib64 - expect Mesa"
      fi
    fi

    export HOME=/rig
    export XDG_DATA_HOME=/rig/data
    export XDG_CACHE_HOME=/rig/cache
    unset DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR || true
    mkdir -p "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

    echo "measured at host load ${HOST_LOAD:-?} on ${HOST_CPUS:-?} host cpus, container capped at ${CONTAINER_CPUS:-?}"
    echo "== renderer =="
    echo "requested mode: ${LM_RENDERER_MODE:-unset}"
    ls /dev/dri 2>/dev/null || echo "no /dev/dri visible in this container"
    if command -v glxinfo >/dev/null 2>&1; then
      xvfb-run -a glxinfo -B 2>/dev/null | grep -E "OpenGL vendor string:|OpenGL renderer string:|OpenGL version string:" || echo "glxinfo produced no renderer line"
    else
      echo "glxinfo not installed - renderer NOT verified"
    fi
    echo "== seeding =="
    /opt/app.AppImage --seed-from /rig/gen.imap 2>&1 | tail -3
    DB=$(find "$XDG_DATA_HOME" -name store.db | head -1)
    echo "messages: $(sqlite3 "$DB" "SELECT count(*) FROM messages;")"

    echo "== scrolling =="
    # PAGE SIZES ON ONE SEED. Seeding 200k messages costs ~100 s and the launch
    # costs ~20 s, so sweeping the page size inside one seeded store is the
    # difference between one run and three. Empty means "whatever the build
    # defaults to", which keeps the plain NFR-2 invocation unchanged.
    # LM_MAIL_GROUP_BY_THREAD=0 - see the header. Without it this measures 200
    # rows, which under CONTROL=1 is exactly the point.
    GROUPOFF=0
    [ -n "$CONTROL" ] && { GROUPOFF=1; echo "CONTROL RUN: grouping left ON, so the list is 200 rows"; }

    busy_phases=0
    total_phases=0
    for PS in ${PAGE_SIZES:-default}; do
    [ "$PS" = default ] && PSENV="" || PSENV="$PS"
    echo "---------- page size: ${PSENV:-build default} ----------"
    # Sampled immediately before this phase, not once for the whole sweep.
    load_pre=$(cut -d" " -f1 /proc/loadavg)
    LM_MAIL_PAGE_SIZE="$PSENV" LM_MAIL_GROUP_BY_THREAD=$GROUPOFF LM_MAIL_FRAME_PROBE=1 \
    xvfb-run -a --server-args="-screen 0 1400x900x24" \
      dbus-run-session -- bash -c "
        /opt/app.AppImage >/tmp/nfr2.log 2>&1 &
        app=\$!
        sleep 18
        xwd -root -silent | convert xwd:- png:/out/nfr2-before.png
        # Wheel-down over the message-list column. Plain click, XTEST - see header.
        xdotool mousemove 440 450
        # REPEATED BURSTS, and this is not thoroughness for its own sake.
        # Two runs of the SAME configuration on this machine gave p95 117 ms and
        # p95 26 ms. One sample per configuration cannot tell a real difference
        # from that spread, and the first version of this rig took exactly one -
        # which produced a published conclusion that the next run contradicted.
        # Each burst is an independent sample: the probe clears its buffers when
        # a burst starts.
        # THE PAIRED CONTROL. Bursts alternate DOWN then UP over the same
        # ground. The down burst crosses new pages and fetches them; the up
        # burst re-crosses pages the cache already holds, so it reports
        # fetches=0 with EVERYTHING ELSE IDENTICAL - same list, same row count,
        # same renderer, same input, same session.
        #
        # WARNING: this replaces a 200-row control that was withdrawn. A
        # 200-row list RUNS OUT OF SCROLL under this many notches, so it did
        # less work than the thing it was controlling for and its two runs
        # differed five-fold. A control has to do the same work; only the
        # variable under test may differ.
        for b in \$(seq 1 \${BURSTS:-5}); do
          xdotool click --repeat \$NOTCHES --delay 18 5
          # The probe reports IDLE_MS (500 ms) after the last scroll event; wait
          # past that so the burst closes and reports before the next begins.
          sleep 2
          xdotool click --repeat \$NOTCHES --delay 18 4
          sleep 2
        done
        sleep 2
        xwd -root -silent | convert xwd:- png:/out/nfr2-after.png
        kill \$app 2>/dev/null || true
        sleep 1
      "
    load_post=$(cut -d" " -f1 /proc/loadavg)
    total_phases=$((total_phases + 1))
    # EITHER end over the threshold marks the phase. A sweep that starts quiet
    # and ends at 13.91 has a contaminated tail even though its opening sample
    # looked fine, which is precisely the case this fix exists for.
    #
    # THE BAR DURING A PHASE IS NOT THE STARTING BAR, and the first version of
    # this check got that wrong. The rig runs a container capped at
    # CONTAINER_CPUS, so it can add that much to the load average BY ITSELF -
    # measured on 2026-09-02, page=25 went 2.81 to 7.08 across one phase on an
    # otherwise idle machine, a delta of 4.27 against a 4-CPU cap.
    #
    # Judging a phase reading against the plain start bar therefore CHARGES THE
    # RIG FOR ITS OWN WORK, and flags almost every clean run BUSY. That is the
    # failure viewport.env records from the other direction: a tripwire that
    # fires constantly is worth exactly as much as one that cannot fire.
    #
    # So a phase is allowed the start bar PLUS the CPUs the rig was given, and
    # BUSY then means what it should mean - something OTHER than this rig was
    # also running. The start guard above still uses the plain bar, because
    # nothing of ours is running yet when it samples.
    phase_bar=$(awk -v m="$MAXLOAD" -v c="${CONTAINER_CPUS:-0}" "BEGIN{printf \"%.2f\", m+c}")
    if awk -v a="$load_pre" -v b="$load_post" -v m="$phase_bar" \
           "BEGIN{exit !(a>m || b>m)}"; then
      load_verdict="BUSY"
      busy_phases=$((busy_phases + 1))
    else
      load_verdict="ok"
    fi
    # ⚠⚠ THE FILTER IS PART OF THE INSTRUMENT, AND IT SWALLOWED A WHOLE LINE.
    # `NFR2_LIST` was added to the app on 2026-09-03 and printed correctly on the
    # very first run — into a log this rig then grepped for `NFR2_FRAMES` and
    # `NFR2_PHASES` only. The string was in the shipped binary, the JS sent the
    # fields, and the measurement showed NOTHING, which reads exactly like an
    # instrument that does not work.
    # ❗ A reporting layer that enumerates what it forwards silently drops
    # anything new. Whoever adds a fourth line must add it here, here and here.
    echo "--- page ${PSENV:-default} ---"
    echo "NFR2_LOAD page=${PSENV:-default} pre=${load_pre} post=${load_post} bar=${phase_bar} (start ${MAXLOAD} + ${CONTAINER_CPUS:-0} own cpus) ${load_verdict}"
    grep -E "NFR2_FRAMES|NFR2_PHASES|NFR2_LIST|LM_MAIL_PAGE_SIZE" /tmp/nfr2.log || echo "no report"
    cp /tmp/nfr2.log "/rig/nfr2-page-${PSENV:-default}.log" 2>/dev/null || true
    done

    echo
    # SAID ON EVERY RUN, INCLUDING A CLEAN ONE. A banner that appears only when
    # something is wrong is a banner a reader learns to skip, and its absence
    # then has to be noticed rather than read.
    if [ "$busy_phases" -gt 0 ]; then
      echo "${busy_phases} of ${total_phases} PHASES HAD OTHER WORK COMPETING (load above ${phase_bar})."
      echo "   They are flagged BUSY on their NFR2_LOAD line. Frame times from"
      echo "   those phases describe the MACHINE as much as the app, and must not"
      echo "   be compared against a phase taken quiet - which is exactly what a"
      echo "   page-size sweep is for. Discard those rows; do not average them in."
    else
      echo "all ${total_phases} phases ran below load ${MAXLOAD}; the sweep is comparable."
    fi

    chmod 0644 /out/nfr2-before.png /out/nfr2-after.png 2>/dev/null || true

    echo "== app output =="
    grep -E "ready in|NFR2_FRAMES|NFR2_PHASES|NFR2_LIST|rows=" /tmp/nfr2.log || true
    echo
    # THE CONTROL. A frame rate is meaningless unless the list really held the
    # mailbox. `ready in ... rows=N` is the FIRST page and says nothing about
    # the state during the scroll - grouping is turned off after mount. The
    # status bar is what session 30 used to catch exactly this, so read it off
    # the after-shot rather than trusting the number.
    echo "== control: what the status bar says AFTER the scroll =="
    convert /out/nfr2-after.png -crop 400x22+60+826 +repage -scale 200%% /tmp/bar.png 2>/dev/null || true
    echo "(cropped to /out/nfr2-after.png - read it; 200 means NOT virtualised)"
    echo
    if grep -q NFR2_FRAMES /tmp/nfr2.log; then
      echo "== NFR-2 =="
      grep -E "NFR2_FRAMES|NFR2_PHASES|NFR2_LIST" /tmp/nfr2.log
    else
      echo "NO FRAME REPORT. The probe did not run, or the scroll reached nothing."
      echo "--- first 40 lines of the app log ---"
      sed -n 1,40p /tmp/nfr2.log
    fi
  '
