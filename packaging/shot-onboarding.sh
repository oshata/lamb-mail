#!/usr/bin/env bash
# Photograph 03 §14's onboarding screen with the connection-security picker on
# it — session 33, the UI half of STARTTLS.
#
# ⚠⚠ WHY THIS EXISTS BESIDE packaging/screenshot.sh. That rig takes a STATIC
# shot: it launches, sleeps, and photographs whatever is on screen. The picker
# is inside the `manual` block, behind the "Set up manually" toggle, so a static
# shot of onboarding cannot contain it. This one DRIVES — types an address,
# opens the manual form, and moves the picker — because the thing worth
# photographing is a state the app only reaches when someone clicks.
#
# ❗❗ AND BECAUSE THE SCREENSHOT IS THE ONLY CHECK THAT REACHES THIS. `tsc` was
# clean and the nine-image matrix was 74/74 for every one of the three UI
# defects session 31 found, and for the two false sentences session 32 and this
# session found on screen. `.onboarding-manual` styled `input` and not `select`,
# which would have rendered the picker as an unstyled platform default between
# two styled fields — no assertion in the estate looks at that.
#
# ⚠⚠ IT DOES NOT RUN ON THE VIEWPORT, deliberately. :94 is the owner's desktop
# and the app can now complete a real OAuth sign-in; the escalation in
# .devenv/viewport.env is in force. Xvfb in a container has no desktop session
# to contaminate and is reproducible on a machine that is not this one.
#
# ❗ THE STORE IS SCRATCH AND STAYS EMPTY. An empty store is also what
# onboarding NEEDS — `setup_state` reports `needs_onboarding` from the account
# count, so the overlay appears because there is nothing there, not because a
# flag was set. Nothing is typed into the password box and no account is ever
# created, so the keyring and the network are never reached.
#
# ⚠⚠ THE INNER SCRIPT IS WRITTEN TO A FILE AND MOUNTED READ-ONLY rather than
# passed to `bash -c '…'`. An apostrophe in a comment ENDS a single-quoted
# container script, and the alternative is the '"'"' escaping that makes
# shot-accounts.sh's fixture unreadable. Session 32 settled this; this follows it.
#
# Usage: bash packaging/shot-onboarding.sh [path-to-appimage]
#        SEC_X=700 SEC_Y=390 bash packaging/shot-onboarding.sh   # drive the picker
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPIMAGE="${1:-$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage}"
IMAGE="${SHOT_IMAGE:-ubuntu:22.04}"
OUT="$ROOT/dist/shots"
MODE="${LM_MAIL_THEME:-light}"
TAG="${SHOT_TAG:-}"

