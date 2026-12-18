#!/usr/bin/env bash
# covers: crates/lm-smtp crates/lm-app/src/submit.rs
#
# Prove the SUBMISSION path against a real Postfix — 04 §7.
#
# ⚠⚠ WHY A REAL SERVER, when `perturb-smtp` already drives all eight security
# properties over a `Cursor`. Because a mock answers with whatever the test
# author wrote. The row that matters here is the CAPABILITY COMPARISON across
# the handshake, and Postfix produces it ON ITS OWN: with
# `smtpd_tls_auth_only = yes` it advertises no AUTH at all in cleartext and
# offers it once TLS is up. A client that carried the pre-handshake list over
# fails visibly. In a mock the two lists differ only if someone remembered to
# make them differ — which is the whole weakness of mocking a protocol peer.
#
# ❗ It is also the gap STARTTLS's IMAP half had until 2026-09-02: unit tests
# over generic R/W, a photographed UI, and no handshake with a real server
# anywhere in the estate. This closes the same gap for SMTP in the same session
# the crate was written, rather than a session later.
#
# ⚠ Postfix rather than Dovecot: the Dovecot image ships NO submission binary —
# checked, not assumed (`ls /usr/libexec/dovecot | grep submission` is empty), so
# the existing fixture cannot serve SMTP at all. And rather than a sink such as
# MailHog, which would take MAIL/RCPT/DATA happily and implement neither
# STARTTLS nor real AUTH — the parts worth testing.
#
# ⚠ SASL is `sasldb2` via `auxprop`, so there is no `saslauthd` and no second
# daemon in the picture. One container, one process tree.
#
# Run from the repo root (it drives docker itself):
#
#   bash packaging/smtp-live.sh
set -euo pipefail

IMAGE="${SMTP_IMAGE:-ubuntu:22.04}"
NAME="lm-smtp-live"
USER_NAME="test@example.test"
USER_PASS="testpass"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# ⚠ Host-run: it `cargo run`s against the MOUNTED checkout and builds into the
# shared `target/`. Taken BEFORE `mktemp -d` so a refusal leaves nothing behind.
. "$repo/packaging/harness-lock.sh"
lm_harness_lock smtp-live
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

echo "==> generating a throwaway CA and a server certificate signed by it"
# ⚠⚠ A REAL two-level chain — a CA that signs a server certificate, not one
# self-signed certificate used as its own trust anchor. `lib/dovecot-tls.sh`
# records that the self-signed form was tried first and rustls rejected it with
# `InvalidCertificate(BadSignature)`; a two-level chain is also what a real
# deployment looks like.
# ⚠ BOTH a DNS SAN and an IP SAN: rustls verifies the name it was given, and
# connecting to 127.0.0.1 needs the IP SAN.
openssl req -x509 -newkey rsa:2048 -sha256 -days 2 -nodes \
  -keyout "$work/ca.key" -out "$work/ca.crt" -subj "/CN=Lamb Mail test CA" >/dev/null 2>&1
openssl req -newkey rsa:2048 -nodes -keyout "$work/server.key" -out "$work/server.csr" \
  -subj "/CN=localhost" >/dev/null 2>&1
