#!/usr/bin/env bash
# The container half of packaging/idle-live.sh. ⚠ RUN INSIDE the build
# container, never on the host — it installs packages and a CA certificate.
#
# Expects: PORT, USER_NAME, USER_PASS, CA_PATH, COLLECTION, RUN_SECS, STORE,
#          POLL_SECS, IDLE_SUBJECT.
set -uo pipefail

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null 2>&1
apt-get install -y -qq --no-install-recommends \
  dbus-x11 gnome-keyring ca-certificates sqlite3 >/dev/null 2>&1

# ⚠ The shipped binary trusts the platform store and nothing else — see
# engine-live-inner.sh, which explains why this is the only honest way in.
cp "$CA_PATH" /usr/local/share/ca-certificates/lm-idle-live-ca.crt
update-ca-certificates >/dev/null 2>&1

cargo build -q -p lm-app || { echo "BUILD_FAILED"; exit 2; }
BIN="$PWD/target/debug/lm-mail"

# ⚠ Unquoted heredoc: `$X` is expanded HERE, `\$X` is left for the inner shell.
# Getting it backwards is silent — engine-live-inner.sh's header records the run
# where the account was created and the daemon never started.
exec dbus-run-session -- bash -s <<INNER
set -uo pipefail
echo -n pw | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1 &
sleep 4

export LM_MAIL_SECRET_COLLECTION="$COLLECTION"
export XDG_DATA_HOME="$STORE"

# ⚠⚠ THE POLL INTERVAL IS AN HOUR, AND THAT IS THE WHOLE EXPERIMENT.
# engine-live proves the LOOP notices mail within its interval. This harness has
# to prove something the loop CANNOT do: notice within seconds. At
# --interval $POLL_SECS nothing the scheduler does can explain an arrival during
# this run, so a message that lands is evidence of IDLE and of nothing else.
# ⚠ If this number is ever lowered to "make the harness pass", the harness stops
# testing IDLE and starts testing the poll — silently, and it would still be
# green. That is the failure this comment exists to prevent.
if printf %s "$USER_PASS" | "$BIN" --add-account "$USER_NAME@example.com" \\
     --host 127.0.0.1 --port "$PORT" --username "$USER_NAME" \\
     --interval "$POLL_SECS"; then
  echo ADD_OK
else
  echo ADD_FAILED
  exit 2
fi

# ⚠⚠ NOTHING BELOW ASKS FOR A PASS. The daemon runs; the host delivers one
# message from outside this container while it does. With an hour-long interval
# the only path from that delivery to the store is 04 §2.5's watcher pushing
# Command::Push and the engine acting on it.
date +%s > /rig/daemon-started
DSTART=\$(date +%s)
"$BIN" --sync-daemon "$RUN_SECS"
echo "DAEMON_EXIT=\$?"
echo "DAEMON_ELAPSED=\$(( \$(date +%s) - DSTART ))"

DB="\$XDG_DATA_HOME/lm-mail/store.db"
echo "MESSAGES=\$(sqlite3 "\$DB" 'SELECT count(*) FROM messages;')"
echo "SUBJECTS=\$(sqlite3 "\$DB" 'SELECT group_concat(subject, "|") FROM messages;')"
echo "IDLE_ARRIVED=\$(sqlite3 "\$DB" "SELECT count(*) FROM messages WHERE subject = '$IDLE_SUBJECT';")"
INNER
