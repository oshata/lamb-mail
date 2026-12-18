#!/usr/bin/env bash
# Assemble and package the Lamb Mail AppImage.
#
# Runs INSIDE the build-base container (Ubuntu 22.04 / glibc 2.35). Building on
# a newer base raises the glibc floor and silently breaks Debian 12 and Ubuntu
# 22.04 users — see docs/11-packaging-appimage.md §2.
#
# Deliberately hand-rolls the dependency closure rather than using linuxdeploy,
# so the exclude list is explicit and reviewable: what we bundle is a security
# and support commitment (we own the CVEs of everything in here).
set -euo pipefail

# ── SELF-GUARD ──────────────────────────────────────────────────────────────
# ⚠⚠ THIS SCRIPT MUTATES SHARED STATE — `target/` and `dist/` — AND UNTIL NOW IT
# WAS SAFE ONLY BECAUSE ITS CALLERS HAPPENED TO TAKE THE LOCK. HANDOFF called
# that "a sentence in the constraints doing a guard's job", and on 2026-08-28 the
# sentence lost: one session ran a raw `docker run … build-appimage.sh` straight
# from a chain script while another session's `perturb-sandbox` had
# crates/lm-app/src/main.rs BACKED UP AND PERTURBED. A live perturbation reached
# a commit, and a nine-image matrix run read a dist/ the other session had built.
#
# ⚠ It cannot check the flock itself: this runs INSIDE the container, where a
# host flock is invisible and TMPDIR is a different filesystem. A lock taken here
# would look like protection and provide none. So the CALLER vouches instead, and
# the only two legitimate callers say who they are:
#
#   LM_BUILD_WRAPPED=1   packaging/build.sh, which holds the host harness lock
#   GITHUB_ACTIONS=true  a CI runner — a fresh VM with no other session on it,
#                        so there is no shared target/ to protect. Exempt
#                        DELIBERATELY, and it is forwarded by appimage.yml on
#                        purpose rather than happening to be present.
#
# ⚠ A determined caller can export the variable and get in. That is fine and is
# the point: the guard exists to catch the documented path being ROUTED AROUND
# by accident, which is what actually happened, not to stop someone who means it.
# LM_BUILD_UNGUARDED=1 is the honest way to say so and is reported in the log.
if [ -z "${LM_BUILD_WRAPPED:-}" ] \
   && [ -z "${GITHUB_ACTIONS:-}" ] \
   && [ -z "${LM_BUILD_UNGUARDED:-}" ]; then
  echo "REFUSING [LM_BUILD_REFUSAL]: build-appimage.sh was run directly." >&2
  echo "  It writes target/ and dist/, which are shared with every harness on" >&2
  echo "  this machine, and it cannot take the host lock from inside the" >&2
  echo "  container. Run the wrapper, which takes the lock and then runs this:" >&2
  echo "      bash packaging/build.sh" >&2
  echo "  (CI is exempt via GITHUB_ACTIONS; LM_BUILD_UNGUARDED=1 overrides.)" >&2
  exit 2
fi
[ -n "${LM_BUILD_UNGUARDED:-}" ] && \
  echo "⚠ LM_BUILD_UNGUARDED set — building without the host lock, on purpose."

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST="$ROOT/dist"
APPDIR="$DIST/Lm-mail.AppDir"
ARCH="${ARCH:-$(uname -m)}"
case "$ARCH" in
  aarch64|arm64)
    ARCH="aarch64"
    TARGET="${TARGET:-aarch64-unknown-linux-gnu}"
    ;;
  *)
    ARCH="x86_64"
    TARGET="${TARGET:-x86_64-unknown-linux-gnu}"
    ;;
