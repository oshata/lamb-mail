#!/usr/bin/env bash
# The container half of packaging/engine-live.sh. ⚠ RUN INSIDE the build
# container, never on the host — it installs packages and a CA certificate.
#
# In its own file rather than a `docker run bash -c "…"` string on purpose: the
# outer version needed three levels of nested quoting around a password, a port
# and a sqlite query, and that is where a harness quietly stops testing what it
# says it does.
#
# Expects: PORT, USER_NAME, USER_PASS, CA_PATH, COLLECTION, RUN_SECS, STORE,
#          SEEN_SUBJECT, GONE_SUBJECT.
set -uo pipefail

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null 2>&1
apt-get install -y -qq --no-install-recommends \
  dbus-x11 gnome-keyring ca-certificates sqlite3 >/dev/null 2>&1

# ⚠⚠ THE CA GOES INTO THE SYSTEM TRUST STORE. `lm-app` calls
# `lm_imap::client_config(&[])` and has no way to be handed a CA — unlike
# sync-live's example, which takes one on argv. That is deliberate: the shipped
# binary trusts the platform store and nothing else, so this is the only honest
# way to point it at a throwaway CA, and it is what a real deployment does too.
cp "$CA_PATH" /usr/local/share/ca-certificates/lm-engine-live-ca.crt
update-ca-certificates >/dev/null 2>&1

cargo build -q -p lm-app || { echo "BUILD_FAILED"; exit 2; }
BIN="$PWD/target/debug/lm-mail"

# ⚠⚠ THE HEREDOC IS UNQUOTED, so `$X` is expanded by THIS shell and `\$X` is
# left for the inner one. Getting that backwards is silent: the first run of
# this harness wrote `"\$BIN"` on the daemon line and `"$BIN"` on the
# add-account line, so the account was created and the daemon was never run —
# and every later row failed for a reason that had nothing to do with them.
# Anything defined out here is written WITHOUT a backslash.
#
# ⚠ `dbus-run-session` gives this shell its own session bus, so the keyring
# below is private to the run and cannot touch the owner's.
# ⚠⚠ `<<INNER` IS UNQUOTED ON PURPOSE — `$BIN` is set in THIS shell and must
# be expanded HERE, not by the inner bash that never saw it.
# ❗❗ THE PRICE IS THAT EVERY BACKTICK BELOW IS COMMAND SUBSTITUTION, COMMENTS
# INCLUDED, AND TWO OF THEM WERE LIVE UNTIL 2026-08-30. The first-ever
# committed run of this harness printed `lm-app: command not found` and a
# stray `Finished dev profile` from a `cargo build -p lm-app` written inside a
# COMMENT. It was harmless only because command substitution splices STDOUT and
# `cargo build -q` writes to stderr: output with a NEWLINE in it would have
# ended the comment and left the rest as script.
# ⚠ So: escape every backtick in this heredoc, as line ~51 already did.
exec dbus-run-session -- bash -s <<INNER
set -uo pipefail
echo -n pw | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1 &
# ⚠ A fixed wait rather than a poll on the bus name: the daemon claims the name
# before it is ready to serve OpenSession, and a poll on the name goes green too
# early. keyring-matrix.sh waits the same way for the same reason.
sleep 4

export LM_MAIL_SECRET_COLLECTION="$COLLECTION"
export XDG_DATA_HOME="$STORE"

# ⚠⚠ THE PASSWORD GOES IN ON STDIN, NEVER argv. \`--password\` is refused by
# name — an argument is in /proc/<pid>/cmdline for every process this user owns
# and in shell history.
# ⚠ --interval 1 is floored to 30s by lm_sync::engine; it is written as 1 to say
# "as often as allowed" rather than to claim a one-second poll.
if printf %s "$USER_PASS" | "$BIN" --add-account "$USER_NAME@example.com" \\
     --host 127.0.0.1 --port "$PORT" --username "$USER_NAME" --interval 1; then
  echo ADD_OK
else
  echo ADD_FAILED
  exit 2
fi

# ⚠⚠ NOTHING BELOW TRIGGERS A PASS. The daemon is started and waited on; every
# sync in this window is the LOOP deciding an interval elapsed. The host appends
# mail partway through, from outside this container entirely.
# ⚠⚠ THE HOST WAITS FOR THIS FILE BEFORE IT STARTS ITS MID-RUN TIMER. Everything
# above — apt-get, update-ca-certificates, \`cargo build -p lm-app\` — happens
# inside the window the outer script would otherwise be timing, and that window
# GREW BY ~57 SECONDS on 2026-08-20 when \`lm-app\` gained reqwest. The mid-run
# mutations then landed BEFORE the first pass, so a message the harness expected
# to see expunged had never been stored, and the row reported a deletion-policy
# change that had not happened.
# ⚠ A sentinel file rather than a fixed pad: build time is not a constant and
# will keep growing.
date +%s > /rig/daemon-started
DSTART=\$(date +%s)
"$BIN" --sync-daemon "$RUN_SECS"
echo "DAEMON_EXIT=\$?"
# ⚠⚠ THE DAEMON'S OWN WALL CLOCK, not the container's. The shutdown row asserts
# that stopping WAKES the loop rather than waiting out its 60 s idle ceiling —
# a claim about the daemon, which the container's elapsed time stopped being a
# proxy for the moment the build got slower.
echo "DAEMON_ELAPSED=\$(( \$(date +%s) - DSTART ))"

DB="\$XDG_DATA_HOME/lm-mail/store.db"
echo "MESSAGES=\$(sqlite3 "\$DB" 'SELECT count(*) FROM messages;')"
echo "MAILBOXES=\$(sqlite3 "\$DB" 'SELECT count(*) FROM mailboxes;')"
# ⚠ The SUBJECTS, not just a count. "1 of 2 with the expected subject" cost a
# detour into the SQL once; printing what it actually got is what points at the
# data instead.
echo "SUBJECTS=\$(sqlite3 "\$DB" 'SELECT group_concat(subject, "|") FROM messages;')"
# ⚠⚠ 04 §2.3's OTHER HALF. Both of these messages were stored by the FIRST pass
# and then mutated ON THE SERVER while the daemon ran, so their values here can
# only have been written by a later, unasked-for pass.
# ⚠ Reported as raw values rather than as a verdict, for the reason the SUBJECTS
# line gives: a count sends you to the wrong layer.
echo "SEEN_FLAGS=\$(sqlite3 "\$DB" "SELECT flags FROM messages WHERE subject = '$SEEN_SUBJECT';")"
echo "GONE_FILED=\$(sqlite3 "\$DB" "SELECT count(*) FROM message_mailboxes mm JOIN messages m ON m.id = mm.message_id WHERE m.subject = '$GONE_SUBJECT';")"
echo "GONE_ROWS=\$(sqlite3 "\$DB" "SELECT count(*) FROM messages WHERE subject = '$GONE_SUBJECT';")"
INNER
