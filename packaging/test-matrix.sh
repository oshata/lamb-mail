#!/usr/bin/env bash
# covers: crates apps packaging/build-appimage.sh
# ⚠⚠ BROADENED 2026-08-27 FROM `crates/lm-app apps/ui-next
# packaging/build-appimage.sh`, WHICH UNDER-DECLARED WHAT THIS MEASURES. This
# harness launches the PACKAGED APPIMAGE and runs its 75-check self-test, and
# that binary is linked from EVERY crate. The old line was demonstrably too
# narrow: among the 75 checks are "the store's sort keys order the way this
# webview does" (`lm-store`) and "an explicit locale gives the CLDR order, and
# C/POSIX is refused" (`lm-collate`) — neither crate was declared.
#
# ❗❗ AND THIS HARNESS IS THE MORE DANGEROUS OF THE TWO, because unlike
# `tripwires.sh` IT HAS NO REFUSAL GUARD. It runs against whatever AppImage is
# sitting in dist/ and prints a per-image PASS table. A commit touching only
# `lm-imap` or `lm-store` would leave `harness-staleness.sh` reporting this
# harness "current" while it validated an artefact that PREDATES the code —
# nine green rows about the wrong binary, with nothing refusing.
# The header below already admitted "it goes stale the same way" and relied on
# the tracker to catch it. The tracker could not, because this line was wrong.
#
# ⚠ The cost, stated: this now goes STALE on every crate commit, and clearing it
# means a nine-image run. That is the honest price of the claim it makes.
# ⚠ A guard of tripwires' kind would be the better fix and is NOT done here —
# it is a change to what this harness refuses, which deserves its own pass.
# evidence: docs/spike/matrix-*.log docs/spike/test-matrix-*.log
# Run from the repo root, on the HOST (it drives docker itself).
# ⚠ Read by `harness-staleness.sh`. This file is not a `perturb-*` harness but
# it goes stale the same way: the packaged self-test claim is only as current as
# the last run against the crates it exercises.
# Launch-test the AppImage across the distribution support matrix.
#
# Answers risk R1: does a Tauri + bundled-WebKitGTK AppImage actually start and
# render on a machine that is not the build machine? Runs the app headless
# under Xvfb with --selftest, which reports a JSON verdict and exits non-zero
# if the webview failed to start or a required CSS capability is missing.
#
# Usage: packaging/test-matrix.sh [path-to-appimage]
set -uo pipefail


# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# Two Claude sessions drove this tree at once on 2026-08-28 and put a live
# perturbation into a commit. A nested call (perturb-* driving test-matrix)
# inherits the lock and proceeds; an unrelated second runner is refused.
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock test-matrix

# ⚠ Sourced EXPLICITLY even though `harness-lock.sh` already pulls it in. Both
# refusals below are this file's own, and inheriting the function through
# another file's implementation detail is how a refusal loses its marker the day
# somebody moves the lock line.
. "$(dirname "${BASH_SOURCE[0]}")/lib/refusal.sh"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -nE 's/^version = "([^"]+)".*/\1/p' "$ROOT/Cargo.toml" | head -n1)"
APPIMAGE="${1:-$ROOT/dist/Lamb-Mail-${VERSION:-0.1.0}-x86_64.AppImage}"
RESULTS="$ROOT/dist/matrix-results"
mkdir -p "$RESULTS"

# ❗❗ `exit 1` UNTIL 2026-08-28, AND THAT WAS A FALSE PASS. There is no
# artefact, so nothing was measured — but the three perturbation harnesses that
# drive this one read any non-zero exit as "the perturbation went red ✓". A run
# with no AppImage at all scored a pass for every row. Every sibling script
# spells this identical condition `exit 2` (`tripwires.sh`,
# `collate-locale-matrix.sh`, `sleep-live.sh`); this one did not.
[ -f "$APPIMAGE" ] || lm_refuse "no AppImage at $APPIMAGE" "Build it first — see .devenv/viewport.env's BUILD_HINT."

