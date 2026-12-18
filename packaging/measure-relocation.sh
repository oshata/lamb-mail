#!/usr/bin/env bash
# Measure the constraints ADR-0008 rests on, so they are numbers rather than
# estimates. Reproduces the "Measurements" section of
# docs/adr/0008-webkitgtk-relocation-strategy.md.
#
# Run from the repo root, on the HOST (it drives docker itself). Needs a built
# AppDir at dist/Lm-mail.AppDir — see docs/spike/local-verification.md §3.
#
# This measures the COSTS of the proposed relocation. It cannot measure the
# thing the ADR actually turns on — whether the WebKit sandbox comes up from an
# absolute-path relocation — because containers restrict user namespaces, so a
# sandbox test here would measure the container. That needs a real session.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1
APPDIR=dist/Lm-mail.AppDir
[ -d "$APPDIR" ] || { echo "no AppDir at $APPDIR — build first" >&2; exit 1; }

IMG=lm-mail/build-base:22.04

echo "== M1. Compiled-in helper path strings =="
docker run --rm "$IMG" bash -lc '
  LIB=$(ls /usr/lib/x86_64-linux-gnu/libwebkit2gtk-4.1.so.0* | head -1)
  strings -a "$LIB" | grep -E "^/usr/lib/x86_64-linux-gnu/webkit2gtk-4\.1" | sort -u |
    while read -r s; do printf "  %3d bytes  %s\n" "${#s}" "$s"; done'

echo
echo "== M2. Minimal cache layout: does it resolve? =="
# The suffix exists only to satisfy the helpers rpath. We set that rpath, so we
# can make the suffix 2 bytes instead of 15 and spend the difference on the
# cache root. Verified rather than assumed.
docker run --rm -v "$ROOT:/work" -w /work "$IMG" bash -lc '
  A=/work/dist/Lm-mail.AppDir
  R=/tmp/aaaaaaaaaaaaaaaaaaaaaaaaaaaa    # stand-in cache root, at the limit
  mkdir -p "$R/lib" "$R/w"
  cp -a "$A/usr/lib/." "$R/lib/" 2>/dev/null
  cp -a "$A/usr/libexec/webkit2gtk-4.1/." "$R/w/"
  L="$R/w"
  printf "  libexec abs path : %s (%d bytes, budget 40)\n" "$L" "${#L}"
  printf "  injected-bundle  : %d bytes (budget 57)\n" "$(( ${#L} + 17 ))"
  for h in "$L"/*; do [ -f "$h" ] && [ -x "$h" ] && patchelf --set-rpath "\$ORIGIN/../lib" "$h" 2>/dev/null; done
  for h in WebKitWebProcess WebKitNetworkProcess; do
    [ -e "$L/$h" ] || { echo "  MISSING $h"; continue; }
    printf "  %-22s rpath=%-20s unresolved=%s\n" "$h" \
      "$(patchelf --print-rpath "$L/$h")" "$(ldd "$L/$h" 2>/dev/null | grep -c "not found")"
  done
  "$L/WebKitWebProcess" --help >/dev/null 2>&1
  echo "  WebKitWebProcess exec rc=$? (127 would mean the loader failed)"
  rm -rf "$R"'

echo
echo "== M3. What has to be copied, and what it costs =="
du -sh "$APPDIR/usr/lib" "$APPDIR/usr/libexec" 2>/dev/null | sed 's/^/  /'
du -sb "$APPDIR/usr/lib" "$APPDIR/usr/libexec" | awk '{s+=$1} END {printf "  total: %.1f MiB must exist inside the sandbox\n", s/1048576}'
T=$(mktemp -d)
sync; start=$(date +%s.%N); cp -a "$APPDIR/usr" "$T/usr"; sync; end=$(date +%s.%N)
printf "  cp -a: %.3fs (warm page cache; disk-bandwidth bound)\n" "$(echo "$end - $start" | bc)"
rm -rf "$T"

echo
echo "== M4. Sandbox helpers across the support matrix =="
echo "   (absent = a usable NEGATIVE fixture for the degradation path)"
for img in ubuntu:22.04 ubuntu:24.04 debian:12 debian:13 fedora:41 fedora:42 \
           archlinux:latest opensuse/tumbleweed linuxmintd/mint22-amd64; do
  r=$(docker run --rm "$img" sh -c '
        for b in bwrap xdg-dbus-proxy; do
          printf "%s=%s " "$b" "$(command -v $b >/dev/null 2>&1 && echo yes || echo NO)"
        done' 2>/dev/null)
  printf '  %-28s %s\n' "$img" "$r"
done
