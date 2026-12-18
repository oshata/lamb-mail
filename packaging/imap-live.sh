#!/usr/bin/env bash
# The sync engine against a REAL IMAP server — 04 §2.3 and §2.4.
#
# ⚠️ WHY THIS EXISTS AND THE REPLAY DOES NOT REPLACE IT. The recorded dialogues
# prove the client can read what Dovecot said on 2026-08-19 to the commands the
# RECORDER sent. They cannot prove that the commands the SYNC ENGINE sends are
# ones a server accepts — a replay asserts our own commands against our own
# earlier commands, which is a regression test and not a validation. Only a
# live server can answer "is this conversation valid IMAP".
#
# ⚠️ IT COSTS NO DEPENDENCY. `std::net::TcpStream` implements `Read` + `Write`,
# which is exactly the seam `lm-imap` was built against, so the whole of 04 §2.3
# runs against a live server without deciding anything about tokio or rustls.
# That is the payoff of slice 1's seam, collected here.
#
# ⚠ Plaintext, to a container on loopback. TLS is the transport slice; wrapping
# these bytes in rustls changes none of them. And no host port is claimed —
# docker assigns an ephemeral one on 127.0.0.1 for the life of the run, because
# ~/Dev/DevEnv/registry/ports.tsv warns ports are global on this machine.
#
# Run from the repo root (it drives docker itself, like keyring-matrix.sh):
#
#   bash packaging/imap-live.sh
#
# ⚠ Re-recording the committed replay fixture is OPT-IN, because a live run that
# rewrote it as a side effect would make every run a source change:
#
#   RECORD_TO=crates/lm-imap/tests/dialogues/live/sync-session.imap \
#     bash packaging/imap-live.sh
#
# Do that only when the conversation has DELIBERATELY changed, and read the diff:
# a change in what the client sends is exactly what the replay test exists to
# catch.
set -euo pipefail

IMAGE="dovecot/dovecot:latest"
NAME="lm-imap-live"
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
lm_harness_lock imap-live
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

cat > "$work/99-live.conf" <<'EOF'
# Test rig only. Cleartext auth because the artefact under test is the IMAP
# conversation; TLS is the transport slice and wraps these bytes unchanged.
auth_allow_cleartext = yes
EOF

echo "==> starting $IMAGE"
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker run -d --name "$NAME" \
  -e USER_PASSWORD="{PLAIN}$USER_PASS" \
  -v "$work/99-live.conf:/etc/dovecot/conf.d/99-live.conf:ro" \
  -p 127.0.0.1::31143 \
  "$IMAGE" >/dev/null

version="$(docker run --rm --entrypoint /dovecot/sbin/dovecot "$IMAGE" --version | tr -d '\r\n')"

port=""
for _ in $(seq 1 40); do
  port="$(docker port "$NAME" 31143 2>/dev/null | head -1 | cut -d: -f2 || true)"
  if [ -n "$port" ] && (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    # ⚠⚠ `exec 3>&-` WITH NO COMMAND AND NO REDIRECT. This read
    # `exec 3>&- 2>/dev/null` until 2026-08-19, and `exec` with redirections but
    # no command applies them to the CURRENT SHELL, permanently — so every
    # diagnostic the script wrote to stderr after this line went to /dev/null
    # for the rest of the run. It cost an hour in `imap-tls-live.sh`, where a
    # liveness check fired correctly and its FAIL message was discarded, leaving
    # a script that exited 1 in total silence.
    exec 3>&- || true
    break
  fi
  sleep 0.5
done
[ -n "$port" ] || { echo "FAIL: dovecot never listened" >&2; docker logs "$NAME" >&2; exit 1; }
echo "==> Dovecot $version on 127.0.0.1:$port (ephemeral, loopback only)"

# ⚠ The example is built and run in the pinned container, never on this host —
# the host is immutable and has no Rust. `--network host` so it can reach the
# published loopback port.
set +e
docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  bash -c "cargo run -q --release --example live-sync -p lm-imap -- 127.0.0.1 $port $USER_NAME $USER_PASS ${RECORD_TO:-}"
rc=$?
set -e

echo
echo "==> server-side log (nothing here should be an error)"
docker logs "$NAME" 2>&1 \
  | grep -viE 'starting up|Logged in|Disconnected|Mailbox .*(created|deleted)|: (save|copy|expunge|delete|flag_change):|Server shutting' \
  || true

# ⚠ The container writes as root through the bind mount.
docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true

exit $rc
