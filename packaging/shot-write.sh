#!/usr/bin/env bash
# covers: crates/lm-app/src/main.rs apps/ui-next/src/components/Compose.tsx apps/ui-next/src/App.tsx
#
# ⚠⚠ TRACKED, WHERE `shot-accounts.sh` DELIBERATELY IS NOT, AND THE DIFFERENCE
# IS THE VERDICT. That harness argues an image rig must stay untracked because
# "what it produces is IMAGES, and its value is a person looking at them" — a
# staleness row would assert "the pane was checked" when only "the script ran"
# is true. ❗ This one ALSO asserts: it exits 1 unless a `Submit` row reached
# the store. A green committed log here does mean the click reached the IPC
# command and the database, so the row it earns is one it earned.
#
# 04 §8's write path AS A USER REACHES IT: compose and Send, then opening a
# message and having it marked read. Photographed, and asserted on the STORE.
#
# ⚠ Named shot-write, not shot-compose: it covers both halves of M2 that a
# person can actually do, and a rig whose name undersells it is a rig somebody
# duplicates.
#
# ⚠⚠ THE ASSERTION IS ON THE STORE, NOT ON PIXELS. A screenshot rig that only
# produces a file and exits 0 proves nothing — session 33 had exactly that, and
# `shot-accounts.sh` records why a staleness row on an image rig is a green
# light nobody earned. So this drives the UI and then asks the DATABASE whether
# a `Submit` operation exists. The image is for a person; the row is the check.
#
# ❗❗ AND IT NEEDS NO SERVER. `compose_and_queue` builds the message and enqueues
# it; the dispatcher is what talks SMTP. So the whole UI -> IPC -> queue path is
# exercised here with nothing listening on a port.
#
# ⚠ The seeded account is `kind = 'local'`, for the reason shot-accounts.sh
# states: `Account::from_columns` rejects any kind that is not `imap`, so
# `load_all` puts it in `bad` and the sync driver never holds one. It CANNOT
# open a socket. `account_status` reads the table directly, so the From line
# still shows it — which is the whole point.
#
# ⚠ Keyboard-driven, deliberately. `Ctrl+N` opens compose and the Send control
# has an Enter/Space handler, so no click coordinate has to be guessed — the one
# thing that makes a rig like this rot.
#
# ⚠⚠ THIS LINE IS LOAD BEARING. `harness-staleness.sh` reads the run location
# from `drives docker itself` (or "on the HOST"), and a header rewrite dropped
# it — which quietly took this harness OUT of the tracked count, 37 back down
# to 36, and `roadmap-fresh` caught the discrepancy rather than a person.
#
# Run from the repo root (it drives docker itself):
#   bash packaging/shot-write.sh [path-to-appimage]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPIMAGE="${1:-$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage}"
IMAGE="${SHOT_IMAGE:-ubuntu:22.04}"
OUT="$ROOT/dist/shots"
MODE="${LM_MAIL_THEME:-light}"

