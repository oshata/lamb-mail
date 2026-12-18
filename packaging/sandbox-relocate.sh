#!/usr/bin/env bash
# ADR-0008's positive case, made reproducible: does the WebKit sandbox actually
# come up when the helper path is relocated to an ABSOLUTE one?
#
# Run from the repo root, on the HOST (it drives docker itself). Needs a built
# AppDir at dist/Lm-mail.AppDir — see docs/spike/local-verification.md §3.
#
#   bash packaging/sandbox-relocate.sh
#
# ---------------------------------------------------------------------------
# WHAT THIS MEASURES, AND WHAT IT DELIBERATELY DOES NOT
#
# ADR-0008's central claim rested on ONE manual observation on Bazzite/KDE/
# Wayland/NVIDIA. The ADR says a container cannot supply a second one. Measured
# 2026-08-13, that is true in three of four configurations and false in the
# fourth:
#
#   docker, default seccomp          bwrap denied outright — "kernel does not
#                                    allow non-privileged user namespaces"
#   docker, seccomp+apparmor=unconf  bwrap OK; bwrap-inside-bwrap FAILS
#                                    ("Can't mount proc on /newroot/proc")
#   podman, rootless                 same nested failure
#   docker --privileged              nested bwrap OK
#   this host, unprivileged user     nested bwrap OK
#
# WebKit's topology is bwrap inside bwrap (the tree in the ADR's Decision
# section), so only the privileged container reaches it. That is why this script
# runs --privileged, and it is also the precise limit of what it proves:
#
#   ✅ MECHANISM. Does an absolute-path relocation resolve inside bwrap's mount
#      namespace, and does WebKitWebProcess start there in its own namespaces?
#      That question is about paths, and a privileged container answers it
#      honestly.
#
#   ❌ POLICY. Is an UNPRIVILEGED user on a stock distribution permitted to do
#      this? A privileged container answers that with root's capabilities, which
#      is not an answer. Ubuntu 24.04 ships
#      `kernel.apparmor_restrict_unprivileged_userns=1` and is expected to say
#      no. Containers share this machine's kernel, so no container can test it.
#      That needs a VM.
#
#   ❌ SESSION. Portals, a real session bus, GPU process, Wayland. Needs a VM
#      with a desktop, or a human at one.
#
# Reporting this as "the sandbox works" would be the same error the matrix's
# `ok` field is carefully written to avoid: a measurement being valid is not the
# property under measurement being true.
# ---------------------------------------------------------------------------
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1
APPDIR=dist/Lm-mail.AppDir
[ -d "$APPDIR" ] || { echo "no AppDir at $APPDIR — build first" >&2; exit 1; }

BUILD_IMG=lm-mail/build-base:22.04
# Mint is the one support image carrying BOTH /usr/bin/bwrap and
# /usr/bin/xdg-dbus-proxy, which are the paths libwebkit2gtk has compiled in.
# Any other image would need them installed, and a helper the harness installed
# is a weaker fixture than one the distribution ships.
TEST_IMG=linuxmintd/mint22-amd64:latest

# Cache roots to try, in order. Both are inside the 40-byte budget; they differ
# in whether WebKit's sandbox can be expected to BIND them, which was the open
# question when this fixture was written.
#
#   /root/.cache/lmm  — what the ADR actually proposes ($XDG_CACHE_HOME).
#   /usr/lmm          — a control for the control. WebKit ro-binds /usr
#                       wholesale, so this separates "the relocation mechanism
#                       is wrong" from "the cache root is outside the sandbox's
#                       bind set". NOT a shippable location; a fixture row only.
ROOTS="${LM_SANDBOX_ROOTS:-/root/.cache/lmm /usr/lmm}"

OUT=dist/sandbox-relocate
rm -rf "$OUT"; mkdir -p "$OUT"