# ⚠⚠ REFUSING ON A STALE ARTEFACT — the guard tripwires.sh and sleep-live.sh
# have had, and this harness went without until 2026-08-27.
#
# THIS WAS THE DANGEROUS ONE OF THE THREE. `tripwires` refuses; `sleep-live`
# refuses; this printed NINE GREEN ROWS about whatever AppImage happened to be
# sitting in a gitignored directory. Its own header already said it "goes stale the
# same way" and relied on `harness-staleness.sh` to catch it — which could not,
# because its `# covers:` line named three paths while the artefact is linked
# from every crate. Both halves are fixed; this is the second half.
#
# ⚠ REFUSE (exit 2), never warn. A warning above a table of PASS rows is read as
# a table of PASS rows.
# ⚠ mtime against a COMMIT time, deliberately mixed: the artefact is gitignored
# so it has no commit, and source mtimes are meaningless after a checkout. "Was
# this built after the last thing that could have changed it" is the question.
# ⚠ A build from uncommitted work is NEWER than the last commit and passes —
# correctly. This catches a stale artefact, not an unclean tree.
#
# ❗❗ WHY exit 2 AND NOT exit 1, AND WHY THE ESCAPE HATCH EXISTS.
# `perturb-sandbox`, `perturb-selftest-gate` and `perturb-collate` drive this
# harness AGAINST A DELIBERATELY PERTURBED BUILD and read ANY non-zero exit as
# "the perturbation went red ✓". A refusal would therefore be indistinguishable
# from a caught perturbation — a FALSE PASS, and precisely the class of defect
# this guard exists to remove. In practice they rebuild immediately before
# calling, so the artefact is newer than any commit and the guard cannot fire;
# `LM_MATRIX_STALE_OK` is the explicit, greppable way to say so rather than
# leaving it to a timing coincidence nobody wrote down.
# ⚠ Verified by RUNNING all three after this guard landed, not by reasoning
# about mtimes — see the session-20 evidence logs.
#
# ✅⚠ CORRECTED IN PLACE 2026-08-28. *"In practice they rebuild immediately
# before calling"* was the whole defence and it was never a guarantee — session
# 21 then added a harness lock whose refusal ALSO exits here, and that one does
# not care whether anybody rebuilt. The indistinguishability above is now
# closed at the READER rather than argued away at the writer: `lm_refuse` marks
# every refusal and `lib/nested-matrix.sh` classifies `refused` apart from
# `red`. The escape hatch stays, because "I meant to test a perturbed build" is
# still worth saying out loud.
if [ "${LM_MATRIX_STALE_OK:-0}" != 1 ]; then
  NEWEST=$(git log -1 --format=%ct -- crates apps packaging/build-appimage.sh 2>/dev/null)
  if [ -n "${NEWEST:-}" ]; then
    BUILT=$(stat -c %Y "$APPIMAGE" 2>/dev/null || echo 0)
    if [ "$BUILT" -lt "$NEWEST" ]; then
      lm_refuse "$APPIMAGE was built $(date -d "@$BUILT" '+%F %T'), but the newest" \
        "commit touching crates/, apps/ or build-appimage.sh is $(date -d "@$NEWEST" '+%F %T')." \
        "Every row below would be a PASS about an artefact that predates the code." \
        "Rebuild first — see .devenv/viewport.env's BUILD_HINT." \
        "(A harness that intends to test a perturbed build sets LM_MATRIX_STALE_OK=1.)"
    fi
  fi
fi

# ⚠⚠ AND REFUSE ON AN ARTEFACT BUILT FROM DIFFERENT SOURCE — the other half of
# the rule above, added 2026-08-29 after a green that was wrong. The guard above
# is a RECENCY guard: it catches an artefact BEHIND the source and passes one
# that is AHEAD of it. A perturbation harness rebuilds from a perturbed tree and
# then restores crates/, leaving an artefact newer than every commit and built
# from source that no longer exists. See packaging/lib/provenance.sh.
# shellcheck source=packaging/lib/provenance.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/provenance.sh"
lm_require_artefact_provenance "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" "test-matrix"

# image|package-manager prep command
#
# This default list IS the support matrix, and is kept identical to the one in
# .github/workflows/appimage.yml — the two must not drift, because this script
# is now the only thing that runs it (see docs/spike/local-verification.md).
#
# Set MATRIX to narrow a run, e.g. MATRIX='archlinux:latest|pacman'.
MATRIX="${MATRIX:-}"
if [ -z "$MATRIX" ]; then
  MATRIX=$(cat <<'EOF'
ubuntu:22.04|apt
ubuntu:24.04|apt
debian:12|apt
debian:13|apt
fedora:41|dnf
fedora:42|dnf
archlinux:latest|pacman
opensuse/tumbleweed|zypper
linuxmintd/mint22-amd64|apt
EOF
)
fi