esac
MULTIARCH="${ARCH}-linux-gnu"
VERSION="$(sed -nE 's/^version = "([^"]+)".*/\1/p' "$ROOT/Cargo.toml" | head -n1)"
VERSION="${VERSION:-0.0.1}"

say() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }

# Libraries that must come from the host, never the bundle.
#
# glibc/libstdc++/libgcc: bundling them is how you get "version `GLIBC_2.39'
#   not found" on the user's machine — the base image IS the contract.
# graphics/driver stack: bundling breaks GPU acceleration and local-model
#   offload, and mismatches the user's kernel driver.
# dbus/systemd: must match the running session bus.
is_excluded() {
  case "$1" in
    ld-linux*|libc.so.*|libm.so.*|libdl.so.*|libpthread.so.*|librt.so.*|libresolv.so.*|libnsl.so.*|libutil.so.*|libmvec.so.*) return 0 ;;
    libstdc++.so.*|libgcc_s.so.*) return 0 ;;
    libGL.so.*|libGLX.so.*|libGLdispatch.so.*|libEGL.so.*|libGLESv2.so.*|libOpenGL.so.*|libgbm.so.*|libdrm.so.*) return 0 ;;
    libX11.so.*|libX11-xcb.so.*|libxcb*.so.*|libXext.so.*|libXrender.so.*|libXi.so.*|libXfixes.so.*|libXdamage.so.*|libXcomposite.so.*|libXcursor.so.*|libXrandr.so.*|libXinerama.so.*|libXtst.so.*|libXau.so.*|libXdmcp.so.*) return 0 ;;
    # libwayland-client/server ARE driver-coupled, despite looking like plain
    # protocol libraries: Mesa's EGL vendor library (libEGL_mesa.so.0) links
    # both, and Mesa tracks new wayland symbols closely. A bundled 22.04 copy
    # (wayland 1.20) shadows the host's via LD_LIBRARY_PATH and strands the
    # host's own Mesa with undefined symbols —
    # `wl_display_create_queue_with_name` on Fedora 41 (1.23), plus
    # `wl_display_dispatch_queue_timeout` on Fedora 42 (1.24), plus
    # `wl_fixes_interface` on Arch (1.26). glvnd then finds no usable EGL vendor
    # and reports `EGL_BAD_PARAMETER`, which WebKit turns into an abort and the
    # harness reports as "the webview never reported" (rc=2).
    #
    # Bundling them was Finding 2's fix for `libwayland-server.so.0: cannot open
    # shared object file` on a bare container rootfs. That diagnosis was
    # incomplete: the real defect was a test container with no desktop baseline,
    # which Finding 5 fixed properly in prep_for(). Any host with a working EGL
    # stack — a precondition for running a WebKit app at all — already provides
    # these, because its own Mesa links them.
    #
    # libwayland-cursor/egl are NOT in Mesa's link closure and stay bundled.
    libwayland-client.so.*|libwayland-server.so.*) return 0 ;;
    libdbus-1.so.*|libsystemd.so.*|libudev.so.*) return 0 ;;
    # NOTE: libselinux is deliberately NOT excluded, for the same reason as
    # libwayland. glib links it on Debian-family builds, but SELinux is a
    # Debian/Fedora policy choice — Arch ships no libselinux at all, and
    # excluding it produced an outright `error while loading shared libraries:
    # libselinux.so.1` on archlinux:latest. It is a userspace policy-lookup
    # library, not coupled to the kernel or the session, so bundling it is safe.
    # (Its own dependency, libpcre2-8, comes along via the closure walk.)
    libz.so.*|libcap.so.*|libmount.so.*|libblkid.so.*|libuuid.so.*) return 0 ;;
    libasound.so.*|libpulse*.so.*) return 0 ;;
    *) return 1 ;;
  esac
}

# The frontend is built from source when there is one to build. The spike UI is
# a static file with no build step; apps/ui-next is React + Vite. Doing it here
# rather than in tauri.conf's beforeBuildCommand keeps the whole pipeline
# visible in one script, and keeps `cargo build` runnable on its own.
FRONTEND_DIR="$ROOT/apps/ui-next"
if [ -f "$FRONTEND_DIR/package.json" ] && \
   grep -q "apps/ui-next/dist" "$ROOT/crates/lm-app/tauri.conf.json"; then
  say "Building frontend (npm)"
  ( cd "$FRONTEND_DIR" && npm ci --no-audit --no-fund >/dev/null 2>&1 || npm install --no-audit --no-fund >/dev/null 2>&1 )
  ( cd "$FRONTEND_DIR" && npm run build )
fi

say "Building lm-mail (release, ${TARGET})"
cd "$ROOT"
cargo build --release --locked --target "$TARGET"
BIN="$ROOT/target/$TARGET/release/lm-mail"
[ -x "$BIN" ] || { echo "build produced no binary at $BIN" >&2; exit 1; }

say "Assembling AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/lib" "$APPDIR/usr/libexec" \
         "$APPDIR/usr/share/applications" "$APPDIR/usr/share/metainfo" \
         "$APPDIR/usr/share/lm-mail"
cp "$BIN" "$APPDIR/usr/bin/lm-mail"