openssl x509 -req -in "$work/server.csr" -CA "$work/ca.crt" -CAkey "$work/ca.key" \
  -CAcreateserial -out "$work/server.crt" -days 2 -sha256 \
  -extfile <(printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\n') \
  >/dev/null 2>&1
chmod 0644 "$work/server.key" "$work/server.crt" "$work/ca.crt"
# ⚠ DER, not PEM: parsing PEM in the example would need `rustls-pemfile`, which
# RUSTSEC-2025-0134 flags as unmaintained and `deny.toml` scopes its unmaintained
# check to DIRECT dependencies precisely so a crate we choose gets caught.
mkdir -p "$repo/dist"
openssl x509 -in "$work/ca.crt" -outform der -out "$repo/dist/smtp-test-ca.der"

# ⚠⚠ The setup runs from a MOUNTED FILE, never `bash -c '…'`. An apostrophe in a
# comment ends a single-quoted container script silently; session 32 settled
# this and shot-grouped.sh took it one step further.
cat > "$work/setup.sh" <<'SETUP'
#!/usr/bin/env bash
set -eu
export DEBIAN_FRONTEND=noninteractive
echo "postfix postfix/main_mailer_type select Internet Site" | debconf-set-selections
echo "postfix postfix/mailname string mail.example.test" | debconf-set-selections
apt-get update -qq >/dev/null 2>&1
apt-get install -y -qq --no-install-recommends \
  postfix sasl2-bin libsasl2-modules ca-certificates >/tmp/apt.log 2>&1 \
  || { echo "APT FAILED"; tail -20 /tmp/apt.log; exit 1; }

mkdir -p /etc/ssl/lm
cp /certs/server.crt /etc/ssl/lm/server.crt
cp /certs/server.key /etc/ssl/lm/server.key
chmod 0644 /etc/ssl/lm/server.crt
chmod 0640 /etc/ssl/lm/server.key
chgrp postfix /etc/ssl/lm/server.key

mkdir -p /etc/postfix/sasl
cat > /etc/postfix/sasl/smtpd.conf <<CONF
pwcheck_method: auxprop
auxprop_plugin: sasldb
sasldb_path: /etc/sasldb2
mech_list: PLAIN LOGIN
CONF
echo "testpass" | saslpasswd2 -p -c -u example.test test
chgrp postfix /etc/sasldb2
chmod 0640 /etc/sasldb2

postconf -e "myhostname = mail.example.test"
postconf -e "mydestination ="
postconf -e "smtpd_tls_cert_file = /etc/ssl/lm/server.crt"
postconf -e "smtpd_tls_key_file = /etc/ssl/lm/server.key"
postconf -e "smtpd_tls_security_level = may"
# THE PROPERTY WORTH HAVING A REAL SERVER FOR: no AUTH is advertised until the
# connection is encrypted, so the capability list genuinely CHANGES across the
# handshake and a client that carried the old one over is caught.
postconf -e "smtpd_tls_auth_only = yes"
postconf -e "smtpd_sasl_auth_enable = yes"
postconf -e "smtpd_sasl_type = cyrus"
postconf -e "smtpd_sasl_path = smtpd"
postconf -e "smtpd_sasl_security_options = noanonymous"
postconf -e "smtpd_sasl_local_domain = example.test"
# permit_sasl_authenticated, reject — which is what makes an UNAUTHENTICATED
# relay attempt a genuine 554 from a real server, for the 5xx classification row.
postconf -e "smtpd_recipient_restrictions = permit_sasl_authenticated,reject"
postconf -e "smtpd_relay_restrictions = permit_sasl_authenticated,reject"
# Accept and discard: this rig proves the CONVERSATION, not delivery.
postconf -e "local_transport = discard"
postconf -e "virtual_transport = discard"
postconf -e "maillog_file = /dev/stdout"
# chroot off for submission so the SASL db path resolves.
postconf -M submission/inet="submission inet n - n - - smtpd"
postconf -P "submission/inet/syslog_name=postfix/submission"
postconf -P "submission/inet/smtpd_tls_security_level=may"
postconf -P "submission/inet/smtpd_sasl_auth_enable=yes"

echo "== postfix starting =="
exec postfix start-fg
SETUP
chmod 0755 "$work/setup.sh"

echo "==> starting $IMAGE with postfix"
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker run -d --name "$NAME" -p 127.0.0.1::587 \
  -v "$work:/certs:ro" -v "$work/setup.sh:/setup.sh:ro" \
  "$IMAGE" bash /setup.sh >/dev/null

# ⚠⚠ A LIVENESS GATE, and it is here because the first probe of this fixture
# FAILED against a server that was merely still installing. `docker port`
# answers from a Docker-side mapping and is not evidence that anything is
# listening — docker-proxy accepts and immediately closes, which presents as an
# empty greeting and a broken pipe, i.e. exactly like a broken client.
# ⚠ So this waits for a real `220`, not for a successful connect.
port=""
for _ in $(seq 1 90); do
  port="$(docker port "$NAME" 587 2>/dev/null | head -1 | cut -d: -f2 || true)"
  if [ -n "$port" ]; then
    greeting="$(timeout 3 python3 -c "
import socket,sys
try:
    s=socket.create_connection(('127.0.0.1',$port),timeout=2)
    sys.stdout.write(s.makefile('rb').readline().decode(errors='replace'))
except Exception:
    pass" 2>/dev/null || true)"
    case "$greeting" in 220*) break ;; esac
  fi
  port=""
  sleep 2
