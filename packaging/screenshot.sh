#!/usr/bin/env bash
# Capture the AppImage rendering under real WebKitGTK, one image per viewing
# mode (docs/03-ui-spec.md §2.1).
#
# `--selftest` proves the engine *accepts* the CSS; only a screenshot proves it
# *renders*. `CSS.supports("backdrop-filter", …)` returning true says nothing
# about whether the blur actually composites, and the OLED rules are entirely
# about what the pixels look like — halation, banding, true black.
#
# Runs headless under Xvfb in a container, so it needs no desktop session. That
# is also its limitation: no window manager, so the window has no frame and the
# unpainted root shows through around it.
#
# Usage: packaging/screenshot.sh [path-to-appimage]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPIMAGE="${1:-$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage}"
IMAGE="${SHOT_IMAGE:-ubuntu:22.04}"
OUT="$ROOT/dist/shots"
MODES="${MODES:-light dark oled}"

[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE" >&2; exit 1; }
mkdir -p "$OUT"

docker run --rm --network host \
  -e https_proxy="${HTTPS_PROXY:-}" -e http_proxy="${HTTPS_PROXY:-}" \
  -e HTTPS_PROXY="${HTTPS_PROXY:-}" -e NO_PROXY="${NO_PROXY:-}" \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
  -e LM_FORCE_HTTPS_MIRRORS="${LM_FORCE_HTTPS_MIRRORS:-}" \
  -e MODES="$MODES" -e SHOTS_WITH_SETTINGS="${SHOTS_WITH_SETTINGS:-oled}" \
  -v "$APPIMAGE:/opt/app.AppImage:ro" \
  -v "$OUT:/out" \
  ${CA_BUNDLE:+-v "$CA_BUNDLE:/tmp/ca-bundle.crt:ro"} \
  "$IMAGE" bash -c '
    set -eu
    if [ -s /tmp/ca-bundle.crt ]; then
      mkdir -p /etc/ssl/certs
      cp /tmp/ca-bundle.crt /etc/ssl/certs/ca-certificates.crt
    fi
    if [ -n "${LM_FORCE_HTTPS_MIRRORS:-}" ]; then
      sed -i "s|http://|https://|g" /etc/apt/sources.list 2>/dev/null || true
    fi
    apt-get update -qq >/dev/null 2>&1 || true
    apt-get install -y -qq --no-install-recommends \
      xvfb xauth dbus-x11 x11-apps imagemagick ca-certificates \
      libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3 \
      libgl1-mesa-dri libegl-mesa0 \
      libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0 \
      libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 \
      libxi6 libxinerama1 libxrandr2 libxrender1 >/dev/null 2>&1

    shoot() {   # shoot <name> <mode> [open-settings]
      local name="$1" mode="$2" settings="${3:-}"
      echo "capturing $name"
      # No --selftest: that flag exits as soon as the report lands, and we need
      # the window to stay up long enough to photograph.
      LM_MAIL_THEME="$mode" LM_MAIL_OPEN_SETTINGS="$settings" \
      xvfb-run -a --server-args="-screen 0 1400x900x24" \
        dbus-run-session -- bash -c "
          /opt/app.AppImage >/tmp/$name.log 2>&1 &
          app=\$!
          # Cold WebKit start on a CPU-only container, plus the on_page_load
          # eval that applies the mode. Capture before it settles and you
          # photograph the default theme instead of the one you asked for.
          sleep 14
          xwd -root -silent | convert xwd:- png:/out/$name.png
          kill \$app 2>/dev/null || true
        "
      chmod 0644 "/out/$name.png" 2>/dev/null || true
    }

    for mode in $MODES; do shoot "mode-$mode" "$mode"; done
    for mode in $SHOTS_WITH_SETTINGS; do shoot "settings-$mode" "$mode" 1; done
    ls -l /out
  '

echo "shots in $OUT"