[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE" >&2; exit 1; }

# ⚠⚠ REFUSING ON A STALE APPIMAGE, AND THIS GUARD WAS ADDED AFTER IT BIT — the
# second time today an artefact-reading harness needed it. `tripwires.sh` has
# had it since 2026-08-26 and refused correctly this morning; this rig did not,
# so it drove an AppImage built 30 minutes BEFORE `mark_message_read` existed
# and reported the feature broken. The command was simply not in that binary.
# ❗ The failure was honest and the diagnosis would not have been: a rig that
# tests old code reports a defect in new code.
# ⚠ A build from uncommitted work is NEWER than the last commit and passes,
# correctly — this catches a stale artefact, not an unclean tree.
NEWEST=$(git log -1 --format=%ct -- crates apps packaging/build-appimage.sh 2>/dev/null)
if [ -n "${NEWEST:-}" ]; then
  BUILT=$(stat -c %Y "$APPIMAGE" 2>/dev/null || echo 0)
  if [ "$BUILT" -lt "$NEWEST" ]; then
    echo "REFUSING: $APPIMAGE was built $(date -d "@$BUILT" '+%F %T'), but the newest" >&2
    echo "  commit touching crates/, apps/ or build-appimage.sh is $(date -d "@$NEWEST" '+%F %T')." >&2
    echo "  Every click below would be driving an artefact that predates the code." >&2
    echo "  Rebuild first: bash packaging/build.sh" >&2
    exit 2
  fi
fi

mkdir -p "$OUT"

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/lm-shot-compose.XXXXXX")"
# ⚠ Removes EVERYTHING under /scratch through a container, not a named list:
# the app creates dirs as root, and a cleanup that names what it expects to
# find cleans up only what you thought of.
cleanup() {
  docker run --rm -v "$SCRATCH:/scratch" "$IMAGE" \
    find /scratch -mindepth 1 -maxdepth 1 -exec rm -rf {} + >/dev/null 2>&1 || true
  rmdir "$SCRATCH" 2>/dev/null || true
}
trap cleanup EXIT
echo "scratch: $SCRATCH"

docker run --rm --network host \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
  -e MODE="$MODE" -e COMPOSE_X="${COMPOSE_X:-}" -e COMPOSE_Y="${COMPOSE_Y:-}" \
  -e ROW_X="${ROW_X:-}" -e ROW_Y="${ROW_Y:-}" \
  -v "$APPIMAGE:/opt/app.AppImage:ro" \
  -v "$SCRATCH:/scratch" \
  -v "$OUT:/out" \
  "$IMAGE" bash -c '
    set -eu
    apt-get update -qq >/dev/null 2>&1 || true
    apt-get install -y -qq --no-install-recommends \
      xvfb xauth dbus-x11 x11-apps imagemagick sqlite3 xdotool \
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

    echo "== creating the store =="
    xvfb-run -a --server-args="-screen 0 1400x900x24" \
      dbus-run-session -- bash -c "
        /opt/app.AppImage >/tmp/create.log 2>&1 &
        sleep 14
        kill \$! 2>/dev/null || true
      " || true

    DB=$(find "$XDG_DATA_HOME" -name store.db | head -1)
    [ -n "$DB" ] || { echo "no store.db was created"; sed -n 1,40p /tmp/create.log; exit 1; }
    echo "store: $DB"

    # One enabled account, so the From line has something real to show.
    # ⚠⚠ `foreign_keys=ON` ON EVERY SEED, AND ITS ABSENCE COST A LONG DIAGNOSIS.
    # The sqlite3 CLI defaults it OFF, so this rig happily inserted a message
    # into a mailbox that DID NOT EXIST — there was no INSERT INTO mailboxes at
    # all — and the list rendered it. The app runs with foreign keys ON, so it
    # then refused to queue an operation against that mailbox and reported
    # "FOREIGN KEY constraint failed". The APP WAS RIGHT AND THE FIXTURE WAS
    # LYING, which is the worst way round: every symptom pointed at the feature.
    # ❗ With the pragma on, a fixture that is not self-consistent fails HERE,
    # where the fix is obvious.
    sqlite3 "$DB" "PRAGMA foreign_keys=ON; INSERT INTO accounts
        (id, uuid, display_name, email, kind, protocol_config, secret_handle,
         sync_policy, state, enabled, created_at, updated_at)
      VALUES (1,\"u1\",\"Lucas Rose\",\"lucas@example.test\",\"local\",\"{}\",\"h1\",
              \"{}\",\"{}\",1,0,0);
      INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
      VALUES (1,1,\"INBOX\",\"INBOX\",\"inbox\",\"special-use\",\"/\");"

    # A message with a REMOTE ID, so marking it read has a UID to send.
    # ❗ `message_remote_ids` is where the UID lives — `message_mailboxes` looks
    # like the obvious home and has no uid column since migration 0002.
    sqlite3 "$DB" "PRAGMA foreign_keys=ON; INSERT INTO messages
        (id, account_id, subject, sender_display, sender_addr, to_addrs,
         date_received, body_state, flags, created_at, updated_at)
      VALUES (7,1,\"Unread one\",\"Alex <alex@e.test>\",\"alex@e.test\",\"[]\",
              100,\"full\",0,0,0);
      INSERT INTO message_mailboxes (message_id, mailbox_id, sender_display, date_received)
      VALUES (7,1,\"Alex <alex@e.test>\",100);
      INSERT INTO message_remote_ids (message_id, mailbox_id, uid, remote_id)
      VALUES (7,1,4242,\"r1\");"

    echo "== driving compose =="
    # ⚠⚠ `xwd -root`, NOT a window search. `.devenv/viewport.env`'"'"'s selector —
    # select on _NET_WM_WINDOW_TYPE and IsViewable, refuse when ambiguous — was
    # measured on :94, which HAS a window manager. Bare Xvfb has none, so those
    # properties are not set and the selector correctly returns zero. It refused
    # rather than photographing a dead window, which is the rule working; it is
    # simply the wrong rule here. `shot-accounts.sh` uses root capture for the
    # same reason.
    #
    # ❗❗ AND PLAIN `xdotool key`, NEVER `--window`. `--window` sends
    # XSendEvent, and the WebKit webview IGNORES synthetic events SILENTLY —
    # `shot-accounts.sh` records that this cost a session a wrong diagnosis.
    # The first draft of this rig used `--window` and would have concluded the
    # Ctrl+N shortcut was broken.
    LM_MAIL_THEME="$MODE"     xvfb-run -a --server-args="-screen 0 1400x900x24"       dbus-run-session -- bash -c "
        /opt/app.AppImage >/tmp/shot.log 2>&1 &
        app=\$!
        sleep 16
        xwd -root -silent | convert xwd:- png:/out/compose-0-main-$MODE.png

        # ⚠⚠ A CLICK, NOT THE Ctrl+N SHORTCUT, AND THE FIRST RUN PROVED WHY.
        # Xvfb has no window manager, so nothing gives the window keyboard
        # FOCUS — the shortcut went nowhere and the before/after shots were the
        # same screen. \`shot-accounts.sh\` clicks before it sends Escape for the
        # same reason, which is why its keystroke lands.
        # ⚠⚠ THE BACKTICKS ABOVE ARE ESCAPED AND MUST STAY ESCAPED. This
        # comment lives inside a double-quoted bash -c body, so the OUTER shell
        # expands it, and a backtick in a comment is command substitution, not
        # decoration. Unescaped, this line RAN shot-accounts.sh on every
        # invocation and the rig printed
        #     bash: line 76: shot-accounts.sh: command not found
        # in the middle of its output while still exiting 0. It did that in
        # s37i, s38 and s39e before anybody read past the verdict.
        # ❗ Harmless only because no such command is on PATH in the image. The
        # same line naming something that DOES resolve — xwd -root, say, which
        # appears in a sibling comment — would have executed silently.
        # ⚠ The identical backticks higher up this file are SAFE: they sit in
        # the single-quoted bash -c body that opens further up, where a backtick
        # is literal. Same characters, two fates, decided by which quote is in
        # force — the mirror of the apostrophe hazard this file already carries.
        # ⚠⚠ AND NO QUOTE CHARACTER MAY APPEAR IN THIS BLOCK AT ALL. The first
        # draft of this very comment spelled out the two quoting styles using
        # the characters themselves; inside a double-quoted body those close and
        # reopen the string, which is the same class of bug it was describing.
        # NOTE: 118,100 is the toolbar SECOND control, the one whose
        # aria-label is New Message, measured on this build from
        # compose-0-main-light.png rather than guessed. If the toolbar gains a control
        # to the left of it this moves, and the symptom is a screenshot of the
        # main window with no compose in it.
        xdotool mousemove \${COMPOSE_X:-118} \${COMPOSE_Y:-100} click 1
        sleep 6
        xwd -root -silent | convert xwd:- png:/out/compose-1-open-$MODE.png

        # ── Fill it in and press Send. ─────────────────────────────────────
        # NOTE: every coordinate below was read off compose-1-open-light.png,
        # which this rig produced one step earlier. They are in the COMPOSE
        # window, which opens top-left under Xvfb because there is no window
        # manager to place it.
        #   To      y=96    Subject y=126   body y=300   Send 333,22
        xdotool mousemove \${TO_X:-300} \${TO_Y:-96} click 1
        sleep 1
        xdotool type --delay 40 someone@example.test
        xdotool mousemove \${SUBJ_X:-300} \${SUBJ_Y:-126} click 1
        sleep 1
        # NOTE: hyphens, not spaces. This sits inside two levels of quoting,
        # and an unquoted multi-word argument reaches xdotool as several argv
        # entries which it types CONCATENATED - the first run produced
        # Hellofromtherig in the Subject and looked like the app eating spaces.
        # Hyphenating keeps the image honest without a third layer of escaping.
        xdotool type --delay 40 Hello-from-the-rig
        xdotool mousemove \${BODY_X:-300} \${BODY_Y:-300} click 1
        sleep 1
        xdotool type --delay 40 Queued-by-shot-compose.
        sleep 1
        xwd -root -silent | convert xwd:- png:/out/compose-2-filled-$MODE.png

        xdotool mousemove \${SEND_X:-333} \${SEND_Y:-22} click 1
        sleep 4
        xwd -root -silent | convert xwd:- png:/out/compose-3-sent-$MODE.png

        kill \$app 2>/dev/null || true
      "

    # ── SCENARIO 2: open a message and have it marked read. ────────────────
    #
    # A SECOND LAUNCH, NOT A CONTINUATION, AND THE FIRST DRAFT LEARNED WHY.
    # Doing it after the compose flow left the compose window on screen and
    # COVERING the list one row - the status bar said 1 conversation while the
    # visible list looked empty, which reads as the list being broken. Escape
    # did not close it and neither did clicking where its close control had
    # been, because the window had moved after the send.
    # A fresh launch has one window and nothing to stack. Two scenarios that do
    # not need to share a process should not share one.
    echo "== driving mark-as-read =="
    LM_MAIL_THEME="$MODE" \
    xvfb-run -a --server-args="-screen 0 1400x900x24" \
      dbus-run-session -- bash -c "
        /opt/app.AppImage >/tmp/read.log 2>&1 &
        app=\$!
        sleep 16
        xwd -root -silent | convert xwd:- png:/out/read-0-list-$MODE.png

        # The first list row. NOTE: 440,150 is the middle column just under the
        # toolbar, measured from compose-0-main-light.png.
        xdotool mousemove \${ROW_X:-440} \${ROW_Y:-150} click 1
        sleep 4
        xwd -root -silent | convert xwd:- png:/out/read-1-opened-$MODE.png
        kill \$app 2>/dev/null || true
      "
    echo "== app log (mark-as-read) =="
    sed -n 1,30p /tmp/read.log || true

    chmod 0644 /out/compose-*.png 2>/dev/null || true
    echo "== app log =="
    sed -n 1,30p /tmp/shot.log || true

    # ❗❗ THE THEME OF THE COMPOSE WINDOW, ASSERTED RATHER THAN PHOTOGRAPHED.
    # ⚠ No apostrophe may appear in this block: it lives inside a
    # single-quoted bash -c body, where one ends the string. That is the
    # hazard this file already documents in the other direction, and the
    # first draft of this very comment tripped it. Until
    # 2026-09-09 this window applied no theme at all — it mounts <Compose/> and
    # the theme state lives in <App/> — and tokens.css gives a document with no
    # data-theme the DARK token set. So a run with LM_MAIL_THEME=light produced
    # a file named ...-light.png containing a DARK compose window beside a light
    # main window, for months, and nothing said a word.
    # ⚠ The marker reports what the DOCUMENT carries, not what the code meant to
    # apply, so a theme computed and dropped still reads wrong here.
    # ⚠ Compose is opened by a real CLICK on New Message in this rig, so what
    # this asserts is the USER path - App handing its theme to open_compose -
    # and not the LM_MAIL_THEME eval, which reaches the window separately.
    # ❗❗ SHOWN TO FIRE, NOT MERELY TO PASS. On 2026-09-09 applyTheme in
    # Compose.tsx was stubbed to a no-op, the AppImage rebuilt, and this rig run
    # again: the marker reported theme=none and this row failed with rc 1 --
    # which is the pre-fix state reproduced exactly. A green here means the
    # compose window really carries a theme, not that the check is asleep.
    CT=$(grep -o "COMPOSE_WINDOW_READY .*theme=[a-z]*" /tmp/shot.log \
         | sed "s/.*theme=//" | head -1)
    echo "compose theme: ${CT:-<none reported>} (mode: $MODE)"
    [ "$CT" = "$MODE" ] || {
      echo "FAIL: compose window theme=${CT:-unset} but the run mode is $MODE"
      exit 1
    }

    # ❗❗ THE ASSERTION IS HERE, NOT ON A PIXEL. A screenshot shows a label; the
    # queue row is what proves the click reached the IPC command and the store.
    echo "== the queue =="
    sqlite3 "$DB" "SELECT id, kind, state, substr(target,1,60) FROM operations;" || true
    N=$(sqlite3 "$DB" "SELECT COUNT(*) FROM operations WHERE kind = \"Submit\";" || echo 0)
    echo "Submit rows: $N"
    [ "$N" = "1" ] || { echo "FAIL: expected exactly one queued Submit, got $N"; exit 1; }

    # ❗ The other half: opening a message must set the local \Seen bit AND
    # queue a SetFlags carrying the UID for THAT mailbox.
    echo "-- message_remote_ids --"
    sqlite3 "$DB" "SELECT message_id, mailbox_id, uid, remote_id FROM message_remote_ids;" || true
    echo "-- messages --"
    sqlite3 "$DB" "SELECT id, account_id, flags FROM messages;" || true
    F=$(sqlite3 "$DB" "SELECT COUNT(*) FROM operations WHERE kind = \"SetFlags\" AND target = \"4242\";" || echo 0)
    SEEN=$(sqlite3 "$DB" "SELECT flags & 1 FROM messages WHERE id = 7;" || echo 0)
    echo "SetFlags rows for uid 4242: $F ; local seen bit: $SEEN"
    [ "$SEEN" = "1" ] || { echo "FAIL: the message was not marked read locally"; exit 1; }
    [ "$F" = "1" ] || { echo "FAIL: expected one queued SetFlags for uid 4242, got $F"; exit 1; }
    chmod -R a+rw /out 2>/dev/null || true

    # ⚠⚠ A RIG THAT PRODUCED NO IMAGE MUST NOT EXIT 0. Session 33 had exactly
    # that failure — "the screenshot rig photographed nothing and exited 0" —
    # and the first run of THIS rig repeated it, refusing to find a window and
    # still reporting success because the drive step was wrapped in `|| true`.
    for f in /out/compose-0-main-'"$MODE"'.png /out/compose-1-open-'"$MODE"'.png \
             /out/compose-2-filled-'"$MODE"'.png /out/compose-3-sent-'"$MODE"'.png \
             /out/read-0-list-'"$MODE"'.png /out/read-1-opened-'"$MODE"'.png; do
      [ -s "$f" ] || { echo "FAIL: $f was not produced"; exit 1; }
    done
    ls -l /out/compose-*.png
  '
echo "shots in $OUT"
