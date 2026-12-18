#!/usr/bin/env bash
# Prove the CONNECTION DRIVER against a real Dovecot over TLS — 02 §3, 02 §8.
#
# ⚠⚠ WHY THIS EXISTS SEPARATELY FROM imap-tls-live.sh. That harness proves the
# TRANSPORT: that rustls negotiates and that the certificate is really verified.
# This one proves the CALLER — the thing that was missing until 2026-08-20, when
# `lm_imap::connect` had been green for a session with no call site anywhere in
# the workspace and `lto` + `strip` were deleting the whole TLS stack from the
# shipped binary as unreachable.
#
# What runs here in ONE process: credential → egress policy → TLS connect →
# LOGIN → 04 §2.3's sync → `lm_sync::apply` → rows in a real SQLite store →
# `MailboxState` persisted so the next pass is incremental.
#
# ⚠⚠ THE TWO LOAD-BEARING ROWS ARE THE ONES THAT MUST FAIL:
#   - the same sync with the PLATFORM trust store must be REFUSED, or a green
#     run cannot distinguish "verification works" from "verification is off";
#   - a host the egress policy does not allow must be refused BEFORE the socket,
#     or 10 §5 is decorative. The failure has to be `Denied` specifically — a
#     connection timeout would also be an error and would mean the check never
#     ran.
#
# ⚠ WHAT THIS DOES NOT COVER, named rather than implied: the keyring. The
# credential comes from a stub, because a container cannot host a Secret Service
# with a usable default collection — measured, and `secret-tool` fails there
# identically. `packaging/keyring-matrix.sh` row 7 covers the store itself; the
# uncovered seam is `KeyringCredentials::fetch`, four lines.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/sync-live.sh
set -euo pipefail

IMAGE="dovecot/dovecot:latest"
# ⚠ A different container name from imap-tls-live.sh, so running one does not
# `docker rm -f` the other's server out from under it.
NAME="lm-sync-live"
USER_NAME="test"
USER_PASS="testpass"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# ⚠⚠ THE HARNESS LOCK. Added 2026-08-30 after an audit that finally used the
# right predicate — docs/spike/lockless-audit-2026-08-30-s26.log. This harness
# `cargo run --release`s against the MOUNTED checkout, which BUILDS into the
# shared `target/`, and it took no lock at all. Five `*-live.sh` shared that
# hole, and they are five of the seven that nothing reminds you to run: the
# scripts nothing tracks were the scripts nothing protected.
# ⚠ Taken BEFORE `mktemp -d` so a refusal leaves no work directory behind.
# ⚠ Host-run, so `lm_harness_lock` works directly. The CONTAINER harnesses
# cannot do this — a host flock is invisible inside the container — which is
# why they use `lm_require_wrapper` instead. Three previous counts of
# "lock-less scripts" missed that distinction and counted all seventeen of
# them as unprotected.
. "$repo/packaging/harness-lock.sh"
lm_harness_lock sync-live
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
  rm -f "$repo/dist/tls-test-ca.der"
}
trap cleanup EXIT

# ⚠ XOAUTH2 is added to the ADVERTISED mechanisms so the client's SASL exchange
# meets a real server's parser. ⚠⚠ It does NOT make the server able to validate
# a token — that needs an oauth2 passdb with an introspection endpoint or a
# signing key — so what this buys is the REJECTION path, which is the subtle
# half. See the rows in the example, which say so themselves.
# ⚠⚠ `oauth2_introspection_mode` IS REQUIRED THE MOMENT xoauth2 IS ADVERTISED.
# Without it Dovecot`s AUTH PROCESS dies at startup — "Cannot initialize oauth2:
# Missing oauth2_introspection_mode setting" — while the master process and the
# TLS listener come up perfectly. The run then fails at the first LOGIN with
# `BYE Auth process broken`, which reads like a client bug.
# ⚠ `local` means Dovecot validates tokens itself rather than calling out over
# HTTP. It still has no key to validate WITH, so every token is refused — which
# is exactly what these rows want: see the example, which says what that does
# and does not prove.
export DOVECOT_EXTRA_CONF="auth_mechanisms = plain login xoauth2
oauth2_introspection_mode = local"

. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

set +e
docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  bash -c "cargo run -q --release --example sync-live -p lm-sync -- 127.0.0.1 $port $USER_NAME $USER_PASS dist/tls-test-ca.der"
rc=$?
set -e

echo
echo "==> server-side log (nothing here should be an error)"
docker logs "$NAME" 2>&1 \
  | grep -viE 'starting up|Logged in|Disconnected|Mailbox .*(created|deleted)|Server shutting|Connection closed' \
  || true

docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true

# ⚠ The EXIT CODE is the verdict, not the summary line — the example exits
# non-zero when any check is wrong. HANDOFF's harness-hygiene note: the
# harnesses in this directory have three incompatible summary formats and the
# exit code is the only thing common to all of them.
exit $rc
