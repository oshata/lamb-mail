#!/usr/bin/env bash
# Prove the TLS transport against a real Dovecot — 04 §2.1.
#
# ⚠️ WHY THIS EXISTS SEPARATELY FROM imap-live.sh. That harness proves the
# PROTOCOL against a real server over cleartext, deliberately, because the
# artefact under test there is the IMAP conversation. This one proves the
# TRANSPORT: that rustls negotiates, that the certificate is actually verified,
# and that a full sync runs through it unchanged.
#
# ⚠️⚠️ THE LOAD-BEARING ROW IS THE ONE THAT MUST FAIL. The server's certificate
# is self-signed, so the run first connects with the PLATFORM trust store and
# requires the handshake to be REJECTED. Without that row a passing sync cannot
# distinguish "verification works" from "verification is off" — and turning
# verification off is exactly how a harness ends up proving nothing while
# looking green.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/imap-tls-live.sh
set -euo pipefail

IMAGE="dovecot/dovecot:latest"
NAME="lm-imap-tls"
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
lm_harness_lock imap-tls-live
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

# ⚠⚠ The Dovecot-with-TLS setup moved to `packaging/lib/dovecot-tls.sh` on
# 2026-08-20 so that `sync-live.sh` uses the SAME gates rather than a second
# copy of them. Every one of those gates exists because a run went green while
# proving nothing — the config-name mismatch that killed the server while the
# "unknown CA is rejected" row still passed, the `docker port` mapping that
# returns before anything listens, the `grep -q` that reports failure on a
# match under pipefail, and the `exec 3>&-` that silenced the whole script.
# Two copies of that would drift exactly where it costs the most.
. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

# ⚠ Seed a message so the sync has something to do. Cleartext is not available
# on this listener, so the seeding goes through the TLS client itself.
set +e
docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  bash -c "cargo run -q --release --example tls-sync -p lm-imap -- 127.0.0.1 $port $USER_NAME $USER_PASS dist/tls-test-ca.der"
rc=$?
set -e

echo
echo "==> server-side log (nothing here should be an error)"
docker logs "$NAME" 2>&1 \
  | grep -viE 'starting up|Logged in|Disconnected|Mailbox .*(created|deleted)|Server shutting' \
  || true

docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true
rm -f "$repo/dist/tls-test-ca.der"
exit $rc
