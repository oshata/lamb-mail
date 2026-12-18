#!/usr/bin/env bash
# Photograph 03 §11's Accounts pane against a store that actually has accounts
# in it — session 31.
#
# ⚠⚠ WHY THIS EXISTS BESIDE packaging/screenshot.sh RATHER THAN INSIDE IT.
# `screenshot.sh` runs the AppImage with a container's default HOME, so the
# store is empty, `setup_state` reports `needs_onboarding`, and the onboarding
# overlay covers the sheet. Its `settings-*` shots therefore CANNOT show this
# pane: they photograph an empty Accounts section behind a modal. A pane whose
# whole content is a list needs a store with a list in it.
#
# ⚠⚠ AND IT DOES NOT RUN ON THE VIEWPORT. :94 usually has the OWNER'S app on it
# — one mount and one lm-mail PID that are theirs — so a root screenshot there
# photographs their window, and two viewable normal windows is the case the
# selector is required to REFUSE on. Xvfb in a container has neither problem and
# is reproducible on a machine that is not this one.
#
# ❗❗ THE SCRATCH STORE IS SCRATCH. `HOME` and `XDG_DATA_HOME` point inside a
# throwaway directory and `DBUS_SESSION_BUS_ADDRESS`/`XDG_RUNTIME_DIR` are unset,
# so the owner's real store at ~/.local/share/lm-mail/store.db is not opened,
# not migrated and not touched. Nothing here needs a keyring: listing, pausing
# and resuming an account are store operations. Only Add and Remove reach the
# Secret Service, and neither is driven here.
#
# ⚠ The container writes as ROOT, so the scratch tree is removed through a
# container too — a host `rm -rf` on it fails halfway and leaves root-owned
# litter in $TMPDIR.
#
# ⚠⚠ DELIBERATELY NOT TRACKED BY harness-staleness.sh, AND THIS IS THE ARGUMENT
# RATHER THAN AN OVERSIGHT. The rule is "tracked = named perturb-*.sh, or
# declaring `# covers:`". This declares nothing, so it is not tracked, and it
# should stay that way: what this harness produces is IMAGES, and its value is a
# person looking at them. A staleness row would go green the moment a fresh log
# was committed — asserting "the pane was checked" when only "the script ran" is
# true. The estate already knows that a guard which fires with a plausible
# explanation is worse than no guard; this is the same failure with the sign
# flipped, and a green light nobody earned is the harder one to notice.
#
# Usage: bash packaging/shot-accounts.sh [path-to-appimage]
#        LM_MAIL_THEME=oled REMOVE_X=870 REMOVE_Y=537 bash packaging/shot-accounts.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPIMAGE="${1:-$ROOT/dist/Lamb-Mail-0.0.1-x86_64.AppImage}"
IMAGE="${SHOT_IMAGE:-ubuntu:22.04}"
OUT="$ROOT/dist/shots"
MODE="${LM_MAIL_THEME:-light}"