install -m 0755 "$ROOT/packaging/AppRun" "$APPDIR/AppRun"
install -m 0644 "$ROOT/packaging/lm-mail.desktop" "$APPDIR/lm-mail.desktop"
install -m 0644 "$ROOT/packaging/lm-mail.desktop" "$APPDIR/usr/share/applications/lm-mail.desktop"
install -m 0644 "$ROOT/packaging/io.lambmail.LambMail.metainfo.xml" "$APPDIR/usr/share/metainfo/io.lambmail.LambMail.metainfo.xml"
install -m 0644 "$ROOT/packaging/icon.png" "$APPDIR/lm-mail.png"
cp "$APPDIR/lm-mail.png" "$APPDIR/.DirIcon"
for sz in 16 32 48 64 128 256; do
  mkdir -p "$APPDIR/usr/share/icons/hicolor/${sz}x${sz}/apps"
  cp "$ROOT/packaging/icon.png" "$APPDIR/usr/share/icons/hicolor/${sz}x${sz}/apps/lm-mail.png"
done

say "Resolving dependency closure"
# Transitive closure via repeated ldd over everything already copied in.
copy_deps() {
  local target="$1" changed=1 pass=0
  while [ "$changed" -eq 1 ]; do
    changed=0
    pass=$((pass + 1))
    while read -r name path; do
      [ -n "${path:-}" ] || continue
      [ -f "$path" ] || continue
      is_excluded "$name" && continue
      if [ ! -e "$APPDIR/usr/lib/$name" ]; then
        cp -L "$path" "$APPDIR/usr/lib/$name"
        changed=1
      fi
    done < <(
      { ldd "$target" 2>/dev/null; find "$APPDIR/usr/lib" -name '*.so*' -exec ldd {} \; 2>/dev/null; } \
        | awk '/=> \//{print $1, $3}' | sort -u
    )
    # NOTE: written as an if, not `[ ... ] && break`. As the last statement in
    # the loop body an && list makes the loop (and this function) return 1,
    # which `set -e` then treats as fatal.
    if [ "$pass" -gt 12 ]; then break; fi
  done
  return 0
}
copy_deps "$BIN"

say "Bundling WebKitGTK helper processes"
# Without these the webview never starts. AppRun points WEBKIT_EXEC_PATH here.
WK_LIBEXEC=""
for cand in /usr/libexec/webkit2gtk-4.1 "/usr/lib/${MULTIARCH}/webkit2gtk-4.1"; do
  [ -d "$cand" ] && WK_LIBEXEC="$cand" && break
