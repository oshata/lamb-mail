#!/usr/bin/env bash
# covers: crates/lm-imap/src/sync.rs crates/lm-tls/src/lib.rs
# ⚠⚠ CORRECTED 2026-09-04. This said `crates/lm-imap/src/tls.rs`, which
# `harness-staleness.sh` had been warning did not exist. The file was not
# deleted — it MOVED, in `1a3270c` (2026-09-03, "extract lm-tls from lm-imap
# so lm-smtp can share it"). ❗ The stale path was not cosmetic: `covers:` is
# what decides when this harness must be re-run, and pointed at a path that
# cannot change because it does not exist, THIS HARNESS COULD NEVER BE MARKED
# STALE BY THE TLS CODE IT EXERCISES.
#
# Prove the STARTTLS transport against a real Dovecot — 04 §2.1's fallback tier.
#
# ⚠⚠ WHY THIS EXISTS SEPARATELY FROM imap-tls-live.sh. That one proves IMPLICIT
# TLS: a socket that is encrypted from its first byte. This one proves the
# UPGRADE — a cleartext greeting, a STARTTLS command, and a handshake performed
# in place on the same socket. They share a container and a certificate chain
# and exercise two entirely different code paths above the connect.
#
# ❗❗ THE GAP THIS CLOSES, NAMED HONESTLY. Until 2026-09-02 `negotiate_starttls`
# had unit tests over generic R/W — including the pipelining refusal, which is
# the attack the design exists for — and the onboarding picker was photographed,
# and NOTHING HAD EVER COMPLETED A STARTTLS HANDSHAKE WITH A REAL SERVER.
# `packaging/lib/dovecot-tls.sh` recorded that gap in a comment, and the comment
# outlived the seam it was waiting for.
#
# ⚠⚠ THE LOAD-BEARING ROW IS THE CAPABILITY RE-READ, and it is the row a mock
# cannot produce. The pre-handshake list arrives in CLEARTEXT and is therefore
# attacker-choosable; `Session::after_starttls` discards it and asks again.
# Dovecot advertises STARTTLS and LOGINDISABLED before the upgrade and NEITHER
# after — on its own, without anyone writing the two lists — so a client that
# carried the cleartext list over fails visibly. In a mock both lists are
# whatever the test author typed, and they differ only if someone remembered to
# make them differ.
#
# ⚠ And the SECOND row is the one that must FAIL: the same upgrade with the
# PLATFORM trust store has to be rejected. Without it a passing sync cannot
# distinguish "verification works on the STARTTLS path" from "verification is
# off on the STARTTLS path". Same discipline as imap-tls-live, applied to a path
# that builds its ClientConfig at a different moment.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/imap-starttls-live.sh
set -euo pipefail

IMAGE="dovecot/dovecot:latest"
NAME="lm-imap-starttls"
USER_NAME="test"
USER_PASS="testpass"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# ⚠ Host-run, so `lm_harness_lock` works directly — it `cargo run`s against the
# MOUNTED checkout and builds into the shared `target/`. Taken BEFORE
# `mktemp -d` so a refusal leaves no work directory behind.
. "$repo/packaging/harness-lock.sh"
lm_harness_lock imap-starttls-live
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

# ⚠⚠ `DOVECOT_STARTTLS=1` is what adds the cleartext listener on 31143 and sets
# `$starttls_port`. It is OPT-IN so the four harnesses already sourcing this
# library keep exactly the fixture they had — a shared file whose behaviour
# changes under its existing callers is how one new harness reddens four others.
export DOVECOT_STARTTLS=1
. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

# ⚠ A REFUSAL, not a silent skip, if the library did not set the port. An
# unset variable here would expand to an empty argument and the example would
# be handed four arguments instead of five — which it reports as a usage error,
# and a usage error is not a failed transport.
[ -n "${starttls_port:-}" ] || {
  echo "FAIL: dovecot-tls.sh did not set \$starttls_port under DOVECOT_STARTTLS=1" >&2
  exit 1
}

# ⚠ Seeded through the upgraded connection by the example itself: this listener
# refuses cleartext auth, so there is no way in that does not exercise the
# transport under test.
set +e
docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  bash -c "cargo run -q --release --example starttls-sync -p lm-imap -- 127.0.0.1 $starttls_port $USER_NAME $USER_PASS dist/tls-test-ca.der"
rc=$?
set -e

echo
echo "==> server-side log (nothing here should be an error)"
# ⚠ `Authentication failed` is NOT filtered out. The control row deliberately
# fails a handshake, and Dovecot logging a disconnect for it is the run working
# — but a LOGIN failure would mean the credential path broke, and that must
# stay visible.
docker logs "$NAME" 2>&1 \
  | grep -viE 'starting up|Logged in|Disconnected|Mailbox .*(created|deleted)|Server shutting' \
  || true

docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true
rm -f "$repo/dist/tls-test-ca.der"
exit $rc
