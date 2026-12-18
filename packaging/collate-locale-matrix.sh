#!/usr/bin/env bash
# Does the app actually follow the user's locale? The support matrix cannot say.
#
# WHY THIS EXISTS — the same reason `keyring-matrix.sh` exists. The nine support
# images have NO generated locales: `locale -a` on a bare `ubuntu:24.04` lists
# `C`, `C.utf8` and `POSIX` and nothing else. Setting `LANG=pl_PL.UTF-8` in that
# environment does not produce a Polish session, it produces a request the
# platform cannot honour — so a matrix run under any real locale reports
# `en-US`, and would report it just as happily against a build that ignored
# `LANG` entirely. Nine green images are not evidence for a capability every
# image is incapable of exercising.
#
# MEASURED 2026-08-12, and the distinction is the point:
#
#   LANG=pl_PL.UTF-8, locale NOT generated  ->  en-US   (request ignored)
#   LANG=pl_PL.UTF-8, locale generated      ->  pl-PL   (followed)
#
# An ungenerated locale falls back to `en-US`, NOT to the POSIX variant — so
# this is a different failure mode from the `C.UTF-8` one that `collate.ts`
# guards, and neither one substitutes for the other. Any real desktop has its
# own locale generated; a container does not. That is an artefact of the test
# environment rather than a defect, which is exactly the kind of claim that has
# to be measured rather than asserted.
#
# Run from the repo root, on the HOST (it drives docker itself). Needs a built
# AppImage in dist/:
#   bash packaging/collate-locale-matrix.sh
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPIMAGE="$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage"
IMAGE="${LM_LOCALE_IMAGE:-ubuntu:24.04}"

[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE — build first" >&2; exit 2; }

# ⚠⚠ AND REFUSE ON AN ARTEFACT BUILT FROM DIFFERENT SOURCE — the other half of
# the rule above, added 2026-08-29 after a green that was wrong. The guard above
# is a RECENCY guard: it catches an artefact BEHIND the source and passes one
# that is AHEAD of it. A perturbation harness rebuilds from a perturbed tree and
# then restores crates/, leaving an artefact newer than every commit and built
# from source that no longer exists. See packaging/lib/provenance.sh.
# shellcheck source=packaging/lib/provenance.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/provenance.sh"
lm_require_artefact_provenance "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" "collate-locale-matrix"

# Kept identical to test-matrix.sh's apt list, plus `locales`. Drift here shows
# up as "the app never started", which reads like a regression and is not one.
PKGS='xvfb xauth dbus-x11 ca-certificates locales
      libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3
      libgl1-mesa-dri libegl-mesa0 libwayland-client0 libwayland-server0
      libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0
      libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3
      libxi6 libxinerama1 libxrandr2 libxrender1'

out="$(docker run --rm --network host -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -v "$APPIMAGE:/opt/app.AppImage:ro" "$IMAGE" bash -c "
    apt-get update -qq >/dev/null 2>&1
    apt-get install -y -qq --no-install-recommends $(echo $PKGS) >/dev/null 2>&1
    cd /tmp
    probe() {
      xvfb-run -a --server-args='-screen 0 1400x900x24' dbus-run-session -- \
        /opt/app.AppImage --selftest 2>/dev/null \
        | tr -d ' \n' | grep -o '\"collation\":{[^}]*}'
    }
    echo \"before|\$(locale -a 2>/dev/null | tr '\n' ' ')\"
    echo -n 'ungenerated|'; LANG=pl_PL.UTF-8 probe
    locale-gen pl_PL.UTF-8 >/dev/null 2>&1
    echo -n 'generated|';   LANG=pl_PL.UTF-8 probe
    echo -n 'posix|';       LANG=C.UTF-8     probe
    # A subshell, NOT \`env -u LANG\`: \`env\` execs a program and cannot see a
    # shell function, so that spelling reported 'probe: No such file or
    # directory' and the row scored as a product failure.
    echo -n 'unset|';       ( unset LANG;    probe )
  " 2>&1)"

echo "$out" | grep -v '^before|' | sed 's/^/  /'
echo

pass=0; fail=0
expect() { # expect <row> <environment> <effective> <why>
  local row="$1" env="$2" eff="$3" why="$4"
  local line; line="$(echo "$out" | grep "^$row|" | head -1)"
  if echo "$line" | grep -q "\"environment\":\"$env\",\"effective\":\"$eff\""; then
    echo "| $row | \`$env\` → \`$eff\` | ✓ | $why |"; pass=$((pass+1))
  else
    echo "| $row | \`$env\` → \`$eff\` | **✗ got ${line#*|}** | $why |"; fail=$((fail+1))
  fi
}

echo "| Row | Expected | Result | What it establishes |"
echo "| --- | --- | --- | --- |"
expect ungenerated en-US en-US "a locale the system lacks is a request, not a session"
expect generated   pl-PL pl-PL "**locale-following works** — this is the row the matrix cannot run"
expect posix       en-US-u-va-posix en "the POSIX fallback fires, and is visible in the report"
# NOT the same as C.UTF-8, and the difference is the whole of Finding 14. The C
# probe reports `en_US_POSIX` for an unset LANG, because ICU's uloc_getDefault
# reads the POSIX environment; the WEBVIEW reports `en-US`, because WebKitGTK
# feeds JSC from GLib's language list instead. That asymmetry is why Arch (which
# sets LANG=C.UTF-8) diverged from the eight images that leave it unset — two
# groups, one binary. The first draft of this row asserted the C-probe answer
# and scored a correct app as a failure.
expect unset       en-US en-US "an unset LANG resolves differently from C.UTF-8 — Finding 14's two groups"

echo
echo "rows as expected: $pass; unexpected: $fail"
[ "$fail" -eq 0 ]
