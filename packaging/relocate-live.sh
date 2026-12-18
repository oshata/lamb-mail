#!/usr/bin/env bash
# ADR-0008, the SHIPPED path: does the app relocate itself and come up sandboxed?
#
#   bash packaging/relocate-live.sh
#
# Run from the repo root, on the HOST (it drives docker itself). Needs a built
# AppImage at dist/Lamb-Mail-0.0.1-x86_64.AppImage.
#
# ---------------------------------------------------------------------------
# HOW THIS DIFFERS FROM sandbox-relocate.sh, AND WHY BOTH EXIST
#
# `sandbox-relocate.sh` builds ADR-0008's proposed layout BY HAND out of a
# shipped AppDir — cp, patchelf, repatch-webkit-path.py — and asks whether the
# mechanism can work. It answered yes, 3/3, and that is what let the ADR be
# accepted.
#
# It cannot answer whether the SHIPPED CODE does the same thing, because the
# shipped code did not exist. It does now: `lm-relocate` builds the cache and
# the app re-execs into it. This fixture runs the real AppImage, touches
# nothing, and reads the app's own verdict.
#
# ⚠ It runs --privileged, and that is the same limit sandbox-relocate.sh
# carries: a privileged container answers the PATH question honestly and the
# PERMISSION question with root's capabilities. `bwrap` inside bwrap — which is
# WebKit's actual topology — is reachable only there. Whether an UNPRIVILEGED
# user on a stock distribution is permitted is a VM question, and ADR-0008 M8
# already answered it (Ubuntu 24.04 denied, Debian 13 and Arch usable).
#
# ⚠⚠ THE CONTROL IS NOT OPTIONAL. A privileged container could plausibly isolate
# a renderer for reasons of its own, and then row 2 would be green while proving
# nothing. Row 1 runs the SAME container with relocation switched off and
# requires renderer_isolated=false. Without it this fixture would be the vacuous
# pass this project keeps rediscovering.
# ---------------------------------------------------------------------------
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1
APPIMAGE="$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage"
[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE — build first" >&2; exit 1; }

# Mint is the one support image carrying BOTH /usr/bin/bwrap and
# /usr/bin/xdg-dbus-proxy at the paths libwebkit2gtk has compiled in. A helper
# the harness installed would be a weaker fixture than one the distro ships.
IMG=linuxmintd/mint22-amd64:latest

pass=0; fail=0

# run_case <label> <docker-env-args> <pre-command> -> prints the verdict fields
run_case() {
  local label="$1" envs="$2" pre="$3"
  # shellcheck disable=SC2086
  timeout 900 docker run --rm --privileged --shm-size=1g \
    -e HOME=/root -e APPIMAGE_EXTRACT_AND_RUN=1 \
    -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
    -e LANG=en_US.UTF-8 \
    $envs \
    -v "$APPIMAGE:/opt/app.AppImage:ro" "$IMG" bash -c "
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq >/dev/null 2>&1 || true
      apt-get install -y -qq --no-install-recommends xvfb xauth dbus-x11 \
        ca-certificates libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 \
        libdbus-1-3 libgl1-mesa-dri libegl-mesa0 libwayland-client0 \
        libwayland-server0 libx11-6 libx11-xcb1 libxcb1 libxcb-render0 \
        libxcb-shm0 libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 \
        libxi6 libxrandr2 libxrender1 libxtst6 libxkbcommon0 libnss3 \
        fonts-dejavu-core >/dev/null 2>&1 || true
      $pre
      cd /tmp
      xvfb-run -a --server-args='-screen 0 1400x900x24' \
        dbus-run-session -- /opt/app.AppImage --selftest 2>/tmp/err.txt
    " 2>/dev/null
}

# field <json> <path...> — no jq in this harness's dependencies, and the shapes
# are fixed, so grep is honest here.
field() { echo "$1" | grep -o "\"$2\": *\(true\|false\|\"[^\"]*\"\)" | head -1 | sed 's/.*: *//; s/"//g'; }

check() { # check <label> <field> <want> <got>
  if [ "$3" = "$4" ]; then
    printf '  %-28s %-22s want %-12s got %-12s ✓\n' "$1" "$2" "$3" "$4"
    pass=$((pass+1))
  else
    printf '  %-28s %-22s want %-12s got %-12s ✗\n' "$1" "$2" "$3" "$4"
    fail=$((fail+1))
  fi
}

echo "== ADR-0008, shipped path — $IMG, privileged =="
echo

# --- Row 1. THE CONTROL ----------------------------------------------------
# Same image, same privileges, relocation switched off. If this shows an
# isolated renderer then the container is doing the isolating and row 2 means
# nothing.
echo "Row 1 — CONTROL: relocation disabled, in the same privileged container"
OUT1="$(run_case control "-e LM_MAIL_NO_RELOCATE=1" "true")"
check "control" "ok"                "true"     "$(field "$OUT1" ok)"
check "control" "mode"              "fallback" "$(field "$OUT1" mode)"
check "control" "renderer_isolated" "false"    "$(field "$OUT1" renderer_isolated)"
echo

# --- Row 2. THE SHIPPED PATH -----------------------------------------------
echo "Row 2 — the app relocating itself"
OUT2="$(run_case live "" "true")"
check "relocated" "ok"                 "true"      "$(field "$OUT2" ok)"
check "relocated" "mode"               "relocated" "$(field "$OUT2" mode)"
check "relocated" "sandbox_capability" "usable"    "$(field "$OUT2" sandbox_capability)"
check "relocated" "sandbox_requested"  "true"      "$(field "$OUT2" sandbox_requested)"
check "relocated" "renderer_isolated"  "true"      "$(field "$OUT2" renderer_isolated)"
echo "  namespaces isolated: $(echo "$OUT2" | tr -d ' \n' | grep -o '"isolated_namespaces":\[[^]]*\]')"
echo

# --- Row 3. The budget refusal ---------------------------------------------
# ⚠ A home directory too long for the compiled-in slot must DEGRADE, not crash.
# ADR-0008 requires the implementation to fail loudly rather than write a
# shortened exec path; loudly means "reported and unsandboxed", not "no app".
echo "Row 3 — an over-long cache root degrades instead of failing"
LONG="/root/$(printf 'x%.0s' $(seq 1 60))"
OUT3="$(run_case toolong "-e XDG_CACHE_HOME=$LONG" "mkdir -p $LONG")"
check "over-long root" "ok"                "true"     "$(field "$OUT3" ok)"
check "over-long root" "mode"              "fallback" "$(field "$OUT3" mode)"
check "over-long root" "renderer_isolated" "false"    "$(field "$OUT3" renderer_isolated)"
if echo "$OUT3" | grep -q "compiled-in slot allows"; then
  printf '  %-28s %-22s %s\n' "over-long root" "reason names the fix" "✓"; pass=$((pass+1))
else
  printf '  %-28s %-22s %s\n' "over-long root" "reason names the fix" "✗"; fail=$((fail+1))
  echo "$OUT3" | grep -A 4 '"relocation"' | sed 's/^/      /'
fi
echo

# --- Row 4. The permissions refusal ----------------------------------------
# ⚠ The relocated app is EXECUTED from the cache, so a cache another local user
# can write is a cache another local user chooses the binary from.
echo "Row 4 — a world-writable cache is refused"
OUT4="$(run_case perms "" "mkdir -p /root/.cache/lmm && chmod 0777 /root/.cache/lmm")"
check "0777 cache" "ok"                "true"     "$(field "$OUT4" ok)"
check "0777 cache" "mode"              "fallback" "$(field "$OUT4" mode)"
check "0777 cache" "renderer_isolated" "false"    "$(field "$OUT4" renderer_isolated)"
echo

echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
