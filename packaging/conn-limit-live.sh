#!/usr/bin/env bash
# 04 §2.1's reactive connection limit, against a Dovecot that imposes one.
#
# covers: crates/lm-sync/src/pool.rs crates/lm-sync/src/driver.rs crates/lm-sync/examples/conn-limit-live.rs crates/lm-imap/src/lib.rs
#
# ⚠⚠ THIS HARNESS USED TO BE UNTRACKED, AND THE STATED REASON WAS MEASURED AND
# FOUND FALSE (2026-08-30). The convention said the Dovecot-dependent live
# harnesses "cannot be run on demand", so tracking them would leave "a red
# light nobody can clear and therefore a red light nobody reads." That premise
# holds for the keyring/X-display harnesses. It does not hold here:
#
#   · `sleep-live` is TRACKED and needs dovecot + keyring/dbus + X + logind.
#   · `reindex-live` is TRACKED and needs dovecot + X.
#   · this harness needs dovecot ALONE — a strict SUBSET of both — and both of
#     those tracked harnesses read `current`, so the predicted unclearable red
#     light is not what actually happens to a docker-Dovecot harness here.
#
# ❗ AND IT COST SOMETHING BEFORE IT WAS FIXED. The (c) work (595ed57, 602d20b)
# added a mailbox-scoping parameter and edited THIS HARNESS'S OWN DRIVER,
# `examples/conn-limit-live.rs`, to pass `None` through it. The estate read
# GREEN for a day over evidence describing a driver that no longer existed,
# because nothing watched this file. It COMPILED throughout — which is what
# made the green look earned.
#
# ⚠ The paths are FILE-LEVEL on purpose, not `crates/lm-sync crates/lm-imap`.
# Crate-level would redden on every lm-sync change, and this run costs a docker
# Dovecot. These four are what the run actually exercises: the pool it walks
# down, the driver that classifies the refusal, `is_connection_limit` in
# lm-imap — the only route to `DriverError::ConnectionLimit` — and the driver
# program itself, which is the path that drifted.
#
# # What this proves that the unit tests cannot
#
# `crates/lm-sync/src/driver.rs`'s tests build `ResponseCode::Other { name:
# "LIMIT" }` BY HAND, so they would pass unchanged even if `lm-imap`'s parser
# turned a real server's bytes into something else. This run is the only thing
# that closes that link — and it closes it implicitly, because
# `DriverError::ConnectionLimit` is reachable ONLY through `is_connection_limit`.
#
# ⚠ `mail_max_userip_connections = 1` is the whole fixture. It is injected
# through `DOVECOT_EXTRA_CONF`, a seam `lib/dovecot-tls.sh` already had, so the
# TLS setup and all of its hard-won gates stay in ONE place.
#
# ⚠ Implicit TLS, not cleartext, because the driver has no cleartext path.
# The cleartext rig in `measure-dovecot-limit.sh` can observe the wire bytes but
# cannot drive `run_pass_pooled`.
#
# ⚠⚠ THIS SAID `Security` OFFERS "a deliberately-refused `StartTls`" UNTIL
# 2026-09-02, AND THAT EXPIRED when session 32 implemented the transport.
# Corrected rather than deleted: the claim was true when written and nothing
# re-read it, which is this repo's most repeated failure.
# ❗ The SUBSTANCE of the choice is unchanged — implicit TLS is still the right
# fixture here, because what this rig measures is `mail_max_userip_connections`
# against the POOL, and how the socket got its TLS is irrelevant to that.
# ⚠ STARTTLS IS STILL NOT DRIVEN AGAINST A REAL SERVER ANYWHERE IN THIS
# ESTATE. `negotiate_starttls` has unit tests over generic R/W, including the
# pipelining refusal, and the UI half is photographed — but no rig has ever
# completed a STARTTLS handshake with Dovecot. That is a real gap, named here
# because this is the file someone would reach for to close it.
#
# Usage:  bash packaging/conn-limit-live.sh
set -uo pipefail

IMAGE="dovecot/dovecot:latest"
NAME="lm-conn-limit"
USER_NAME="test"
USER_PASS="testpass"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo"

# ⚠ Takes the harness lock: it drives docker AND runs cargo against the shared
#   tree and the shared cargo volume.
. "$repo/packaging/harness-lock.sh"
lm_harness_lock conn-limit-live

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
  rm -f "$repo/dist/tls-test-ca.der"
}
trap cleanup EXIT

# ⚠⚠ THE VARIABLE UNDER TEST, and the reason this harness exists at all.
# ⚠ `LM_CONN_LIMIT` is the CONTROL KNOB, not a tuning parameter. Set it high
#   (e.g. 10) and the server stops enforcing anything — the run must then FAIL,
#   reporting that the pass succeeded and nothing was tested. A harness that
#   still passed there would be passing for the wrong reason, which is the
#   failure class this estate keeps finding.
export DOVECOT_EXTRA_CONF="mail_max_userip_connections = ${LM_CONN_LIMIT:-1}"

. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

echo
echo "==> driving the pool against a server whose mail_max_userip_connections = ${LM_CONN_LIMIT:-1}"
docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  bash -lc "export PATH=/root/.cargo/bin:\$PATH; cargo run -q --release --example conn-limit-live -p lm-sync -- 127.0.0.1 $port $USER_NAME $USER_PASS dist/tls-test-ca.der"
rc=$?

echo
echo "==> dovecot's own log (the refusal should be visible here too)"
# ⚠⚠ BRACED. The first version was `grep ... || echo A` followed by a bare
# `echo B`, so B printed on EVERY run — including runs where the grep SUCCEEDED.
# A warning that always fires is a warning nobody can read, and it sat in the
# committed evidence of the run that first proved this harness works.
if ! docker logs "$NAME" 2>&1 | grep -iE 'connection_limit|Maximum number of connections'; then
  echo "  ⚠ the server never logged a connection-limit refusal — if the run above"
  echo "    passed anyway, it passed for the wrong reason"
fi

docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true

echo
echo "EXIT_RC=$rc"
exit $rc