# Prep provisions a *desktop baseline*: an X server, a session bus, and the
# graphics/X client libraries that every Linux desktop capable of running any
# GUI application already has. A bare container rootfs has none of these, which
# is not representative of the target machine.
#
# The line this draws matters. Driver-coupled libraries (libGL, libEGL, libgbm,
# libdrm) and X client libraries must come from the host — bundling libGL would
# break GPU acceleration and local-model offload. Everything above that line
# (GTK, WebKitGTK, glib, and their closure) is bundled and must NOT appear here.
# If a run only passes after adding a non-baseline package, that is a packaging
# bug in build-appimage.sh, not a missing test fixture.
#
# ⚠⚠ FONTS ARE PART OF THE BASELINE, ADDED 2026-08-28, AND THEIR ABSENCE HAD
# BEEN INVISIBLE SINCE THIS FILE WAS WRITTEN. A bare rootfs has no fonts, so
# `system-ui` resolved to nothing and EVERY GLYPH RENDERED AT ZERO ADVANCE
# WIDTH on eight of the nine images. Measured, not inferred: a span containing
# "Favourites" reported `getBoundingClientRect()` of 0x12 — correct height, no
# width — on ubuntu:22.04, while linuxmintd/mint22 (a desktop image that ships
# fonts) reported normal widths and was the single PASS.
#
# ❗ WHAT THAT MEANS FOR EVERY GREEN THIS MATRIX HAS EVER PRINTED: any claim
# about LAYOUT involving text was made about a page where text occupied no
# space. Nothing caught it because no check had ever measured text geometry —
# the colour, class and semantic checks are all unaffected, which is why the
# matrix looked healthy. The first check to measure a width found it
# immediately, and read as a defect in the check for two rounds.
#
# ⚠ This follows from the baseline argument above rather than extending it: a
# real desktop always has fonts, so an image without them is not representative
# of the target machine. Same reason X and the session bus are here.
#
# Every step is non-fatal; the harness asserts on `xvfb-run` existing at the
# end rather than on any individual command, so a noisy-but-working package
# manager does not fail the run.
#
# Packages are installed ONE AT A TIME. Every package manager here aborts the
# whole transaction when a single name does not resolve, and names drift between
# distributions and releases (openSUSE Tumbleweed has no `xorg-x11-server-Xvfb`;
# a batch install of the old list left the image with no Xvfb at all and the run
# failed at prep with rc=3). Installing individually means a stale name costs one
# package, not the baseline.
prep_for() {
  local refresh one pkgs
  case "$1" in
    apt)
      refresh='apt-get update -qq >/dev/null 2>&1 || true'
      one='apt-get install -y -qq --no-install-recommends'
      # libgl1-mesa-dri / libegl-mesa0 carry the Gallium drivers. Without a
      # driver Mesa cannot create an EGL display at all, and WebKit aborts.
      pkgs='xvfb xauth dbus-x11 ca-certificates
            libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3
            libgl1-mesa-dri libegl-mesa0 libwayland-client0 libwayland-server0
            libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0
            libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3
            libxi6 libxinerama1 libxrandr2 libxrender1
            fontconfig fonts-dejavu-core' ;;
    dnf)
      refresh='true'
      one='dnf install -y -q'
      # mesa-dri-drivers is the Fedora split-out of the Gallium drivers, and is
      # what mesa-libEGL alone does not give you. Omitting it produced
      # "Could not create default EGL display: EGL_BAD_PARAMETER. Aborting..."
      # on fedora:41 and fedora:42, which the app reports as a webview timeout.
      pkgs='xorg-x11-server-Xvfb xorg-x11-xauth dbus-x11 dbus-daemon
            mesa-libEGL mesa-libGL mesa-libgbm mesa-dri-drivers
            libglvnd-egl libglvnd-gles libdrm dbus-libs libwayland-client libwayland-server
            libX11 libX11-xcb libxcb libXcomposite libXcursor libXdamage
            libXext libXfixes libXi libXinerama libXrandr libXrender
            fontconfig dejavu-sans-fonts' ;;
    pacman)
      refresh='pacman -Sy --noconfirm --quiet >/dev/null 2>&1 || true'
      one='pacman -S --noconfirm --needed --quiet'
      # Arch ships the Gallium drivers inside `mesa` itself.
      pkgs='xorg-server-xvfb xorg-xauth dbus
            mesa libglvnd wayland libdrm libx11 libxcb libxcomposite libxcursor
            libxdamage libxext libxfixes libxi libxinerama libxrandr libxrender
            fontconfig ttf-dejavu' ;;
    zypper)
      refresh='zypper --non-interactive --gpg-auto-import-keys refresh >/dev/null 2>&1 || true'
      # --no-recommends is an `install` option, NOT a global one. Current
      # Tumbleweed rejects the whole command with "The flag --no-recommends is
      # not known" when it appears before the subcommand, so every package in
      # the loop failed and prep exited 3. The per-package loop reported each as
      # "no package X on this distro", which read like 29 stale names rather
      # than one misplaced flag.
      one='zypper --non-interactive install --no-recommends'
      # Both Xvfb spellings are listed: which one exists has changed across
      # Tumbleweed snapshots, and the individual-install loop tolerates the miss.
      # gawk: Tumbleweed's base image has no awk, and `xvfb-run` is a shell
      # script that parses its own arguments with it — without gawk it dies at
      # "line 42: awk: command not found" before ever starting Xvfb.
      #
      # libxcb-render0/libxcb-shm0: openSUSE splits these out of libxcb, where
      # Fedora and Arch ship them inside it. They are part of the documented
      # 20-library host contract (Finding 4) and are correctly NOT bundled, so
      # the baseline has to name them explicitly, exactly as the apt list does.
      pkgs='xvfb-run xorg-x11-server-Xvfb xorg-x11-server xauth gawk
            dbus-1-x11 dbus-1-daemon dbus-1-tools
            Mesa-libEGL1 Mesa-libGL1 Mesa-dri Mesa-gallium libgbm1 libglvnd
            libdrm2 libdbus-1-3 libX11-6 libX11-xcb1 libxcb1 libXcomposite1
            libxcb-render0 libxcb-shm0
            libXcursor1 libXdamage1 libXext6 libXfixes3 libXi6 libXinerama1
            libXrandr2 libXrender1 libwayland-client0 libwayland-server0
            fontconfig dejavu-fonts' ;;
    *)
      refresh='true'; one='true'; pkgs='' ;;
  esac
  # The lists above are written multi-line for readability; collapse to a single
  # line so the `for p in $pkgs` below is one command, not one per line.
  # shellcheck disable=SC2086
  pkgs="$(echo $pkgs)"
  cat <<PREP