done
[ -n "$port" ] || {
  echo "FAIL: postfix never answered 220 on the submission port" >&2
  docker logs "$NAME" >&2
  exit 1
}
echo "==> Postfix submission on 127.0.0.1:$port (ephemeral, loopback only)"

set +e
docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  bash -c "cargo run -q --release --example submit -p lm-smtp -- 127.0.0.1 $port $USER_NAME $USER_PASS dist/smtp-test-ca.der"
rc=$?

# ── THE DISPATCHER, against the same server ────────────────────────────────
#
# ⚠⚠ The step above proves the WIRE. This one proves the QUEUE reaches it: a row
# enqueued through `lm_store::operations`, claimed, dispatched, and moved to
# `Done` by the same code the application runs. Until this existed the dispatcher
# had been tested only against a closure, and 04 §7's pipeline had no end-to-end
# evidence anywhere in the estate.
#
# ⚠ A `--ignored` TEST rather than an example, and not by preference: `lm-app` is
# `[[bin]]` with no library target, so nothing outside the crate can name
# `submit::`. `#[ignore]` keeps the estate's rule that `cargo test` must never
# require a server. ❗ The structural fix is to lift the dispatcher into its own
# crate; recorded in the test's own doc comment.
if [ "$rc" -eq 0 ]; then
  echo
  echo "==> the dispatcher, against the same Postfix"
  # ⚠⚠ THE CA PATH IS ABSOLUTE, AND THE RELATIVE FORM FAILED HERE FIRST.
  # `cargo run` runs with the invocation cwd (the workspace root); `cargo test`
  # runs the test binary with the PACKAGE root as cwd, so `dist/...` resolved to
  # `crates/lm-app/dist/...` and the CA was "No such file or directory". The
  # example step above uses the relative form and is correct to.
  # ⚠ And these comments live ABOVE the command, not inside it: a `#` line
  # between backslash continuations ends the command. That broke this block on
  # its first run — `docker run requires at least 1 argument`.
  docker run --rm --network host -v "$PWD:/work" -w /work \
    -e "SUBMIT_LIVE_HOST=127.0.0.1" -e "SUBMIT_LIVE_PORT=$port" \
    -e "SUBMIT_LIVE_USER=$USER_NAME" -e "SUBMIT_LIVE_PASS=$USER_PASS" \
    -e "SUBMIT_LIVE_CA=/work/dist/smtp-test-ca.der" \
    lm-mail/build-base:22.04 \
    bash -c "cargo test -q --release -p lm-app -- --ignored --nocapture a_queued_message_reaches_a_real_postfix"
  rc=$?
  # ⚠⚠ A FILTERED TEST RUN, AND IT IS ONLY SAFE BECAUSE OF THE `--ignored` FLAG.
  # This estate has twice read a filtered run as a crate result. Here the filter
  # is the POINT — every other test in `lm-app` is not ignored and is covered by
  # the unfiltered `cargo test --workspace` the perturbation harnesses run — but
  # the distinction is written down because the shape looks identical.
fi
set -e

echo
echo "==> server-side log"
# ⚠ Authentication FAILURES are not filtered out: the control row deliberately
# fails a handshake and a relay, and those must stay visible.
docker logs "$NAME" 2>&1 | grep -viE "postfix starting|daemon started|starting up" | tail -20 || true

docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true
rm -f "$repo/dist/smtp-test-ca.der"
exit $rc
