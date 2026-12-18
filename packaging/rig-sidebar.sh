#!/usr/bin/env bash
# evidence: docs/spike/rig-sidebar-*.log
# Drive the REAL app on the viewport display and prove the STORE-BACKED sidebar
# renders an account — 03 §4 and §223.
#
# ⚠⚠ WHY THIS EXISTS. Nothing else covers this branch, and its own source says
# so: `App.tsx` records that "the render path for REAL rows is not
# matrix-covered", and the packaged self-test renders the FIXTURE. So the
# sidebar had two implementations and only one was verified — which is how
# §223's dot once rendered as a bare heading with `tsc` clean and the matrix
# green, and how "No accounts" came to be shown for a store that had one.
#
# ❗ IT FOUND A REAL DEFECT ON ITS FIRST RUN, 2026-08-27: `byAccount` was built
# from MAILBOXES alone, so an enabled account with no mailbox rows rendered as
# "No accounts". Mailboxes arrive with the first sync's `LIST`, so every account
# looks like that until one succeeds — making the error dot unreachable for
# exactly the account most likely to need it.
#
# ⚠ NO `# covers:` LINE, DELIBERATELY. This needs the viewport display and a
# window manager; it cannot be run on demand, and a permanently stale row is a
# red light nobody can clear. Same rule as the Dovecot-dependent harnesses.
#
# ⚠⚠ ISOLATION IS NOT OPTIONAL — see `.devenv/viewport.env`:
#   * scratch XDG_DATA_HOME  — the owner's store is seeded and must not be used
#   * scratch XDG_CACHE_HOME — `lm-relocate` copies over ~/.cache/lmm/bin/lm-mail
#                              and a LIVE instance on the tab may be executing it
#   * DBUS_SESSION_BUS_ADDRESS UNSET + scratch XDG_RUNTIME_DIR — puts the
#     owner's real keyring out of reach. The app says so itself:
#     "no Secret Service on this session (no-session-bus)".
#
# ⚠ The account is created IN THE CONTAINER, because `--add-account` stores a
# password and the host has no gnome-keyring-daemon: running it here would reach
# the owner's real Secret Service. `--no-verify` because this account must not
# connect — a dead port additionally drives the IDLE watcher into failure, which
# is what exercises `push_broken`.
#
# Run from the repo root:  bash packaging/rig-sidebar.sh
set -uo pipefail


# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# Two Claude sessions drove this tree at once on 2026-08-28 and put a live
# perturbation into a commit. A nested call (perturb-* driving test-matrix)
# inherits the lock and proceeds; an unrelated second runner is refused.
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock rig-sidebar
DISP="${LM_RIG_DISPLAY:-:94}"
IMG=lm-mail/build-base:22.04
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

