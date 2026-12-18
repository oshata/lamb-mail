#!/usr/bin/env bash
# The container half of packaging/idle-scope-live.sh. ⚠ RUN INSIDE the build
# container, never on the host — it installs packages and a CA certificate.
#
# Modelled on lib/engine-live-inner.sh, which is where the CA-into-the-system-
# trust-store reasoning and the dbus/keyring arrangement are argued. The
# difference is that this runs the daemon TWICE, because the thing under test is
# a value the watcher caches at CONNECT time, and the only way to change it is
# to reconnect.
#
# Expects: PORT, USER_NAME, USER_PASS, CA_PATH, COLLECTION, STORE,
#          P1_SECS, P2_SECS.
set -uo pipefail

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null 2>&1
apt-get install -y -qq --no-install-recommends \
  dbus-x11 gnome-keyring ca-certificates sqlite3 >/dev/null 2>&1

# ⚠⚠ THE CA GOES INTO THE SYSTEM TRUST STORE, for the reason engine-live-inner
# gives: `lm-app` calls `lm_imap::client_config(&[])` and has no way to be handed
# a CA on argv. The shipped binary trusts the platform store and nothing else.
cp "$CA_PATH" /usr/local/share/ca-certificates/lm-idle-scope-ca.crt
update-ca-certificates >/dev/null 2>&1

cargo build -q -p lm-app || { echo "BUILD_FAILED"; exit 2; }
BIN="$PWD/target/debug/lm-mail"

# ⚠⚠ THE HEREDOC IS UNQUOTED, so `$X` is expanded by THIS shell and `\$X` is left
# for the inner one. `$BIN` is set HERE and is NOT exported, so it must be
# written WITHOUT a backslash — engine-live-inner records what the other way
# costs: it wrote "\$BIN" on the daemon line, the account was created, the
# daemon never ran, and every later row failed for an unrelated-looking reason.
# ❗❗ AND EVERY BACKTICK BELOW IS COMMAND SUBSTITUTION, COMMENTS INCLUDED. That
# hazard was live in engine-live-inner until 2026-08-30, where it executed a
# `cargo build -p lm-app` written inside a comment. Escape every one.
exec dbus-run-session -- bash -s <<INNER
set -uo pipefail
echo -n pw | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1 &
# ⚠ A fixed wait rather than a poll on the bus name: the daemon claims the name
# before it can serve OpenSession. keyring-matrix.sh waits the same way.
sleep 4

export LM_MAIL_SECRET_COLLECTION="$COLLECTION"
export XDG_DATA_HOME="$STORE"
DB="\$XDG_DATA_HOME/lm-mail/store.db"

# ⚠⚠ THE PASSWORD GOES IN ON STDIN, NEVER argv.
# ⚠⚠ --interval 3600, AND THE WHOLE HARNESS DEPENDS ON IT. engine-live runs at
# the 30s floor so a SECOND periodic poll is observable. Here a periodic poll is
# the CONFOUND: it is whole-account by construction, so it would sync Archive on
# its own and every verdict below would be measuring the scheduler instead of
# the push. At 3600s the only pass after the startup one is a pass some IDLE
# push asked for.
if printf %s "$USER_PASS" | "$BIN" --add-account "$USER_NAME@example.com" \\
     --host 127.0.0.1 --port "$PORT" --username "$USER_NAME" --interval 3600; then
  echo ADD_OK
else
  echo ADD_FAILED
  exit 2
fi

# ⚠⚠ THE WATCHED SET NEEDS BOTH MAILBOXES, AND \`--add-account\` CANNOT SAY SO:
# it takes a single \`--mailbox\` and writes \`watched: vec![it]\`. Without Archive
# in the watched set \`plan_mailbox\` never resolves it, so Archive would go
# unsynced under EVERY scope — and the phase 2 verdict would pass while proving
# nothing. That is a green meaning the FIXTURE failed, which is the shape this
# estate keeps finding.
# ⚠ \`json_patch\` rather than a rewritten literal, so whatever else
# --add-account wrote into \`sync_policy\` survives, and rather than \`json_set\`,
# whose '\$.watched' path would need a dollar escaped through two shells.
sqlite3 "\$DB" "UPDATE accounts SET sync_policy = json_patch(sync_policy, '{\"watched\":[\"INBOX\",\"Archive\"]}') WHERE id = 1;" 2>&1
# ⚠⚠ PRINTED, AND THE OUTER SCRIPT ASSERTS ON IT. A fixture that silently failed
# to apply is exactly what this harness would otherwise report as a product
# result. If json_patch is unavailable or the column moved, this line says so.
echo "POLICY=\$(sqlite3 "\$DB" 'SELECT sync_policy FROM accounts WHERE id = 1;')"

# ── PHASE 1 — a FRESH account: no mailbox rows exist when the watcher connects ─
#
# ⚠⚠ THIS PHASE IS A MEASUREMENT, NOT A VERDICT, AND THE OUTER SCRIPT TREATS IT
# AS ONE. \`watcher.rs\` resolves INBOX's row id once per CONNECT and caches it;
# mailboxes are discovered by the first PASS. Which of those wins is a race, so
# this phase reports which way it went rather than asserting a side.
echo PHASE1_BEGIN
date +%s > /rig/phase1-started
"$BIN" --sync-daemon "$P1_SECS"
echo "P1_EXIT=\$?"
echo "P1_SUBJECTS=\$(sqlite3 "\$DB" 'SELECT group_concat(subject, "|") FROM messages;')"
echo "P1_MAILBOXES=\$(sqlite3 "\$DB" 'SELECT count(*) FROM mailboxes;')"
echo "P1_INBOX_ID=\$(sqlite3 "\$DB" "SELECT id FROM mailboxes WHERE path = 'INBOX';")"

# ── PHASE 2 — the SAME store, restarted: INBOX has a row BEFORE the connect ────
#
# ⚠⚠ THE RESTART IS THE EXPERIMENT. Nothing about the account changes; the only
# difference is that \`mailboxes\` is populated by the time the watcher resolves.
# If (c) works, this run's push names INBOX and the pass it drives skips Archive.
echo PHASE2_BEGIN
date +%s > /rig/phase2-started
"$BIN" --sync-daemon "$P2_SECS"
echo "P2_EXIT=\$?"
echo "P2_SUBJECTS=\$(sqlite3 "\$DB" 'SELECT group_concat(subject, "|") FROM messages;')"
INNER
