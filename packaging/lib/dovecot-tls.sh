#!/usr/bin/env bash
# Stand up a real Dovecot with TLS on an ephemeral loopback port.
#
# ⚠⚠ SOURCED, NOT RUN. `packaging/imap-tls-live.sh` and `packaging/sync-live.sh`
# both need this and it is deliberately in ONE place: every gate below was added
# because a run went green while proving nothing, and two copies of them would
# drift apart exactly where it costs the most.
#
# Requires the caller to have set: IMAGE, NAME, USER_NAME, USER_PASS, repo, work.
# Sets: $port, and writes $repo/dist/tls-test-ca.der for the client to trust.
#
# ⚠ The caller owns the trap/cleanup — a sourced file that installed its own
# would silently replace the caller's.
#
# ⚠ NOT indented inside the function body, deliberately: the Dovecot config is
# written with an unquoted heredoc and indenting its terminator stops it
# terminating. Found by doing it.

dovecot_tls_up() {
# ⚠ A REAL two-level chain: a CA that signs a server certificate, not one
# self-signed certificate used as its own trust anchor. The self-signed form
# was tried first and rustls rejected it with `InvalidCertificate(BadSignature)`
# — and a two-level chain is what a real deployment looks like anyway, so the
# run exercises the path that matters rather than an edge case.
#
# ⚠ The server certificate carries BOTH a DNS SAN and an IP SAN. rustls
# verifies the name it was given: connecting to 127.0.0.1 needs the IP SAN, and
# a certificate with only a CN and no SAN is refused outright by any modern
# verifier.
echo "==> generating a throwaway CA and a server certificate signed by it"
openssl req -x509 -newkey rsa:2048 -sha256 -days 2 -nodes \
  -keyout "$work/ca.key" -out "$work/ca.crt" \
  -subj "/CN=Lamb Mail test CA" \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" \
  >/dev/null 2>&1

openssl req -newkey rsa:2048 -nodes \
  -keyout "$work/server.key" -out "$work/server.csr" \
  -subj "/CN=localhost" >/dev/null 2>&1

openssl x509 -req -in "$work/server.csr" -CA "$work/ca.crt" -CAkey "$work/ca.key" \
  -CAcreateserial -out "$work/server.crt" -days 2 -sha256 \
  -extfile <(printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n') \
  >/dev/null 2>&1

chmod 0644 "$work/server.key" "$work/server.crt" "$work/ca.crt"

cat > "$work/99-tls.conf" <<'EOF'
# Test rig only. Implicit TLS on 31993 is the default listener — 04 §2.1 makes
# it the primary path and STARTTLS the fallback for servers that lack it.
#
# ⚠⚠ THIS COMMENT SAID STARTTLS "needs a stream-swap seam this slice does not
# have", AND THE SEAM LANDED 2026-09-02 while the comment stayed. Corrected
# rather than deleted: it was an honestly-recorded gap that outlived its own
# cause, which is this repo's most repeated failure.
# ✅ Set DOVECOT_STARTTLS=1 to add a CLEARTEXT listener on 31143 that offers
# STARTTLS; `$starttls_port` is then set alongside `$port`. Opt-in, so the four
# harnesses already sourcing this file get exactly the fixture they had.
auth_allow_cleartext = yes
ssl = yes
# ⚠⚠ THE CERTIFICATE IS MOUNTED OVER THE IMAGE'S OWN PATH rather than pointed
# at by a setting, and that was measured rather than guessed. Setting
# `ssl_server_cert_file` here is ACCEPTED by Dovecot 2.4 and then LOSES: the
# image ships /etc/dovecot/ssl/tls.{crt,key} and its own config wins, so the
# server kept presenting its self-signed snakeoil certificate while the run
# looked correctly configured. `openssl s_client` is what settled it —
# `issuer=CN=localhost` where ours says `issuer=CN=Lamb Mail test CA`.
#
# ⚠ (2.3's `ssl_cert = <path` was also renamed to `ssl_server_cert_file` in
# 2.4. The old spelling is a FATAL config error, not an ignored one, and the
# container then exits — which presents downstream as "connection refused".)
ssl_min_protocol = TLSv1.2
service imap-login {
  inet_listener imaps {
    port = 31993
    ssl = yes
  }
}
EOF

# ⚠⚠ AN OPTIONAL CAPABILITY OVERRIDE, and it exists for one reason: FR-2.2 has
# a CONDSTORE tier for servers without QRESYNC, and this image has QRESYNC — so
# without a way to take it away, that tier can only ever be unit-tested.
# `packaging/sync-condstore-live.sh` is the caller. Empty by default, so every
# existing harness gets the config it had.
# ⚠ Dovecot's `imap_capability` REPLACES the advertised list when written
# without a leading `+`; there is no syntax for removing one name. The full
# list therefore has to be spelled out, which is brittle — and is why the
# harness that sets it ASSERTS the tier it expected rather than assuming the
# override took.
# ⚠⚠ THE STARTTLS LISTENER, opt-in. `packaging/imap-starttls-live.sh` is the
# caller. It is a SEPARATE listener rather than a change to the existing one so
# that one container serves both transports and the two runs are comparable.
#
# ❗ `auth_allow_cleartext = no` is the load-bearing line and it OVERRIDES the
# global `yes` above (Dovecot takes the last value for a simple setting). It
# makes the server advertise LOGINDISABLED *before* the handshake and withdraw
# it after — which is what lets the client-side check prove the pre-TLS
# capability list was DISCARDED rather than carried over. With cleartext auth
# permitted, both lists would look the same and the check could not fail.
# ⚠ It does not restrict the TLS listener: this setting governs connections
# that are NOT encrypted, so login over 31993 and over the upgraded 31143 are
# both unaffected.
starttls_publish=""
if [ -n "${DOVECOT_STARTTLS:-}" ]; then
  cat >> "$work/99-tls.conf" <<'EOF'
auth_allow_cleartext = no
service imap-login {
  inet_listener imap {
    port = 31143
    ssl = no
  }
}
EOF
  starttls_publish="-p 127.0.0.1::31143"
fi

if [ -n "${DOVECOT_EXTRA_CONF:-}" ]; then
  printf '%s\n' "$DOVECOT_EXTRA_CONF" >> "$work/99-tls.conf"
fi

echo "==> starting $IMAGE with TLS"
docker rm -f "$NAME" >/dev/null 2>&1 || true
docker run -d --name "$NAME" \
  -e USER_PASSWORD="{PLAIN}$USER_PASS" \
  -v "$work/99-tls.conf:/etc/dovecot/conf.d/99-tls.conf:ro" \
  -v "$work/server.crt:/etc/dovecot/ssl/tls.crt:ro" \
  -v "$work/server.key:/etc/dovecot/ssl/tls.key:ro" \
  -p 127.0.0.1::31993 \
  $starttls_publish \
  "$IMAGE" >/dev/null

port=""
for _ in $(seq 1 40); do
  port="$(docker port "$NAME" 31993 2>/dev/null | head -1 | cut -d: -f2 || true)"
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
[ -n "$port" ] || { echo "FAIL: dovecot never listened on the TLS port" >&2; docker logs "$NAME" >&2; exit 1; }
echo "==> Dovecot TLS on 127.0.0.1:$port (ephemeral, loopback only)"

# ⚠ The STARTTLS port is waited for SEPARATELY. `docker port` answers from a
# Docker-side mapping and is not evidence that anything is listening — the
# comment on the loop above records that measurement — and a second listener in
# the same config can fail to bind on its own while the first is fine.
starttls_port=""
if [ -n "${DOVECOT_STARTTLS:-}" ]; then
  for _ in $(seq 1 40); do
    starttls_port="$(docker port "$NAME" 31143 2>/dev/null | head -1 | cut -d: -f2 || true)"
    if [ -n "$starttls_port" ] && (exec 3<>"/dev/tcp/127.0.0.1/$starttls_port") 2>/dev/null; then
      exec 3>&- || true
      break
    fi
    sleep 0.5
  done
  [ -n "$starttls_port" ] || {
    echo "FAIL: dovecot never listened on the STARTTLS port" >&2
    docker logs "$NAME" >&2
    exit 1
  }
  echo "==> Dovecot STARTTLS on 127.0.0.1:$starttls_port (cleartext until upgraded)"
fi

# ⚠⚠ A LIVENESS GATE, and it is here because the run once passed WITHOUT IT.
# The first version of this harness used Dovecot 2.3 setting names, so the
# container died at startup — and the client's "an unknown CA is REJECTED" row
# went GREEN, because a connection refused is indeed not a successful
# handshake. The load-bearing check reported success for the one reason that
# proves nothing. A TLS server that is not there must fail the RUN, not pass a
# row in it.
# ⚠⚠ THE LOG IS ASYNCHRONOUS TO THE SOCKET, so this waits for it rather than
# sampling once. MEASURED 2026-08-19: `docker port` returns the published
# mapping IMMEDIATELY — it is a Docker-side fact, not evidence that anything is
# listening — and even after a successful TCP connect, Dovecot has written ZERO
# log lines for about a second. A single sample here read an empty log and
# announced that the server had not started.
#
# ⚠ And the log is captured into a VARIABLE rather than piped into `grep -q`.
# Under `set -o pipefail`, `docker logs | grep -q` reports FAILURE on a MATCH:
# grep exits the moment it finds one, `docker logs` takes SIGPIPE, and the
# pipeline inherits the killed writer's status. An earlier version of this gate
# therefore announced "dovecot did not start" directly above a log line saying
# it had.
dlog=""
for _ in $(seq 1 20); do
  dlog="$(docker logs "$NAME" 2>&1 || true)"
  case "$dlog" in *"starting up"*) break ;; esac
  sleep 0.5
done

# ⚠⚠ AND A SEPARATE GATE FOR A SERVICE THAT DIED AFTER THE MASTER CAME UP,
# ADDED 2026-08-20 AFTER IT HAPPENED. Advertising `xoauth2` without
# `oauth2_introspection_mode` kills Dovecot's AUTH process at startup while the
# master and the TLS listener come up perfectly — so the port answers, the log
# says "starting up", the gate above passes, and every row in the run then fails
# at LOGIN with `BYE Auth process broken`, which reads like a client bug. The
# check above proves the SERVER started; this one proves nothing inside it is
# dead.
# ⚠ Deliberately AFTER the readiness wait: a Fatal from a service that is still
# being retried takes a couple of seconds to appear, and sampling before the
# wait would miss it.
case "$dlog" in
  *"Fatal:"*)
    echo "FAIL: dovecot started but a service died — the config is wrong, not the client" >&2
    echo "$dlog" | grep -E 'Fatal|command startup failed' | head -5 >&2
    exit 1
    ;;
esac
case "$dlog" in
  *"starting up"*) ;;
  *) echo "FAIL: dovecot never logged startup" >&2; printf '%s\n' "$dlog" >&2; exit 1 ;;
esac
case "$dlog" in
  *Fatal*|*"Error in configuration"*)
    echo "FAIL: dovecot logged a fatal error" >&2; printf '%s\n' "$dlog" >&2; exit 1 ;;
esac

# ⚠ The CA, not the server certificate: the client trusts the ISSUER.
# ⚠ Converted to DER so the example needs no PEM parser — `rustls-pemfile` is
# flagged unmaintained by RUSTSEC-2025-0134, and adding a dev-dependency that
# `cargo-deny` rejects to test a TLS stack would be an odd trade.
openssl x509 -in "$work/ca.crt" -outform der -out "$repo/dist/tls-test-ca.der"
}