APPIMAGE="$repo/dist/Lamb-Mail-0.0.1-x86_64.AppImage"
[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE — build first" >&2; exit 1; }

# ⚠⚠ REFUSE ON A STALE ARTEFACT, same rule as tripwires.sh and sleep-live.sh:
# driving a binary that predates the source proves something about code that is
# not in it.
NEWEST=$(git log -1 --format=%ct -- crates apps packaging/build-appimage.sh 2>/dev/null)
if [ -n "${NEWEST:-}" ]; then
  BUILT=$(stat -c %Y "$APPIMAGE" 2>/dev/null || echo 0)
  if [ "$BUILT" -lt "$NEWEST" ]; then
    echo "REFUSING: $APPIMAGE predates the newest commit touching crates/ or apps/." >&2
    echo "  Rebuild first — see .devenv/viewport.env's BUILD_HINT." >&2
    exit 2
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
lm_require_artefact_provenance "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" "rig-sidebar"

WRONG=0; CHECKS=0
check() { CHECKS=$((CHECKS+1))
  if [ "$2" = 1 ]; then printf '  ok    %s — %s\n' "$1" "$3"
  else printf '  WRONG %s — %s\n' "$1" "$3"; WRONG=$((WRONG+1)); fi; }

RIG="$(mktemp -d)"
mkdir -p "$RIG/data" "$RIG/cache" "$RIG/config" "$RIG/run"; chmod 700 "$RIG/run"
APP_PID=""
cleanup() {
  # ⚠ Kill by PID, never `pkill -f` on a pattern: the first draft matched its
  # OWN shell (its command line contained the pattern) and killed the script.
  [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null
  sleep 2
  [ -n "$APP_PID" ] && kill -9 "$APP_PID" 2>/dev/null
  docker run --rm -v "$RIG:/rig" "$IMG" rm -rf /rig/data /rig/cache >/dev/null 2>&1
  rm -rf "$RIG"
}
trap cleanup EXIT

echo "==> seeding one account into a scratch store (in the container)"
# ⚠⚠ `-i` IS LOAD-BEARING. Without it docker does not forward stdin, the
# heredoc below never reaches `bash -s`, the account is never created, and the
# app launches against an EMPTY store — which looks exactly like the defect this
# harness exists to detect. The first run of this file failed that way.
docker run --rm -i --network host -v "$repo:/work" -v "$RIG:/rig" -w /work "$IMG" bash -c '
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq >/dev/null 2>&1
  apt-get install -y -qq --no-install-recommends dbus-x11 gnome-keyring sqlite3 >/dev/null 2>&1
  exec dbus-run-session -- bash -s' <<'INNER' 2>&1 | tail -3
set -uo pipefail
echo -n pw | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1 &
sleep 4
export LM_MAIL_SECRET_COLLECTION=/org/freedesktop/secrets/collection/session
export XDG_DATA_HOME=/rig/data
BIN=/work/dist/Lm-mail.AppDir/usr/bin/lm-mail
printf %s 'testpass' | "$BIN" --add-account "rig@example.test" \
  --host 127.0.0.1 --port 9 --username rig --no-verify --interval 3600 \
  --name "Rig Account" >/dev/null 2>&1 && echo ADD_OK || echo ADD_FAILED
DB=/rig/data/lm-mail/store.db
echo "SEEDED=$(sqlite3 "$DB" 'SELECT count(*) FROM accounts;')/$(sqlite3 "$DB" 'SELECT count(*) FROM mailboxes;')"
INNER
docker run --rm -v "$RIG:/rig" "$IMG" chown -R "$(id -u):$(id -g)" /rig >/dev/null 2>&1

echo "==> launching on $DISP with the owner's store, cache and keyring out of reach"
env -u DBUS_SESSION_BUS_ADDRESS \
  DISPLAY="$DISP" XDG_DATA_HOME="$RIG/data" XDG_CACHE_HOME="$RIG/cache" \
  XDG_CONFIG_HOME="$RIG/config" XDG_RUNTIME_DIR="$RIG/run" \
  setsid nohup "$APPIMAGE" > "$RIG/app.log" 2>&1 </dev/null &
APP_PID=$!
# ⚠ 35 s, not 18. The AppImage has to extract and mount before Tauri opens a
# window, and 18 s was enough by hand and NOT enough after a docker step had
# just run — a race that presents as "no window belongs to this run", i.e. as
# this harness's own refusal rather than as slowness.
sleep 35

# ⚠⚠ SELECT BY THE MOUNTED EXE, AND REFUSE ON ANYTHING BUT EXACTLY ONE. A live
# instance of the owner's own build is normally on this display, so a name
# search returns two windows and `| head -1` would pick whichever sorted first.
mapfile -t W < <(DISPLAY="$DISP" xdotool search --name "Lamb Mail" 2>/dev/null | while read -r w; do
  pid=$(DISPLAY="$DISP" xprop -id "$w" _NET_WM_PID 2>/dev/null | awk '{print $3}')
  # ⚠⚠ TWO PATHS, AND THE SECOND IS THE ONE THAT ACTUALLY HAPPENS. `lm-relocate`
  # copies the binary into XDG_CACHE_HOME on first run and re-executes from
  # there, so the exe is `$RIG/cache/lmm/bin/lm-mail` and NOT the AppImage
  # mount. Matching only `.mount_Lamb-*` found nothing and the harness refused —
  # correctly, but for a reason that was about the selector.
  # ⚠ This is also the proof that the scratch XDG_CACHE_HOME did its job: that
  # copy would otherwise have landed on ~/.cache/lmm/bin/lm-mail, which a live
  # instance on this display is executing.
  case "$(readlink -f "/proc/$pid/exe" 2>/dev/null)" in
    "$RIG"/*|*/.mount_Lamb-*) echo "$w";;
  esac
done)
# ⚠⚠ A REFUSAL MUST NOT DESTROY ITS OWN EVIDENCE. The first version deleted the
# scratch directory on exit, taking the app log with it — so the one run that
# needed diagnosing was the one that left nothing to diagnose.
dump_app_log() {
  echo "---- app log ($RIG/app.log) ----" >&2
  tail -25 "$RIG/app.log" >&2 2>/dev/null || echo "(no log)" >&2
  echo "---- windows on $DISP ----" >&2
  DISPLAY="$DISP" xdotool search --name "Lamb Mail" 2>/dev/null | while read -r w; do
    pid=$(DISPLAY="$DISP" xprop -id "$w" _NET_WM_PID 2>/dev/null | awk '{print $3}')
    printf '  win=%s pid=%s exe=%s\n' "$w" "$pid" \
      "$(readlink -f "/proc/$pid/exe" 2>/dev/null || echo GONE)" >&2
  done
}
case ${#W[@]} in
  0) echo "REFUSING: no window belongs to this run's AppImage" >&2; dump_app_log; exit 2;;
  1) ;;
  *) echo "REFUSING: ${#W[@]} windows match this run: ${W[*]}" >&2; dump_app_log; exit 2;;
esac
WIN="${W[0]}"