[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE" >&2; exit 1; }
mkdir -p "$OUT"

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/lm-shot-accounts.XXXXXX")"
# ⚠ Not an EXIT trap that only removes: see the note above about root ownership,
# and see HANDOFF item 7 — `INT TERM` in a harness trap manufactures false REDs.
# ⚠⚠ REMOVES EVERYTHING UNDER /scratch, NOT A NAMED LIST. The first version
# deleted `data` and `probe` by name and left `cache` — which the app also
# creates, also as root — so `rmdir` failed every time and each run left an
# empty root-owned directory in $TMPDIR. Eight of them accumulated in one
# session before anyone looked. A cleanup that names what it expects to find
# cleans up only what you thought of.
cleanup() {
  docker run --rm -v "$SCRATCH:/scratch" "$IMAGE" \
    find /scratch -mindepth 1 -maxdepth 1 -exec rm -rf {} + >/dev/null 2>&1 || true
  rmdir "$SCRATCH" 2>/dev/null || true
}
trap cleanup EXIT

echo "scratch: $SCRATCH"

# ⚠⚠ `--network host`, NOT `--network none`, and the first version of this
# script had `none`. apt-get cannot install Xvfb without a network, and under
# `set -eu` the install exited 100 with the container producing no output at
# all — which reads exactly like the app failing to start.
#
# ❗ WHAT MAKES THAT SAFE IS THE FIXTURE, NOT THE FLAG. Every seeded account is
# `kind = 'local'`, and `Account::from_columns` rejects any kind that is not
# `imap` outright — so `load_all` puts all three in its `bad` list and the sync
# driver never holds one. **These accounts cannot open a socket**, which is the
# same reason `main.rs`'s own probe fixture is `kind = 'local'`. The store is
# still scratch and the real one is still untouched.
docker run --rm --network host \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
  -e MODE="$MODE" -e REMOVE_X="${REMOVE_X:-}" -e REMOVE_Y="${REMOVE_Y:-}" \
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

    # 1. Create and migrate the store by letting the product open it. Launching
    #    briefly is the only path that runs the real migrations — a hand-rolled
    #    schema here would be 06 §3'"'"'s second copy that drifts.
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

    # 2. Three accounts, chosen so the pane shows all three states it can render
    #    and so the two that are easy to conflate are BOTH present:
    #      1 syncing        enabled, nothing wrong
    #      2 paused         enabled = 0                       -> dot offline
    #      3 paused AND expired  enabled = 0, auth_expired_at -> dot ERROR
    #    ❗ Account 3 is the whole reason `AccountStatus.enabled` exists. Its dot
    #    is red, not hollow, because `state_of` resolves the collision in
    #    error'"'"'s favour — so a pane deriving "is this off?" from the dot would
    #    print "Syncing" and offer Pause on an account that is already paused.
    sqlite3 "$DB" "
      DELETE FROM accounts;
      INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                            secret_handle, sync_policy, enabled, state, created_at, updated_at)
      VALUES
        (1,'"'"'u1'"'"','"'"'Work'"'"','"'"'lucas@example.com'"'"','"'"'local'"'"','"'"'{}'"'"','"'"'account:u1'"'"','"'"'{}'"'"',1,'"'"'{}'"'"',0,0),
        (2,'"'"'u2'"'"','"'"'Old address'"'"','"'"'old@example.org'"'"','"'"'local'"'"','"'"'{}'"'"','"'"'account:u2'"'"','"'"'{}'"'"',0,'"'"'{}'"'"',0,0),
        (3,'"'"'u3'"'"','"'"'Personal'"'"','"'"'lucas@example.net'"'"','"'"'local'"'"','"'"'{}'"'"','"'"'account:u3'"'"','"'"'{}'"'"',0,
           '"'"'{\"auth_expired_at\":1756700000,\"last_error\":\"invalid_grant\"}'"'"',0,0);
      INSERT INTO mailboxes (id, account_id, name, path) VALUES (1,1,'"'"'INBOX'"'"','"'"'INBOX'"'"');
      INSERT INTO mailboxes (id, account_id, name, path) VALUES (2,1,'"'"'Archive'"'"','"'"'Archive'"'"');
    "
    # WARNING: sender_display is REQUIRED and the first version of this insert
    # omitted it - the seed died with NOT NULL constraint failed. It is added by
    # migration 0002, which REBUILDS the messages table, so reading 0001 alone
    # - which is what the lm-sync test fixtures load - gives a column list that
    # is correct for those tests and wrong for a real store.
    # NOTE: no apostrophes or backticks in comments inside this container
    # script. It is one single-quoted argument to bash -c, so an apostrophe
    # closes it and the failure is a syntax error tens of lines away.
    # ⚠ Messages on account 1 so the confirmation'"'"'s counted sentence has real
    # numbers in it. A dialog photographed saying "0 messages" would prove the
    # sentence RENDERS and say nothing about whether the count is wired — which
    # is the half that matters, because a `COUNT(*)` that silently returned zero
    # would look identical.
    sqlite3 "$DB" "
      WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 1284)
      INSERT INTO messages (account_id, sender_display, date_received, body_state, created_at, updated_at)
      SELECT 1, '"'"'Someone'"'"', i, '"'"'none'"'"', 0, 0 FROM n;
    "
    echo "== accounts seeded =="
    sqlite3 "$DB" "SELECT id, display_name, enabled, state FROM accounts ORDER BY id;"

    # 3. Photograph with the Settings sheet open.
    echo "== capturing =="
    # ⚠⚠ THE SECOND SHOT CLICKS THE REAL BUTTON. It is driven with
    # `xdotool mousemove`+`click`, which goes through XTEST — the SAME reason
    # `.devenv/viewport.env` forbids `xdotool key --window`: `--window` sends
    # XSendEvent and the WebKit webview ignores synthetic events SILENTLY, so a
    # driver that used it would photograph an unchanged screen and report
    # success. There is no window manager under Xvfb, so there is no
    # `windowactivate` to do first and nothing else has focus to steal.
    #
    # ❗ The coordinates come from the FIRST shot rather than from the layout, so
    # they are a measurement of this build. If the pane moves they miss — and
    # the check for that is the third image, not this comment: a missed click
    # photographs the sheet WITHOUT the confirmation, which is visibly not the
    # dialog. `window.eval` returning `Ok` taught this project that "delivered"
    # and "happened" are different; a click is no better, and the image is what
    # separates them.
    LM_MAIL_THEME="$MODE" LM_MAIL_OPEN_SETTINGS=1 \
    xvfb-run -a --server-args="-screen 0 1400x900x24" \
      dbus-run-session -- bash -c "
        /opt/app.AppImage >/tmp/shot.log 2>&1 &
        app=\$!
        sleep 16
        xwd -root -silent | convert xwd:- png:/out/accounts-pane-$MODE.png

        # Row 1'"'"'s \"Remove…\" — the confirmation for an account that HAS
        # local mail, so the counted sentence has non-zero numbers in it.
        # NOTE: the default Y is 537, MEASURED on this build after the account
        # rows gained a second line. It was 493 while the buttons still sat
        # beside the address, and 493 now lands on empty space in the row -
        # which photographs a sheet with no dialog, exactly as designed.
        xdotool mousemove ${REMOVE_X:-870} ${REMOVE_Y:-537} click 1
        sleep 3
        xwd -root -silent | convert xwd:- png:/out/accounts-remove-confirm-$MODE.png

        # THIRD IMAGE: Escape must CANCEL the confirmation.
        #
        # WARNING: plain xdotool key, never --window. --window sends XSendEvent
        # and the WebKit webview ignores synthetic events SILENTLY - see
        # .devenv/viewport.env, where that cost a session a wrong diagnosis.
        # Plain key goes through XTEST and does reach the webview.
        #
        # WHY THIS IMAGE AND NOT A FOCUS RING: the ring is :focus-visible, which
        # is deliberately suppressed for a dialog opened by POINTER, so no
        # screenshot can evidence that focus MOVED. Escape closing the dialog CAN
        # be photographed, and it exercises the same keydown listener the focus
        # work added. This proves the HANDLER. The focus move itself remains
        # code-reviewed only, and is recorded that way rather than implied.
        xdotool key Escape
        sleep 2
        xwd -root -silent | convert xwd:- png:/out/accounts-escape-$MODE.png
        kill \$app 2>/dev/null || true
      "
    chmod 0644 /out/accounts-pane-$MODE.png /out/accounts-remove-confirm-$MODE.png /out/accounts-escape-$MODE.png 2>/dev/null || true
    echo "== app log =="
    sed -n 1,40p /tmp/shot.log || true
    ls -l /out/accounts-pane-$MODE.png /out/accounts-remove-confirm-$MODE.png /out/accounts-escape-$MODE.png
  '

echo "shots: $OUT/accounts-pane-$MODE.png $OUT/accounts-remove-confirm-$MODE.png"