done
[ -n "$WK_LIBEXEC" ] || { echo "webkit2gtk-4.1 libexec not found" >&2; exit 1; }
mkdir -p "$APPDIR/usr/libexec/webkit2gtk-4.1"
cp -a "$WK_LIBEXEC/." "$APPDIR/usr/libexec/webkit2gtk-4.1/"
# ⚠⚠ DROP WebKitGTK'S DEVELOPER TEST BROWSER, 2026-09-03. The `cp -a` above
# takes the libexec directory WHOLE, and Ubuntu ships `MiniBrowser` in it — a
# standalone browser this app never names and never execs. It was shipping in
# the AppImage AND being written to the user's cache by `lm_relocate::prepare`,
# which copy_trees this directory into <ROOT>/w/k — i.e. into the very directory
# the patched libwebkit2gtk spawns helpers from.
#
# ❗ NOT a live vulnerability: WebKit execs its helpers BY NAME
# (WebKitWebProcess / WebKitNetworkProcess / WebKitGPUProcess) and nothing names
# MiniBrowser. This is 10 §1 hygiene — an executable that loads arbitrary URLs,
# serves no purpose here, and lands in an exec directory is surface carried for
# nothing.
#
# ⚠ MEASURED SAFE, not assumed: the transitive `readelf -d` closure over all 121
# files in usr/lib reaches 100 libraries WITH MiniBrowser and 100 WITHOUT — it
# pulls in ZERO libraries nothing else needs, so removing it changes usr/lib not
# at all. Its whole cost was its own 186,856 bytes.
# ⚠ Removed BEFORE the copy_deps loop below, so the closure never sees it.
# Evidence: docs/spike/minibrowser-bundle-2026-09-03-s35.md
rm -f "$APPDIR/usr/libexec/webkit2gtk-4.1/MiniBrowser"
for helper in "$APPDIR/usr/libexec/webkit2gtk-4.1"/*; do
  [ -f "$helper" ] && [ -x "$helper" ] && copy_deps "$helper"
done
# WebKit resources (injected bundle, gresources) live alongside.
for res in /usr/share/webkitgtk-4.1 "/usr/lib/${MULTIARCH}/webkit2gtk-4.1/injected-bundle"; do
  [ -e "$res" ] && cp -a "$res" "$APPDIR/usr/share/" 2>/dev/null || true
done

say "Bundling loader modules"
# gdk-pixbuf loaders and gio modules are dlopen'd, so ldd never sees them.
PIXBUF_DIR="$(find /usr/lib -maxdepth 4 -type d -path '*gdk-pixbuf-2.0/2.10.0/loaders' 2>/dev/null | head -1 || true)"
if [ -n "$PIXBUF_DIR" ]; then
  mkdir -p "$APPDIR/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders"
  cp -a "$PIXBUF_DIR/." "$APPDIR/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders/"
  for l in "$APPDIR/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders"/*.so; do
    [ -f "$l" ] && copy_deps "$l"
  done
  if command -v gdk-pixbuf-query-loaders >/dev/null 2>&1; then
    GDK_PIXBUF_MODULEDIR="$APPDIR/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders" \
      gdk-pixbuf-query-loaders \
      | sed "s|$APPDIR||g" > "$APPDIR/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"
  fi
fi
GIO_DIR="$(find /usr/lib -maxdepth 4 -type d -name 'modules' -path '*gio*' 2>/dev/null | head -1 || true)"
if [ -n "$GIO_DIR" ]; then
  mkdir -p "$APPDIR/usr/lib/gio/modules"
  cp -a "$GIO_DIR/." "$APPDIR/usr/lib/gio/modules/" 2>/dev/null || true
  for l in "$APPDIR/usr/lib/gio/modules"/*.so; do
    [ -f "$l" ] && copy_deps "$l"
  done
fi

say "Relocating WebKitGTK helper-process path"
# WebKitGTK 2.50 as shipped by Ubuntu has its helper-process directory compiled
# in as an absolute path (/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1) and honours
# NO environment override — WEBKIT_EXEC_PATH does not exist in the library.
# Verified by inspection; see docs/spike/README.md §Finding 3.
#
# Without this the app starts, GTK initialises, and then dies with:
#   "Failed to spawn child process .../WebKitNetworkProcess (No such file or directory)"
#
# The string is patched in place to a *relative* path, NUL-padded to the
# original length. AppRun chdirs to the AppDir so it resolves. A relative path
# is used rather than a fixed /tmp path deliberately: a predictable, world-
# writable absolute path would let a local attacker pre-create it and have
# WebKit exec their binary.
#
# This is a workaround for a packaging limitation, not a fix. The durable fix is
# building WebKitGTK ourselves with a $ORIGIN-relative libexec dir.
WK_LIB="$APPDIR/usr/lib/libwebkit2gtk-4.1.so.0"
if [ -f "$WK_LIB" ]; then
  python3 - "$WK_LIB" "$MULTIARCH" <<'PY'
import sys
from pathlib import Path

p = Path(sys.argv[1])
multiarch = sys.argv[2]
data = bytearray(p.read_bytes())

def patch(old: str, new: str) -> int:
    ob = old.encode()
    if len(new) > len(old):
        raise SystemExit(f"replacement longer than original: {new!r} > {old!r}")
    nb = new.encode() + b"\x00" * (len(ob) - len(new))
    count, i = 0, 0
    while (j := data.find(ob, i)) >= 0:
        data[j:j + len(ob)] = nb
        i, count = j + len(ob), count + 1
    return count

# Longest first: the injected-bundle path contains the libexec path.
n1 = patch(f"/usr/lib/{multiarch}/webkit2gtk-4.1/injected-bundle/",
           "usr/libexec/webkit2gtk-4.1/injected-bundle/")
n2 = patch(f"/usr/lib/{multiarch}/webkit2gtk-4.1",
           "usr/libexec/webkit2gtk-4.1")
if n1 == 0 and n2 == 0:
    raise SystemExit("no WebKit libexec path found to patch — has the build layout changed?")

# NOTE: libwebkit2gtk also carries compiled-in absolute paths to /usr/bin/bwrap
# and /usr/bin/xdg-dbus-proxy for its sandbox. Those are deliberately NOT
# patched: the sandbox cannot be enabled while this relocation is in use (see
# AppRun), so relocating them would only add unreachable code.
p.write_bytes(bytes(data))
print(f"    patched {n1} injected-bundle + {n2} libexec path reference(s)")
PY
else
  echo "    WARNING: bundled libwebkit2gtk not found; skipping relocation" >&2
fi

say "Patching rpaths"
#
# EVERY bundled object gets an $ORIGIN-relative rpath, not just the entry
# points. This is what lets AppRun drop LD_LIBRARY_PATH entirely, and that
# matters for more than tidiness:
#
#   LD_LIBRARY_PATH is inherited by every child process, including ones we do
#   not own. WebKitGTK's sandbox execs the host's helpers, and with our lib dir
#   on the path the host's xdg-dbus-proxy loaded OUR glib 2.72 and died with
#   `undefined symbol: g_once_init_leave_pointer`. The same mechanism is what
#   made Finding 10 possible: the bundle reached into the host's Mesa.
#
#   $ORIGIN rpaths bind our objects to our libraries without saying anything
#   about anyone else's. It is the difference between "these libraries are
#   mine" and "these libraries are everyone's".
#
# RUNPATH (which patchelf sets) applies only to the object that carries it and
# is NOT inherited by its own dependencies, so setting it on the entry points
# alone is not sufficient once LD_LIBRARY_PATH is gone — every .so needs it.
patchelf --set-rpath '$ORIGIN/../lib' "$APPDIR/usr/bin/lm-mail"
for helper in "$APPDIR/usr/libexec/webkit2gtk-4.1"/*; do
  [ -f "$helper" ] && [ -x "$helper" ] && patchelf --set-rpath '$ORIGIN/../../lib' "$helper" 2>/dev/null || true
done
for lib in "$APPDIR/usr/lib"/*.so*; do
  [ -f "$lib" ] && patchelf --set-rpath '$ORIGIN' "$lib" 2>/dev/null || true
done
# dlopen'd module trees sit deeper; point each back at usr/lib.
for m in "$APPDIR/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders"/*.so; do
  [ -f "$m" ] && patchelf --set-rpath '$ORIGIN/../../../' "$m" 2>/dev/null || true
done
for m in "$APPDIR/usr/lib/gio/modules"/*.so; do
  [ -f "$m" ] && patchelf --set-rpath '$ORIGIN/../../' "$m" 2>/dev/null || true
done

say "AppDir contents"
printf '    binary   %s\n' "$(du -sh "$APPDIR/usr/bin/lm-mail" | cut -f1)"
printf '    libs     %s (%d files)\n' "$(du -sh "$APPDIR/usr/lib" | cut -f1)" "$(find "$APPDIR/usr/lib" -name '*.so*' | wc -l)"
printf '    total    %s\n' "$(du -sh "$APPDIR" | cut -f1)"

say "Packaging AppImage"
mkdir -p "$DIST"
OUT="$DIST/Lamb-Mail-${VERSION}-${ARCH}.AppImage"
rm -f "$OUT"
# ARCH is required by appimagetool when it cannot infer it.
RUNTIME_ARGS=()
if [ -f /opt/appimagetool/runtime ]; then
  RUNTIME_ARGS=(--runtime-file /opt/appimagetool/runtime)
fi
ARCH="$ARCH" appimagetool --comp zstd --no-appstream "${RUNTIME_ARGS[@]}" "$APPDIR" "$OUT"
chmod +x "$OUT"

if command -v zsyncmake >/dev/null 2>&1; then
  zsyncmake -o "$OUT.zsync" "$OUT" || true
fi
(cd "$DIST" && sha256sum "$(basename "$OUT")" > SHA256SUMS)
if [ -n "${LM_SIGN_KEY:-}" ] && command -v gpg >/dev/null 2>&1; then
  gpg --batch --yes --armor --detach-sign --local-user "$LM_SIGN_KEY" -o "$OUT.asc" "$OUT"
  gpg --batch --yes --armor --detach-sign --local-user "$LM_SIGN_KEY" -o "$DIST/SHA256SUMS.asc" "$DIST/SHA256SUMS"
fi

# ⚠⚠ STAMP THE ARTEFACT WITH THE SOURCE IT CAME FROM, 2026-08-29. Every build
# in this tree funnels through this file — `build.sh`, and the three
# perturbation harnesses that call it directly — so this is the one place that
# sees every artefact, perturbed or clean, with no list to maintain.
# See lib/provenance.sh for the green-that-was-wrong this exists to stop.
# shellcheck source=packaging/lib/provenance.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/provenance.sh"
lm_stamp_artefact "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1

say "Built $(basename "$OUT") — $(du -h "$OUT" | cut -f1)"
echo "$OUT"
