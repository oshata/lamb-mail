#!/usr/bin/env python3
"""Drive Dovecot past its per-user connection limit and record EXACTLY what it sends.

The design question this answers: does a real server signal a connection limit
with a machine-readable RFC 5530 code (`[LIMIT]`, `[INUSE]`), or only with
English prose? lm-imap parses ALERT by name and keeps every other code verbatim
in ResponseCode::Other{name,args}, so a code is usable and prose is not.

⚠ Records raw bytes. The point is the exact wire form, not a summary of it.
"""
import socket, sys, time

host, port, user, pw, want = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], int(sys.argv[5])

def recv(s, secs=3.0):
    s.settimeout(secs); out = b""
    try:
        while True:
            b = s.recv(65536)
            if not b: break
            out += b
            if len(out) > 200_000: break
    except socket.timeout:
        pass
    return out

conns = []
for i in range(1, want + 1):
    print(f"\n═══════════ CONNECTION {i} ═══════════", flush=True)
    s = socket.create_connection((host, port), timeout=10)
    conns.append(s)
    print(f"-- greeting --\n{recv(s, 3.0).decode('utf-8','replace')}", end="", flush=True)
    s.sendall(f'a{i} LOGIN {user} {pw}\r\n'.encode())
    print(f"-- after LOGIN --\n{recv(s, 4.0).decode('utf-8','replace')}", end="", flush=True)
    s.sendall(f'b{i} SELECT INBOX\r\n'.encode())
    print(f"-- after SELECT --\n{recv(s, 4.0).decode('utf-8','replace')}", end="", flush=True)

print("\n═══════════ RE-READING EVERY CONNECTION (a limit may kill an EARLIER one) ═══════════", flush=True)
for i, s in enumerate(conns, 1):
    data = recv(s, 2.0)
    print(f"-- conn {i} late traffic --\n{data.decode('utf-8','replace') if data else '(nothing)'}", flush=True)
for s in conns:
    try: s.close()
    except Exception: pass