[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE" >&2; exit 1; }
mkdir -p "$OUT"

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/lm-shot-onboarding.XXXXXX")"
# ⚠ Removes EVERYTHING under the scratch dir rather than a named list — the app
# creates `data` and `cache` as ROOT and a cleanup that names what it expects to
# find cleans up only what you thought of. shot-accounts.sh records the eight
# root-owned leftovers that lesson cost.
cleanup() {
  docker run --rm -v "$SCRATCH:/scratch" "$IMAGE" \
    find /scratch -mindepth 1 -maxdepth 1 -exec rm -rf {} + >/dev/null 2>&1 || true
  rmdir "$SCRATCH" 2>/dev/null || true
}
trap cleanup EXIT

cat > "$SCRATCH/drive.sh" <<'INNER'
#!/usr/bin/env bash
set -eu
apt-get update -qq >/dev/null 2>&1 || true
apt-get install -y -qq --no-install-recommends \
  xvfb xauth dbus-x11 x11-apps imagemagick xdotool \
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

# ⚠⚠ PLAIN `xdotool click`/`key`, NEVER `--window`. `--window` sends the event
# with XSendEvent and the WebKit webview IGNORES synthetic events SILENTLY —
# .devenv/viewport.env records that failing as an application bug for a whole
# debugging session. XTEST is what reaches it.
LM_MAIL_THEME="$MODE" xvfb-run -a --server-args="-screen 0 1400x900x24" \
  dbus-run-session -- bash -c '
    # ⚠⚠ DEFINED IN *THIS* SHELL. It was defined in the parent and called from
    # here, and a nested `bash -c` DOES NOT INHERIT SHELL FUNCTIONS — so all
    # three calls failed with "shot: command not found", no image was written,
    # and THE RIG STILL EXITED 0 because the last command was `kill … || true`.
    # ❗ Caught by looking for the files, not by reading the script. This is the
    # estate rule again — a guard that passes is not a guard that works — with
    # the rig itself as the guard. See the existence check at the end, which is
    # what makes the same mistake impossible to repeat quietly.
    shot() { xwd -root -silent | convert xwd:- "png:/out/$1.png"; chmod 0644 "/out/$1.png"; }

    /opt/app.AppImage >/tmp/app.log 2>&1 &
    app=$!
    # ⚠ Cold WebKit start on a CPU-only container. Photograph early and you
    # capture the default theme instead of the one that was asked for.
    sleep 16

    shot "${TAG}ob-1-empty"

    # 1. An address, so the suggestion tier resolves and the form fills.
    #    ⚠ example.com, which resolves through the WELL-KNOWN tier — no
    #    provider entry, no OAuth, so the password path stays on screen.
    xdotool mousemove "$EMAIL_X" "$EMAIL_Y" click 1
    sleep 1
    xdotool type --delay 60 "someone@example.com"
    sleep 3
    shot "${TAG}ob-2-suggested"

    # 2. Open the manual form, where the picker lives.
    xdotool mousemove "$MANUAL_X" "$MANUAL_Y" click 1
    sleep 2
    shot "${TAG}ob-3-manual"

    # 3. Move the picker to STARTTLS, if told where it is.
    #    ⚠ SKIPPED RATHER THAN GUESSED when SEC_Y is unset: the manual block
    #    changes height with the form above it, so the coordinate is measured
    #    from ob-3 rather than assumed. A click at a guessed position lands on
    #    the port field and types nothing, and the shot would look like the
    #    picker simply did not work.
    if [ -n "${SEC_Y:-}" ]; then
      xdotool mousemove "$SEC_X" "$SEC_Y" click 1
      sleep 2
      shot "${TAG}ob-4-picker-open"
      xdotool key Down
      sleep 1
      xdotool key Return
      sleep 2
      shot "${TAG}ob-5-starttls"
    else
      echo "SEC_Y unset — stopping after ob-3; measure the picker from it"
    fi

    kill $app 2>/dev/null || true
  '

echo "== app log =="
sed -n 1,25p /tmp/app.log 2>/dev/null || true

# ⚠⚠ THE RIG MUST NOT EXIT 0 HAVING PHOTOGRAPHED NOTHING, and the first version
# did exactly that. `set -e` cannot see it: the failures were inside a
# `bash -c` whose final command was `kill … || true`, so the subshell returned
# 0 and the run looked clean. A chain script scraping the exit code would have
# filed "onboarding photographed" against an empty directory.
# ⚠ It checks SIZE as well as existence — `convert` writing a zero-byte or
# near-empty file on a failed capture is the same absence wearing a filename.
expected="${TAG}ob-1-empty ${TAG}ob-2-suggested ${TAG}ob-3-manual"
[ -n "${SEC_Y:-}" ] && expected="$expected ${TAG}ob-4-picker-open ${TAG}ob-5-starttls"
missing=0
for n in $expected; do
  f="/out/$n.png"
  if [ ! -s "$f" ]; then
    echo "MISSING: $f was never written"; missing=$((missing + 1)); continue
  fi
  sz=$(stat -c %s "$f")
  if [ "$sz" -lt 10000 ]; then
    echo "SUSPECT: $f is only ${sz} bytes — a blank or failed capture"
    missing=$((missing + 1))
  else
    echo "ok: $n.png (${sz} bytes)"
  fi
done
[ "$missing" -eq 0 ] || { echo "REFUSING: ${missing} expected shot(s) absent or empty." >&2; exit 4; }
INNER
chmod 0755 "$SCRATCH/drive.sh"

echo "scratch: $SCRATCH"
# ⚠ `--network host` because apt-get cannot install Xvfb without one. What makes
# that safe is that NO ACCOUNT IS EVER CREATED here — the password box is never
# filled and `create_account` is never called, so nothing opens a socket.
docker run --rm --network host \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
  -e MODE="$MODE" -e TAG="$TAG" \
  -e EMAIL_X="${EMAIL_X:-700}" -e EMAIL_Y="${EMAIL_Y:-230}" \
  -e MANUAL_X="${MANUAL_X:-513}" -e MANUAL_Y="${MANUAL_Y:-326}" \
  -e SEC_X="${SEC_X:-700}" -e SEC_Y="${SEC_Y:-}" \
  -v "$APPIMAGE:/opt/app.AppImage:ro" \
  -v "$SCRATCH:/scratch" \
  -v "$SCRATCH/drive.sh:/drive.sh:ro" \
  -v "$OUT:/out" \
  "$IMAGE" bash /drive.sh

echo "shots in $OUT"