SHOT="$repo/dist/rig-sidebar.png"
DISPLAY="$DISP" import -window "$WIN" "$SHOT" 2>/dev/null

echo
echo "==> verdicts"

grep -q 'SYNC_ENGINE_STARTED' "$RIG/app.log" \
  && check "the app started against the scratch store" 1 "SYNC_ENGINE_STARTED" \
  || check "the app started against the scratch store" 0 "it never started — see the log"

# ⚠⚠ THE ISOLATION IS A CHECKED ROW, NOT AN ASSUMPTION. If the real keyring were
# reachable this would be silent, and the run would be touching the owner's
# credentials while reporting success.
grep -q 'no-session-bus' "$RIG/app.log" \
  && check "the owner's keyring was out of reach" 1 "the app reports no-session-bus" \
  || check "the owner's keyring was out of reach" 0 "NO PROOF the real Secret Service was unreachable"

# ⚠ The defect this harness was written for is an account with ZERO mailboxes,
# and the seeded account has exactly that — mailboxes arrive with the first
# sync's LIST and this account cannot connect. So the screenshot below is taken
# in precisely the state that used to render "No accounts".
n=$(grep -c 'IDLE on account' "$RIG/app.log")
[ "$n" -ge 2 ] \
  && check "the IDLE watcher failed twice, so push_broken is true" 1 "$n failures logged" \
  || check "the IDLE watcher failed twice, so push_broken is true" 0 "only $n — push health will read healthy"

# ⚠⚠ THE ROW THAT DID NOT EXIST WHEN THE INDICATOR WAS UNREACHABLE, and it is
# carefully NOT a claim that the mark rendered. It measures one link in the
# chain — the watcher told the UI to re-read — which is exactly the link that
# was missing: `push_broken` went true and nothing ever asked again.
# ⚠ `told the UI` and `before the window existed` are separate strings on
# purpose. A ping dropped for want of a window is covered by the mount-time
# read, so it is not a failure; a run where ONLY that line appears is a
# different situation from one where neither does, and a single grep could not
# tell them apart.
p=$(grep -c 'told the UI to re-read account status' "$RIG/app.log")
early=$(grep -c 'account status changed before the window existed' "$RIG/app.log")
[ "$p" -ge 1 ] \
  && check "the watcher asked the UI to re-read the status" 1 "$p ping(s), $early before the window" \
  || check "the watcher asked the UI to re-read the status" 0 "no ping — push_broken cannot reach the sidebar ($early dropped early)"

# ⚠⚠ ITEM 3's LOG HALF, WHICH WAS GENUINELY ABSENT RATHER THAN MERELY UNREAD.
# `lm_sync::engine` contains ZERO `eprintln` — deliberately, so it stays
# drivable by a test with no store, no server and no `lm-blob` — so until
# `AppProgress::emit` grew this line a failed pass wrote NOTHING anywhere. The
# rig account cannot reach its port and has no session bus, so every fault here
# is a LOCAL one, which the line names.
lf=$(grep -c 'sync failed for account .* (local)' "$RIG/app.log")
sf=$(grep -c 'sync failed for account .* (server)' "$RIG/app.log")
[ "$lf" -ge 1 ] \
  && check "a failed pass is written down, and named as ours" 1 "$lf local, $sf server" \
  || check "a failed pass is written down, and named as ours" 0 "no 'sync failed' line — item 3's log half is still open ($sf server-attributed)"

[ -s "$SHOT" ] \
  && check "a screenshot of the real window was captured" 1 "$SHOT" \
  || check "a screenshot of the real window was captured" 0 "import produced nothing"

echo
echo "⚠ THE SIDEBAR ITSELF IS VERIFIED BY READING $SHOT."
echo "  There is no DOM to assert on from outside a Tauri webview, so this"
echo "  harness proves the app RAN in isolation and captured its window; a"
echo "  human (or a model) reads the image. Said plainly rather than dressed"
echo "  up as an automated assertion."
echo "  Expect: a section headed 'Rig Account' with a status dot — NOT the"
echo "  words 'No accounts', which is what the defect looked like."
echo "  Expect ALSO: a 'Can'\''t sign in' chip — this account has no session bus,"
echo "  so every pass fails with a LOCAL fault and the local breaker is open."
echo "  ⚠ It must NOT be the red error dot: 03 §223 reserves that for 'the user"
echo "  must act', and a keyring can unlock itself."
echo "  Expect ALSO: 04 §2.5's push mark beside it — the account cannot connect,"
echo "  so its IDLE watcher has failed twice and 'Live updates unavailable' is"
echo "  true. ⚠ THE PING ROW ABOVE DOES NOT PROVE THE MARK RENDERED. It proves"
echo "  the UI was told to look; the screenshot is what proves it looked."
echo
if [ "$CHECKS" -eq 0 ]; then echo "REFUSING: 0 checks ran" >&2; exit 2; fi
echo "$CHECKS checks, $WRONG wrong"
[ "$WRONG" = 0 ]
