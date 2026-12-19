#!/usr/bin/env bash
# Capture Dark & Light screenshots across Onboarding, Mail, Calendar, Contacts,
# and Settings inside a headless Xvfb container using a disposable store.
#
# Usage: bash packaging/shot-views.sh [path-to-appimage]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPIMAGE="${1:-$ROOT/dist/Lamb-Mail-0.2.6-x86_64.AppImage}"
[ -f "$APPIMAGE" ] || { echo "no AppImage at $APPIMAGE" >&2; exit 1; }
APPIMAGE="$(readlink -f "$APPIMAGE")"
IMAGE="${SHOT_IMAGE:-ubuntu:24.04}"
OUT="$ROOT/dist/shots-v026"

mkdir -p "$OUT"

SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/lm-shot-views.XXXXXX")"
cleanup() {
  docker run --rm -v "$SCRATCH:/scratch" "$IMAGE" \
    find /scratch -mindepth 1 -maxdepth 1 -exec rm -rf {} + >/dev/null 2>&1 || true
  rmdir "$SCRATCH" 2>/dev/null || true
}
trap cleanup EXIT

docker run --rm --network host \
  -e APPIMAGE_EXTRACT_AND_RUN=1 \
  -e LIBGL_ALWAYS_SOFTWARE=1 -e GALLIUM_DRIVER=llvmpipe \
  -v "$APPIMAGE:/opt/app.AppImage:ro" \
  -v "$SCRATCH:/scratch" \
  -v "$OUT:/out" \
  "$IMAGE" bash -c '
    set -eu
    apt-get update -qq >/dev/null 2>&1 || true
    apt-get install -y -qq --no-install-recommends \
      xvfb xauth dbus-x11 x11-apps imagemagick sqlite3 xdotool ca-certificates \
      libegl1 libgl1 libgles2 libglx0 libgbm1 libdrm2 libdbus-1-3 \
      libgl1-mesa-dri libegl-mesa0 libwayland-client0 libwayland-server0 \
      libx11-6 libx11-xcb1 libxcb1 libxcb-render0 libxcb-shm0 \
      libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 \
      libxi6 libxinerama1 libxrandr2 libxrender1 \
      fontconfig fonts-dejavu-core >/tmp/apt.log 2>&1 \
      || { echo "apt-get failed:"; tail -20 /tmp/apt.log; exit 1; }

    export HOME=/scratch
    export XDG_DATA_HOME=/scratch/data
    export XDG_CACHE_HOME=/scratch/cache
    unset DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR || true
    mkdir -p "$XDG_DATA_HOME" "$XDG_CACHE_HOME"

    echo "== 1. onboarding screenshot =="
    LM_MAIL_THEME=dark \
    xvfb-run -a --server-args="-screen 0 1400x900x24" \
      dbus-run-session -- bash -c "
        /opt/app.AppImage >/tmp/ob.log 2>&1 &
        app=\$!
        for _ in \$(seq 1 25); do
          [ -n \"\$(find \"$XDG_DATA_HOME\" -name store.db 2>/dev/null | head -1)\" ] && break
          sleep 1
        done
        sleep 8
        xwd -root -silent | convert xwd:- png:/out/onboarding-dark.png
        kill \$app 2>/dev/null || true
      " || true

    DB=$(find "$XDG_DATA_HOME" -name store.db | head -1 || true)
    if [ -z "$DB" ]; then
      echo "no store.db created; app log:" >&2
      cat /tmp/ob.log >&2 || true
      exit 1
    fi

    NOW=$(date +%s)
    START=$((NOW - (NOW % 3600) + 3600))
    END=$((START + 7200))
    sqlite3 "$DB" "
      INSERT OR REPLACE INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                            secret_handle, sync_policy, enabled, state, created_at, updated_at)
      VALUES
        (1,\"u1\",\"Personal\",\"alex@example.com\",\"local\",\"{}\",\"account:u1\",\"{}\",1,\"{}\",0,0);
      INSERT OR REPLACE INTO mailboxes (id, account_id, name, path, role) VALUES
        (1,1,\"INBOX\",\"INBOX\",\"inbox\"),
        (2,1,\"Sent\",\"Sent\",\"sent\"),
        (3,1,\"Archive\",\"Archive\",\"archive\");
      DELETE FROM calendars WHERE uuid != \"local-personal\" AND uuid != \"local-birthdays\";
      INSERT OR REPLACE INTO events (id, calendar_id, uid, recurrence_id, summary, location, dtstart_utc, dtend_utc, is_all_day, is_floating, raw_ical, created_at, updated_at)
      VALUES
        (1,(SELECT id FROM calendars WHERE uuid=\"local-personal\"),\"ev1\",\"\",\"Design Review\",\"Room 4B\",$START,$END,0,0,\"BEGIN:VEVENT\nSUMMARY:Design Review\nEND:VEVENT\",$NOW,$NOW);
      INSERT OR REPLACE INTO occurrences (event_id, start_utc, end_utc, is_override)
      VALUES (1,$START,$END,0);
      INSERT OR REPLACE INTO address_books (id, account_id, name, read_only)
      VALUES (1,1,\"Personal Contacts\",0);
      INSERT OR REPLACE INTO contacts (id, address_book_id, uid, display_name, given_name, family_name, organization, title, is_vip, raw_vcard)
      VALUES
        (1,1,\"c1\",\"Ada Lovelace\",\"Ada\",\"Lovelace\",\"Analytical Engine\",\"Chief Mathematician\",1,\"BEGIN:VCARD\nFN:Ada Lovelace\nEND:VCARD\"),
        (2,1,\"c2\",\"Grace Hopper\",\"Grace\",\"Hopper\",\"COBOL Lab\",\"Rear Admiral\",0,\"BEGIN:VCARD\nFN:Grace Hopper\nEND:VCARD\");
      INSERT INTO contact_addresses (contact_id, kind, value, is_preferred) VALUES
        (1,\"email\",\"ada@example.org\",1),
        (1,\"phone\",\"+1 555-0101\",1),
        (2,\"email\",\"grace@example.org\",1);
    "

    shoot_suite() {
      local mode="$1"
      echo "== capturing views ($mode) =="
      LM_MAIL_THEME="$mode" \
      xvfb-run -a --server-args="-screen 0 1400x900x24" \
        dbus-run-session -- bash -c "
          /opt/app.AppImage >/tmp/suite-$mode.log 2>&1 &
          app=\$!
          sleep 14
          WID=\$(xdotool search --onlyvisible --class \"\" 2>/dev/null | head -1 || true)
          [ -n \"\$WID\" ] && xdotool windowfocus --sync \"\$WID\" || true
          xwd -root -silent | convert xwd:- png:/out/mail-$mode.png
          xdotool key Super_L+2 || true
          xdotool mousemove 215 96 click 1 || true
          sleep 2
          xwd -root -silent | convert xwd:- png:/out/calendar-$mode.png
          xdotool key Super_L+3 || true
          xdotool mousemove 295 96 click 1 || true
          sleep 2
          xwd -root -silent | convert xwd:- png:/out/contacts-$mode.png
          if [ \"$mode\" = \"dark\" ]; then
            xdotool key ctrl+comma
            sleep 2
            xwd -root -silent | convert xwd:- png:/out/settings-$mode.png
          fi
          kill \$app 2>/dev/null || true
        " || true
    }

    shoot_suite dark
    shoot_suite light
    chmod 0644 /out/*.png 2>/dev/null || true
    ls -lh /out
  '

echo "screenshots written to $OUT"