# Trust bootstrap for TLS-intercepting proxies; no-op elsewhere.
if [ -s /tmp/ca-bundle.crt ]; then
  mkdir -p /etc/ssl/certs /etc/pki/tls/certs 2>/dev/null || true
  cp /tmp/ca-bundle.crt /etc/ssl/certs/ca-certificates.crt 2>/dev/null || true
  cp /tmp/ca-bundle.crt /etc/pki/tls/certs/ca-bundle.crt 2>/dev/null || true
fi
# Some environments only relay 443; switch apt/zypper mirrors to HTTPS if so.
if [ -n "\${LM_FORCE_HTTPS_MIRRORS:-}" ]; then
  for f in /etc/apt/sources.list /etc/apt/sources.list.d/*.sources /etc/apt/sources.list.d/*.list; do
    [ -f "\$f" ] && sed -i 's|http://|https://|g' "\$f" 2>/dev/null || true
  done
fi
$refresh
for p in $pkgs; do
  $one "\$p" >/dev/null 2>&1 || echo "  (prep: no package \$p on this distro)" >&2
done
if ! command -v xvfb-run >/dev/null 2>&1; then
  echo "PREP FAILED: could not install xvfb — test harness issue, not an app failure" >&2
  exit 3
fi
PREP
}

pass=0; fail=0; summary=""

while IFS='|' read -r image pm; do
  [ -n "${image:-}" ] || continue
  case "$image" in \#*) continue ;; esac

  name="$(echo "$image" | tr '/:' '__')"
  echo "=============================================================="
  echo "  $image"
  echo "=============================================================="

  # APPIMAGE_EXTRACT_AND_RUN avoids needing FUSE inside the container.
  # dbus-run-session gives WebKit a session bus; without one it warns loudly
  # and some features degrade.
  #
  # LANG is PINNED, and that is a fix rather than a convenience. This harness
  # never controlled the locale, so it was testing whatever each base image
  # happened to set: `archlinux:latest` ships `LANG=C.UTF-8` and the other
  # eight leave it unset. ICU resolves both C and POSIX to `en-US-u-va-posix`,
  # whose collation is codepoint-ish, and WebKitGTK feeds JSC from GLib's
  # language list rather than from ICU's default, so the two groups disagreed
  # about the DEFAULT LOCALE while agreeing about everything else. That is the
  # whole of Findings 12 and 14, seen from the harness side: nine images
  # running two different locales and a check that could not say so.
  #
  # The app now follows the user's locale on purpose (NFR-8, `lib/collate.ts`),
  # which means an unpinned harness would be asserting a moving target. Pinned,
  # the matrix asks one question — "does the shipped binary order this locale
  # identically on nine distributions" — and the locale-independent half is
  # asserted separately by the pure-logic checks, which drive explicit locales
  # and never consult the environment at all.
  out="$(docker run --rm --network host \
      -e https_proxy="${HTTPS_PROXY:-}" -e http_proxy="${HTTPS_PROXY:-}" \
      -e HTTPS_PROXY="${HTTPS_PROXY:-}" -e NO_PROXY="${NO_PROXY:-}" \
      -e APPIMAGE_EXTRACT_AND_RUN=1 \
      -e LANG="${LM_MATRIX_LANG:-en_US.UTF-8}" \
      -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
      -e LM_MAIL_OPEN_COMPOSE=1 \
      -e LM_FORCE_HTTPS_MIRRORS="${LM_FORCE_HTTPS_MIRRORS:-}" \
      -v "$APPIMAGE:/opt/app.AppImage:ro" \
      ${CA_BUNDLE:+-v "$CA_BUNDLE:/tmp/ca-bundle.crt:ro"} \
      "$image" bash -c "
        $(prep_for "$pm")
        export APPIMAGE_EXTRACT_AND_RUN=1
        cd /tmp
        xvfb-run -a --server-args='-screen 0 1400x900x24' \
          dbus-run-session -- /opt/app.AppImage --selftest
      " 2>&1)"
  rc=$?

  echo "$out" > "$RESULTS/$name.log"

  # The APP's verdict is the `"ok"` field it prints, not the exit code of the
  # pipeline that hosted it. Those disagree: `xvfb-run` kills its X server on the
  # way out and exits non-zero when the server has already gone —
  #
  #   /usr/bin/xvfb-run: line 186: kill: (141) - No such process
  #
  # — which surfaced as rc=1 on three of nine images while the app itself
  # reported ok=true with every check passing. rc=1 means "a required capability
  # is missing", so that is precisely the misclassification this harness exists
  # to prevent, made by the harness itself.
  #
  # So: trust the JSON when there is one, and fall back to the exit code only
  # when the app never reported — which is the rc=2 case the exit codes are
  # genuinely good at.
  # §7 opens a second WebviewWindow, which means a SECOND WebKitGTK webview
  # spawning its own helper processes through the relocated relative libexec path
  # (spike Finding 3). That is real new load on the workaround, so every image
  # exercises it: LM_MAIL_OPEN_COMPOSE above asks for the window, and --selftest
  # holds its exit until that window renders or times out.
  compose="$(echo "$out" | grep -c 'COMPOSE_WINDOW_READY')"
  # ⚠ ADDED 2026-08-19. The line above asserts the compose window RENDERED; it
  # never asserted what it rendered — and the window shipped with NO window
  # controls, under `decorations: false`, so the app offered no way to close it
  # at all. Only a window manager that happened to bind Alt+F4 got out of it.
  # Found by looking at the rig, invisible to nine green images.
  compose_controls="$(echo "$out" | grep -o 'COMPOSE_WINDOW_READY .*controls=[0-9]*' \
                       | grep -o 'controls=[0-9]*$' | cut -d= -f2 | head -1)"

  # OBSERVED 2026-08-12 on fedora:41 and archlinux:latest, after months of this
  # being untested code guarding a failure seen once. Cause, read from the log
  # tail rather than assumed:
  #
  #   /usr/bin/xvfb-run: line 186: kill: (140) - No such process
  #
  # xvfb-run failing to kill an Xvfb that had already exited, AFTER the app
  # printed ok:true and both webviews rendered. The branch was right.
  #
  # ⚠️ It cannot tell that race apart from an app that prints a clean verdict
  # and then crashes on exit — both look like "rc != 0 after ok:true". A
  # non-zero exit here is still worth reading the log tail for, which is why
  # the message says "see log tail" rather than just swallowing it.
  verdict="$(echo "$out" | grep -o '"ok": *\(true\|false\)' | head -1 | grep -o '\(true\|false\)')"
  if [ "$verdict" = "true" ] && [ $rc -ne 0 ]; then
    echo "  (harness exited $rc after a clean app verdict — see log tail; treating as pass)"
    rc=0
  elif [ "$verdict" = "false" ]; then
    rc=1
  fi

  if [ $rc -eq 0 ]; then
    wk=$(echo "$out" | grep -o '"webkit_version": *"[^"]*"' | head -1 | cut -d'"' -f4)
    optf=$(echo "$out" | grep -o '"optional_failed": *[0-9]*' | head -1 | grep -o '[0-9]*$')
    if [ "${compose:-0}" -lt 1 ]; then
      echo "  FAIL — main window passed but the compose window never rendered"
      echo "$out" | tail -8 | sed 's/^/    /'
      summary="${summary}FAIL  $image  (second webview never rendered)\n"
      fail=$((fail+1))
      continue
    fi
    # §3.1: a control the app does not draw does not exist.
    if [ "${compose_controls:-0}" -lt 1 ]; then
      echo "  FAIL — the compose window drew no window controls, so it cannot be closed"
      echo "$out" | grep 'COMPOSE_WINDOW_READY' | sed 's/^/    /'
      summary="${summary}FAIL  $image  (compose window has no close control)\n"
      fail=$((fail+1))
      continue
    fi
    # The collation pair, printed on the verdict line because a green run
    # cannot otherwise say which case it exercised: under the default pin the
    # session resolves to a real locale and the POSIX fallback never fires,
    # while under LM_MATRIX_LANG=C.UTF-8 it fires on all nine. Identical green,
    # different evidence. `env=…-u-va-posix` with `use=en` is the fallback
    # working; `env` and `use` equal is it not being needed.
    cenv=$(echo "$out" | grep -o '"environment": *"[^"]*"' | head -1 | cut -d'"' -f4)
    cuse=$(echo "$out" | grep -o '"effective": *"[^"]*"' | head -1 | cut -d'"' -f4)
    # The renderer's containment, recorded per image because it has otherwise
    # been measured exactly ONCE, by hand, on one desktop (real-desktop.md §4).
    # `iso=no` is the expected answer today and is not a failure: the relative
    # helper-path relocation makes the sandbox impossible to enable at all
    # (Finding 3). `bwrap` is ADR-0008's new host dependency — absent on eight
    # of these images and present on Mint, which is what makes the degradation
    # path gateable here without a desktop.
    biso=$(echo "$out" | grep -o '"renderer_isolated": *\(true\|false\)' | head -1 | grep -o '\(true\|false\)')
    bwrap=$(echo "$out" | grep -o '"bwrap": *\(true\|false\)' | head -1 | grep -o '\(true\|false\)')
    scap=$(echo "$out" | grep -o '"sandbox_capability": *"[a-z]*"' | head -1 | sed 's/.*"\([a-z]*\)"$/\1/')
    [ "$biso" = "true" ] && biso=yes || biso=no
    [ "$bwrap" = "true" ] && bwrap=present || bwrap=absent
    # ⚠ ASSERTED, not merely printed. ADR-0008 M4's table is the fixture the
    # degradation path will be gated on, and a fixture nobody checks is a fixture
    # that rots: if Mint stopped shipping bwrap, or one of the other eight
    # started, the "eight negative, one positive" property M4 relies on would be
    # gone and nothing would say so.
    case "$image" in
      linuxmintd/*) want_bwrap=present ;;
      *)            want_bwrap=absent  ;;
    esac
    if [ "$bwrap" != "$want_bwrap" ]; then
      echo "  FAIL — expected bwrap=$want_bwrap on $image, got $bwrap"
      echo "    ADR-0008 M4 measured eight images without bwrap and Mint with it, and"
      echo "    that split is what makes the degradation path gateable here. It has"
      echo "    changed. Re-measure and update M4 rather than relaxing this."
      summary="${summary}FAIL  $image  (bwrap fixture changed: expected $want_bwrap, got $bwrap)\n"
      fail=$((fail+1))
      continue
    fi

    # ⚠⚠ PRESENCE IS NOT CAPABILITY, and treating them as the same thing is the
    # defect this assertion exists to close. `bwrap` above says the file is
    # there. It says nothing about whether creating a namespace SUCCEEDS — and
    # there is a third state where it does not:
    #
    #   absent  no bwrap at the compiled-in path        (eight images here)
    #   denied  present, and the unshare FAILS anyway   (Mint here; Ubuntu 24.04
    #                                                    in the real world, via
    #                                                    apparmor_restrict_
    #                                                    unprivileged_userns=1)
    #   usable  present, and the unshare succeeds       (a normal desktop)
    #
    # A file-existence check reports `bwrap: true` on a `denied` machine and
    # implies a sandbox that can never come up. Same shape as the keyring
    # reporting `absent` on nine images structurally unable to host one.
    #
    # ⚠ Asserting `denied` on Mint pins DOCKER'S DEFAULT SECCOMP PROFILE, which
    # is the harness's property and not the app's. That is deliberate and is the
    # same trade already accepted for `bwrap=present` (which pins Mint's package
    # set): a fixture nobody checks rots. If Docker ever permits user namespaces
    # by default this goes red — re-measure and update, do not relax it.
    case "$image" in
      linuxmintd/*) want_cap=denied ;;
      *)            want_cap=absent ;;
    esac
    if [ "${scap:-}" != "$want_cap" ]; then
      echo "  FAIL — expected sandbox_capability=$want_cap on $image, got ${scap:-<missing>}"
      echo "    Measured 2026-08-13: default Docker reports"
      echo "    /proc/sys/user/max_user_namespaces = 255889 while bwrap still fails, so"
      echo "    this is measured by ATTEMPTING the unshare and never inferred from a"
      echo "    sysctl. A <missing> here means the app did not report the field at all."
      summary="${summary}FAIL  $image  (capability fixture changed: expected $want_cap, got ${scap:-<missing>})\n"
      fail=$((fail+1))
      continue
    fi
    # ⚠ The renderer must NOT report containment here, and this is a pin rather
    # than a preference. The shipped relative helper-path relocation makes the
    # sandbox impossible to enable at all (Finding 3), and containers restrict
    # user namespaces besides — so on this matrix `iso=yes` cannot be true, and a
    # binary claiming it is overstating its containment. 10 §4's layer 3 is
    # described but not in force, and a security report must never err generous.
    #
    # ⚠⚠ WHEN ADR-0008 LANDS THIS GOES RED, deliberately. That is the moment to
    # change the expectation on purpose, with the sandbox verified on a real
    # session — not to discover months later that it silently started or never
    # did. Flip it here and say so in the ADR.
    if [ "$biso" != "no" ]; then
      echo "  FAIL — renderer reports isolation on $image, which cannot be true here"
      echo "    Either ADR-0008 landed (update this expectation deliberately) or the"
      echo "    containment measurement is lying. See docs/adr/0008."
      summary="${summary}FAIL  $image  (claims renderer isolation, impossible pre-ADR-0008)\n"
      fail=$((fail+1))
      continue
    fi
    echo "  PASS — WebKit ${wk:-?}, ${optf:-0} optional capability gap(s), 2 webviews, collation env=${cenv:-?} use=${cuse:-?}, bwrap=$bwrap/$scap renderer-isolated=$biso"
    summary="${summary}PASS  $image  (WebKit ${wk:-?}, ${optf:-0} optional gaps, 2 webviews, collation ${cenv:-?}→${cuse:-?}, bwrap=$bwrap/$scap iso=$biso)\n"
    pass=$((pass+1))
  else
    echo "  FAIL (rc=$rc)"
    echo "$out" | tail -12 | sed 's/^/    /'
    summary="${summary}FAIL  $image  (rc=$rc)\n"
    fail=$((fail+1))
  fi
done <<< "$MATRIX"

echo
echo "=============================================================="
printf "%b" "$summary"
echo "  $pass passed, $fail failed — logs in $RESULTS"
echo "=============================================================="
[ "$fail" -eq 0 ]