echo "== Stage 1. Relocate the closure (build container, unprivileged) =="
for CACHE in $ROOTS; do
  slug="$(echo "$CACHE" | tr -c 'a-zA-Z0-9' '_')"
  echo "-- cache root $CACHE (${#CACHE} bytes)"
  docker run --rm -v "$ROOT:/work" -w /work -e CACHE_ROOT="$CACHE" -e SLUG="$slug" \
    -e APPDIR="$APPDIR" -e OUT="$OUT" "$BUILD_IMG" bash -c '
      set -e
      A=/work/$APPDIR
      D=/work/$OUT/$SLUG
      rm -rf "$D"; mkdir -p "$D"
      cp -a "$A" "$D/AppDir"
      mkdir -p "$D/cache/lib" "$D/cache/w"
      cp -a "$D/AppDir/usr/lib/." "$D/cache/lib/"
      cp -a "$D/AppDir/usr/libexec/webkit2gtk-4.1/." "$D/cache/w/"

      # M2 minimal layout: helpers one level under the cache root with an rpath
      # of $ORIGIN/../lib, so the path suffix costs 2 bytes and not 15.
      for h in "$D/cache/w"/*; do
        [ -f "$h" ] && [ -x "$h" ] && patchelf --set-rpath "\$ORIGIN/../lib" "$h" 2>/dev/null || true
      done
      for m in "$D/cache/w/injected-bundle"/*.so; do
        [ -f "$m" ] && patchelf --set-rpath "\$ORIGIN/../../lib" "$m" 2>/dev/null || true
      done

      python3 /work/packaging/repatch-webkit-path.py \
        "$D/AppDir/usr/lib/libwebkit2gtk-4.1.so.0" "$CACHE_ROOT"

      # What is actually in the binary now, not what we meant to write.
      printf "    absolute helper strings present: %s\n" \
        "$(strings -a "$D/AppDir/usr/lib/libwebkit2gtk-4.1.so.0" | grep -c "^$CACHE_ROOT")"
      printf "    unresolved libs in the relocated helpers: %s\n" \
        "$(ldd "$D/cache/w/WebKitWebProcess" 2>/dev/null | grep -c "not found")"
    ' 2>&1 | sed 's/^/  /'
done

docker run --rm -v "$ROOT:/work" -w /work "$BUILD_IMG" \
  chown -R "$(id -u):$(id -g)" "/work/$OUT" >/dev/null 2>&1

echo
echo "== Stage 2. Run it sandboxed (privileged container — see the header) =="
#
# ROWS. The control comes first and is not optional. Without it this fixture
# could be measuring a container that happens to isolate by default, and a green
# result would say nothing about the relocation — the same vacuous pass that
# `sandbox_health()`'s own `ok` field is written to avoid.
#
#   control : the SHIPPED AppDir, relative helper path, sandbox forced on.
#             REQUIRED to end up not isolated. This is today's state.
#   <root>  : the same AppDir relocated to that absolute cache root.
#             REQUIRED to end up isolated.
rows="control $ROOTS"
pass=0; fail=0; summary=""

for CACHE in $rows; do
  if [ "$CACHE" = control ]; then
    slug=control; want=false
    label="control — shipped relative path"
    rm -rf "$OUT/control"; mkdir -p "$OUT/control/cache"
    cp -a "$APPDIR" "$OUT/control/AppDir"
  else
    slug="$(echo "$CACHE" | tr -c 'a-zA-Z0-9' '_')"; want=true
    label="relocated to $CACHE (${#CACHE} bytes)"
  fi

  echo "=============================================================="
  echo "  $label"
  echo "=============================================================="

  # ⚠⚠ **THE CONTROL MUST SUPPRESS THE APP'S OWN RELOCATION, AND FOR MOST OF
  # THIS FIXTURE'S LIFE IT DID NOT.** ADR-0008's `relocate_or_exec` runs at
  # startup and moves the closure to `$XDG_CACHE_HOME/lmm` before WebKit spawns
  # a helper — so a control that only copies the shipped AppDir measures a
  # RELOCATED app, which is precisely the condition it exists to exclude. It was
  # found on 2026-08-21 by the row finally going ✗: the process tree showed
  # `/root/.cache/lmm/w/k/WebKitWebProcess`, an absolute cache path, in the row
  # labelled "shipped relative path".
  # ❗ Its earlier passes were therefore environmental, not evidence. `relocate-
  # live` has always set this on its own control; this fixture never has —
  # `git log -S LM_MAIL_NO_RELOCATE -- packaging/sandbox-relocate.sh` is empty
  # for the whole history.
  RELOC_OFF=""
  [ "$CACHE" = control ] && RELOC_OFF="-e LM_MAIL_NO_RELOCATE=1"
  docker run --rm --network host --privileged \
    $RELOC_OFF \
    -e LANG=en_US.UTF-8 \
    -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
    -e WEBKIT_FORCE_SANDBOX=1 \
    -e CACHE_ROOT="$CACHE" \
    -v "$ROOT/$OUT/$slug:/fixture:ro" \
    "$TEST_IMG" bash -c '
      apt-get update -qq >/dev/null 2>&1 || true
      for p in xvfb xauth dbus-x11 ca-certificates procps python3-minimal \
               libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3 \
               libgl1-mesa-dri libegl-mesa0 libwayland-client0 libwayland-server0 \
               libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0 \
               libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 \
               libxi6 libxinerama1 libxrandr2 libxrender1; do
        apt-get install -y -qq --no-install-recommends "$p" >/dev/null 2>&1 \
          || echo "  (prep: no package $p)" >&2
      done
      command -v xvfb-run >/dev/null || { echo "PREP FAILED"; exit 3; }

      # The helpers must exist at the paths libwebkit2gtk has COMPILED IN, or
      # this measures nothing at all. Asserted rather than assumed.
      for b in /usr/bin/bwrap /usr/bin/xdg-dbus-proxy; do
        [ -x "$b" ] || { echo "FIXTURE INVALID: no $b"; exit 4; }
      done

      # ADR-0008 M3 first-run copy, timed on the real 209 MiB closure.
      if [ -n "$(ls -A /fixture/cache 2>/dev/null)" ]; then
        mkdir -p "$(dirname "$CACHE_ROOT")"
        s=$(date +%s%3N); cp -a /fixture/cache "$CACHE_ROOT"; e=$(date +%s%3N)
        echo "  first-run copy: $(( e - s ))ms for $(du -sh "$CACHE_ROOT" | cut -f1)"
      else
        echo "  first-run copy: n/a (the control row relocates nothing)"
      fi

      cp -a /fixture/AppDir /tmp/AppDir
      chmod +x /tmp/AppDir/AppRun /tmp/AppDir/usr/bin/lm-mail 2>/dev/null || true

      ( for i in $(seq 1 90); do
          ps -eo pid,ppid,args --no-headers 2>/dev/null \
            | grep -E "bwrap|xdg-dbus-proxy|WebKit" | grep -v grep >> /tmp/sample.txt
          sleep 1
        done ) & SAMPLER=$!

      out=$(xvfb-run -a --server-args="-screen 0 1400x900x24" \
              dbus-run-session -- /tmp/AppDir/AppRun --selftest 2>&1)
      rc=$?
      kill $SAMPLER 2>/dev/null
      printf "%s\n" "$out" > /tmp/verdict.txt
      echo "  APP_RC=$rc"

      # The containment report is read out of the app OWN verdict, not inferred
      # from the process table. The process table below corroborates it; it is
      # not the primary instrument, because "no WebKit helper in ps" and "a
      # helper that is not contained" are different facts and only the app can
      # tell them apart.
      python3 -c "
import json,sys
raw=open(\"/tmp/verdict.txt\",errors=\"replace\").read()
i=raw.find(\"{\"); obj=None
while i>=0 and obj is None:
    try: obj,_=json.JSONDecoder().raw_decode(raw[i:])
    except ValueError: i=raw.find(\"{\",i+1)
if obj is None:
    print(\"  verdict         : the app printed no JSON at all\"); print(\"  ISOLATED=none\"); sys.exit(0)
sb=(obj.get(\"host\") or {}).get(\"sandbox\") or obj.get(\"sandbox\") or {}
print(\"  verdict ok      :\", obj.get(\"ok\"))
print(\"  sandbox         :\", json.dumps(sb))
print(\"  ISOLATED=%s\" % str(sb.get(\"renderer_isolated\")).lower())
"

      echo "  --- helper processes actually seen ---"
      sort -u /tmp/sample.txt 2>/dev/null | sed "s/^/    /" | head -20
      [ -s /tmp/sample.txt ] || echo "    (none — no bwrap, no WebKit helper)"
      echo "  --- app output, last 12 lines ---"
      tail -12 /tmp/verdict.txt | sed "s/^/    /"
    ' 2>&1 | tee "$OUT/run-$slug.log" | sed 's/^/  /'

  got="$(grep -oE 'ISOLATED=[a-zA-Z]+' "$OUT/run-$slug.log" | tail -1 | cut -d= -f2)"

  if [ "$want" = false ]; then
    # The control does NOT get to pass merely by not being isolated. An app that
    # failed to start for an unrelated reason — no X, no EGL, a missing library —
    # is also "not isolated", and accepting that would make this row assert
    # nothing at all. What is required is the SPECIFIC failure ADR-0008 predicts:
    # bwrap execs the helper inside a mount namespace that does not contain the
    # AppImage's mountpoint, so the RELATIVE path cannot resolve there. The
    # diagnostic is the assertion.
    want_txt="not isolated, and for the predicted reason"
    if [ "$got" != true ] && \
       grep -q "execvp usr/libexec/webkit2gtk-4.1/WebKitWebProcess: No such file" \
         "$OUT/run-$slug.log"; then
      ok=yes; measured="bwrap could not exec the relative path"
    else
      ok=no; measured="renderer_isolated=${got:-<none>}, predicted diagnostic ABSENT"
    fi
  else
    want_txt="renderer_isolated=true"
    if [ "$got" = true ]; then ok=yes; else ok=no; fi
    measured="renderer_isolated=${got:-<none>}"
  fi

  if [ "$ok" = yes ]; then
    summary="$summary| $label | $measured | $want_txt | ✓ |"$'\n'
    pass=$((pass+1))
  else
    summary="$summary| $label | $measured | $want_txt | **✗** |"$'\n'
    fail=$((fail+1))
  fi
  echo
done

echo "=============================================================="
echo "| Row | Measured | Required | |"
echo "| --- | --- | --- | --- |"
printf '%s' "$summary"
echo
echo "rows as required: $pass; rows wrong: $fail"
echo "logs: $OUT/run-*.log"
[ "$fail" -eq 0 ]
