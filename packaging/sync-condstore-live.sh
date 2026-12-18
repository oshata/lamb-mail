#!/usr/bin/env bash
# The SAME driver, against a server that does NOT advertise QRESYNC — FR-2.2's
# second tier, 04 §2.3.
#
# ⚠⚠ WHY THIS EXISTS SEPARATELY FROM sync-live.sh. That harness proves the
# QRESYNC path, because `dovecot/dovecot:latest` has QRESYNC and there is no
# way to ask it not to at run time. FR-2.2 also requires the CONDSTORE tier —
# and that tier matters for the largest provider there is, since Gmail
# advertises CONDSTORE and not QRESYNC. Without this run it could only ever be
# unit-tested, which is exactly the state that has produced four "the only
# caller is an example" findings in this tree.
#
# ⚠⚠ AND IT ALREADY FOUND ONE, in code an hour old. `ImapConnection::open`
# enabled QRESYNC and nothing else, so on a CONDSTORE-only server `SELECT`
# returned no `HIGHESTMODSEQ` (RFC 7162 §3.1.8 only requires it once CONDSTORE
# is ENABLEd), `save_state` stored NULL, `reconcile_for` found no modseq to
# change since, and the CONDSTORE branch was **unreachable by any server
# anywhere**. It unit-tested perfectly throughout.
#
# ⚠ THE CODE UNDER TEST IS IDENTICAL to sync-live's. Only the SERVER differs.
# The example takes the expected tier on argv so that a capability override
# which silently failed to apply scores RED rather than quietly re-running the
# QRESYNC path a second time.
#
# ⚠ Dovecot's `imap_capability` REPLACES the advertised list when written
# without a leading `+` — there is no syntax for removing one name — so the
# list below is spelled out in full, minus QRESYNC. It is brittle by
# construction, which is the other reason the tier is asserted by name.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/sync-condstore-live.sh
set -euo pipefail

IMAGE="dovecot/dovecot:latest"
# ⚠ Its own container name, so a run does not `docker rm -f` sync-live.sh's
# server out from under it.
NAME="lm-sync-condstore-live"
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
lm_harness_lock sync-condstore-live
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
  rm -f "$repo/dist/tls-test-ca.der"
}
trap cleanup EXIT

# ⚠ CONDSTORE is present and QRESYNC is not. ENABLE has to stay, or the client
# cannot enable CONDSTORE either and the run would prove the wrong thing.
export DOVECOT_EXTRA_CONF="imap_capability = IMAP4rev1 SASL-IR LOGIN-REFERRALS ID ENABLE IDLE NAMESPACE LITERAL+ UIDPLUS UNSELECT CHILDREN LIST-EXTENDED SPECIAL-USE MOVE CONDSTORE ESEARCH SEARCHRES WITHIN SORT THREAD=REFERENCES MULTIAPPEND"

. "$repo/packaging/lib/dovecot-tls.sh"
dovecot_tls_up

set +e
docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  bash -c "cargo run -q --release --example sync-live -p lm-sync -- 127.0.0.1 $port $USER_NAME $USER_PASS dist/tls-test-ca.der condstore"
rc=$?
set -e

echo
echo "==> server-side log (nothing here should be an error)"
docker logs "$NAME" 2>&1 \
  | grep -viE 'starting up|Logged in|Disconnected|Mailbox .*(created|deleted)|Server shutting|Connection closed' \
  || true

docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true

# ⚠ The EXIT CODE is the verdict — see the note at the end of sync-live.sh.
exit $rc
