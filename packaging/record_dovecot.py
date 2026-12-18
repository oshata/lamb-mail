#!/usr/bin/env python3
"""Record byte-exact IMAP dialogues against a real Dovecot (12 §3.1).

Driven by `packaging/record-dovecot.sh`, which owns the container. This script
owns the conversation and the transcript format.

WHY THIS EXISTS. 12 §3.1 asks for recorded server dialogues replayed against
the client with byte-exact expectations. Four of its six sources (Gmail,
Outlook.com, Fastmail, Zimbra) are hosted and need real accounts; Dovecot is
packaged and runs here, so one of the six can be real rather than imagined.
A hand-written mock can only contain the responses its author already thought
of — which is the half of the corpus that catches nothing.

THE TRANSCRIPT FORMAT is reversible by construction. The raw byte stream is
split on `\\n` keeping the separator, and every physical piece is prefixed with
`C: ` or `S: `. Reconstruction strips exactly three bytes from each piece and
concatenates. That holds for any byte sequence, including a literal payload
with embedded newlines and a final chunk with no trailing newline.

THE CONTROL is `verify_roundtrip`: after writing, the file is read back, the
stream reconstructed, and the result required to equal the bytes actually seen
on the socket. Without it this script would emit a pretty-printed approximation
and call it a byte-exact capture, which is the kind of artefact this project
has repeatedly caught passing vacuously.

⚠ Byte-exact AS RECORDED is not the same as reproducible. UIDVALIDITY, session
identifiers and the `(0.001 + 0.000 secs)` timings Dovecot appends to OK
responses are server-chosen and differ every run. These files are fixtures to
replay, not a diff target to re-record against.
"""

import re
import socket
import sys
import time
from pathlib import Path

CRLF = b"\r\n"
LITERAL_AT_END = re.compile(rb"\{(\d+)\}\r\n$")


class Recorder:
    """One connection, with every byte in and out kept in order."""

    def __init__(self, host, port, timeout=20.0):
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        self.chunks = []  # [(b"C"|b"S", bytes)] in the order they crossed the socket
        self.buf = b""  # received but not yet consumed by a line read

    # -- raw plumbing ----------------------------------------------------

    def send(self, data: bytes):
        self.sock.sendall(data)
        self.chunks.append((b"C", data))

    def _fill(self):
        got = self.sock.recv(65536)
        if not got:
            raise EOFError("server closed the connection")
        self.chunks.append((b"S", got))
        self.buf += got

    def _read_exact(self, n: int) -> bytes:
        while len(self.buf) < n:
            self._fill()
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def _read_physical_line(self) -> bytes:
        while b"\n" not in self.buf:
            self._fill()
        i = self.buf.index(b"\n") + 1
        out, self.buf = self.buf[:i], self.buf[i:]
        return out

    def read_logical_line(self) -> bytes:
        """One response line, with any server literals spliced in.

        A server literal is `{n}` immediately before CRLF; the next n bytes are
        payload and the line continues after them. Anything else that looks
        like `{n}` mid-line is data, which is why the regex is anchored.
        """
        line = self._read_physical_line()
        while True:
            m = LITERAL_AT_END.search(line)
            if not m:
                return line
            line += self._read_exact(int(m.group(1)))
            line += self._read_physical_line()

    # -- command level ---------------------------------------------------

    def read_until_tagged(self, tag: bytes) -> list:
        """Read response lines until the one that completes `tag`."""
        lines = []
        while True:
            line = self.read_logical_line()
            lines.append(line)
            if line.startswith(tag + b" "):
                return lines

    def read_until_continuation(self) -> list:
        lines = []
        while True:
            line = self.read_logical_line()
            lines.append(line)
            if line.startswith(b"+ "):
                return lines

    def cmd(self, tag: str, text: str) -> list:
        self.send(tag.encode() + b" " + text.encode() + CRLF)
        return self.read_until_tagged(tag.encode())

    def greeting(self) -> bytes:
        return self.read_logical_line()

    def drain(self, seconds: float):
        """Collect anything the server volunteers within a window.

        Used for IDLE, where the interesting bytes are unsolicited and there is
        no tag to read up to.
        """
        deadline = time.monotonic() + seconds
        self.sock.settimeout(0.4)
        try:
            while time.monotonic() < deadline:
                try:
                    self._fill()
                except socket.timeout:
                    continue
        finally:
            self.sock.settimeout(20.0)

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


# -- transcript ----------------------------------------------------------


def runs(chunks):
    """Merge consecutive same-direction chunks. Direction changes are the
    only boundaries that matter; recv() splitting a line in two is not one."""
    merged = []
    for direction, data in chunks:
        if merged and merged[-1][0] == direction:
            merged[-1][1] += data
        else:
            merged.append([direction, bytearray(data)])
    return [(d, bytes(b)) for d, b in merged]


def render(chunks) -> bytes:
    """Prefix every physical line of the stream with its direction.

    Upper-case prefix (`C: `/`S: `) means the line's trailing newline is real.
    Lower-case (`c: `/`s: `) means the run ended mid-line and the newline in
    the file is padding to be dropped on the way back. IMAP practice makes the
    lower-case case rare -- we only transmit after a complete tagged response
    -- but `drain()` can end anywhere, so the format has to be total rather
    than merely usually right.
    """
    out = bytearray()
    for direction, data in runs(chunks):
        pieces = data.splitlines(keepends=True)
        for piece in pieces:
            if piece.endswith(b"\n"):
                out += direction + b": " + piece
            else:
                out += direction.lower() + b": " + piece + b"\n"
    return bytes(out)


def reconstruct_directed(body: bytes):
    """Inverse of `render`: the stream back, split into direction runs."""
    out = []
    for line in body.splitlines(keepends=True):
        if line.startswith(b"#"):
            continue
        direction = line[:1].upper()
        payload = line[3:]
        if line[:1].islower():
            payload = payload.rstrip(b"\n")
        if out and out[-1][0] == direction:
            out[-1][1] += payload
        else:
            out.append([direction, bytearray(payload)])
    return [(d, bytes(b)) for d, b in out]


def reconstruct(body: bytes) -> bytes:
    """Inverse of `render`, ignoring `#` header lines."""
    return b"".join(data for _, data in reconstruct_directed(body))


def header(scenario: str, version: str, recorded: str) -> bytes:
    return (
        b"# lm-mail IMAP dialogue capture -- 12 3.1\n"
        b"# scenario: " + scenario.encode() + b"\n"
        b"# server:   " + version.encode() + b"\n"
        b"# recorded: " + recorded.encode() + b"\n"
        b"# content:  synthetic throughout; no real mail, no real account.\n"
        b"# BYTE-EXACT AS RECORDED. Not reproducible: UIDVALIDITY, session ids\n"
        b"# and the timings in OK responses are server-chosen and move each run.\n"
        b"# Format: every physical line of the stream carries a 3-byte direction\n"
        b"# prefix. Strip 3 bytes from each line and concatenate to get the\n"
        b"# original stream back; the recorder asserts that round trip.\n"
    )


def verify_roundtrip(path: Path, chunks):
    """The control. A transcript that cannot rebuild the stream is not a capture."""
    body = path.read_bytes()

    # ⚠ Bytes alone are not enough. Concatenation is direction-blind, so a
    # transcript with every prefix wrong round-trips perfectly -- measured, not
    # assumed: swapping every `S: ` for `C: ` left the byte check green. The
    # direction run structure is compared first for that reason.
    if reconstruct_directed(body) != runs(chunks):
        want = [(d, len(b)) for d, b in runs(chunks)]
        got = [(d, len(b)) for d, b in reconstruct_directed(body)]
        raise SystemExit(
            f"ROUND TRIP FAILED for {path.name}: direction runs differ\n"
            f"  rebuilt : {got}\n"
            f"  original: {want}"
        )

    rebuilt = reconstruct(body)
    original = b"".join(data for _, data in chunks)
    if rebuilt != original:
        for i, (a, b) in enumerate(zip(rebuilt, original)):
            if a != b:
                raise SystemExit(
                    f"ROUND TRIP FAILED for {path.name}: first difference at byte {i}\n"
                    f"  rebuilt : {rebuilt[max(0, i - 40):i + 40]!r}\n"
                    f"  original: {original[max(0, i - 40):i + 40]!r}"
                )
        raise SystemExit(
            f"ROUND TRIP FAILED for {path.name}: length {len(rebuilt)} != {len(original)}"
        )


def write_transcript(outdir: Path, name: str, chunks, version: str, recorded: str):
    path = outdir / f"{name}.imap"
    path.write_bytes(header(name, version, recorded) + render(chunks))
    verify_roundtrip(path, chunks)
    served = sum(len(d) for dirn, d in chunks if dirn == b"S")
    print(f"  {path.name:<38} {len(chunks):>3} chunks  {served:>7} server bytes  roundtrip OK")
    return path


# -- the corpus ----------------------------------------------------------
#
# Synthetic throughout. The shapes are chosen to make the server emit the
# response forms 04 2.4's fetch planner has to read: a plain body, a
# multipart/alternative, a multipart/mixed with a non-text part, an RFC 2047
# encoded-word subject, and a UTF-8 8-bit body. BODYSTRUCTURE for those five
# covers most of what a parser gets wrong.

MESSAGES = [
    (
        "plain",
        "From: Alex Rivera <alex@example.com>\r\n"
        "To: Test User <test@example.test>\r\n"
        "Subject: Quarterly figures\r\n"
        "Date: Mon, 03 Aug 2026 09:14:00 +0000\r\n"
        "Message-ID: <a1@example.com>\r\n"
        "MIME-Version: 1.0\r\n"
        "Content-Type: text/plain; charset=us-ascii\r\n"
        "\r\n"
        "The figures are attached to the next one.\r\n",
    ),
    (
        "reply",
        "From: Bea Lindqvist <bea@example.com>\r\n"
        "To: Test User <test@example.test>\r\n"
        "Cc: Alex Rivera <alex@example.com>\r\n"
        "Subject: Re: Quarterly figures\r\n"
        "Date: Mon, 03 Aug 2026 10:02:00 +0000\r\n"
        "Message-ID: <b2@example.com>\r\n"
        "In-Reply-To: <a1@example.com>\r\n"
        "References: <a1@example.com>\r\n"
        "MIME-Version: 1.0\r\n"
        "Content-Type: multipart/alternative; boundary=\"bnd-alt-1\"\r\n"
        "\r\n"
        "--bnd-alt-1\r\n"
        "Content-Type: text/plain; charset=utf-8\r\n"
        "Content-Transfer-Encoding: quoted-printable\r\n"
        "\r\n"
        "Thanks =E2=80=94 looks right.\r\n"
        "--bnd-alt-1\r\n"
        "Content-Type: text/html; charset=utf-8\r\n"
        "\r\n"
        "<p>Thanks &mdash; looks right.</p>\r\n"
        "--bnd-alt-1--\r\n",
    ),
    (
        "attachment",
        "From: Carol Nwosu <carol@example.com>\r\n"
        "To: Test User <test@example.test>\r\n"
        "Subject: =?UTF-8?Q?Rechnung_f=C3=BCr_Gr=C3=BC=C3=9Fe?=\r\n"
        "Date: Tue, 04 Aug 2026 08:30:00 +0000\r\n"
        "Message-ID: <c3@example.com>\r\n"
        "MIME-Version: 1.0\r\n"
        "Content-Type: multipart/mixed; boundary=\"bnd-mix-1\"\r\n"
        "\r\n"
        "--bnd-mix-1\r\n"
        "Content-Type: text/plain; charset=utf-8\r\n"
        "\r\n"
        "See attached.\r\n"
        "--bnd-mix-1\r\n"
        "Content-Type: application/pdf; name=\"invoice.pdf\"\r\n"
        "Content-Disposition: attachment; filename=\"invoice.pdf\"\r\n"
        "Content-Transfer-Encoding: base64\r\n"
        "\r\n"
        "JVBERi0xLjQKJSBub3QgYSByZWFsIHBkZgo=\r\n"
        "--bnd-mix-1--\r\n",
    ),
    (
        "utf8-body",
        "From: =?UTF-8?B?w5hpdmluZCBTw7hyZW5zZW4=?= <oivind@example.com>\r\n"
        "To: Test User <test@example.test>\r\n"
        "Subject: Grus og grønt\r\n"
        "Date: Tue, 04 Aug 2026 11:45:00 +0000\r\n"
        "Message-ID: <d4@example.com>\r\n"
        "MIME-Version: 1.0\r\n"
        "Content-Type: text/plain; charset=utf-8\r\n"
        "Content-Transfer-Encoding: 8bit\r\n"
        "\r\n"
        "Smørrebrød, Grüße, æøå.\r\n",
    ),
    (
        "no-display-name",
        "From: ops@example.com\r\n"
        "To: Test User <test@example.test>\r\n"
        "Subject: Nightly job finished\r\n"
        "Date: Wed, 05 Aug 2026 02:00:00 +0000\r\n"
        "Message-ID: <e5@example.com>\r\n"
        "MIME-Version: 1.0\r\n"
        "Content-Type: text/plain; charset=us-ascii\r\n"
        "\r\n"
        "OK.\r\n",
    ),
]


def append(rec, tag, mailbox, raw, flags=None):
    """APPEND with a synchronising literal.

    Deliberately NOT LITERAL+: the continuation request is a response form the
    client has to handle, and seeding is a free place to exercise it.
    """
    payload = raw.encode("utf-8")
    flagpart = f"({flags}) " if flags else ""
    rec.send(
        f"{tag} APPEND {mailbox} {flagpart}{{{len(payload)}}}".encode() + CRLF
    )
    rec.read_until_continuation()
    rec.send(payload + CRLF)
    return rec.read_until_tagged(tag.encode())


def seed(host, port, user, password):
    """Populate the account. Not recorded -- this is arrangement, not dialogue."""
    r = Recorder(host, port)
    r.greeting()
    r.cmd("s1", f"LOGIN {user} {password}")
    for name in ("Archive", "Projects", "Projects/Migration"):
        r.cmd("s2", f'CREATE "{name}"')
    r.cmd("s3", 'SUBSCRIBE "Archive"')
    for i, (_, raw) in enumerate(MESSAGES):
        flags = "\\Seen" if i == 0 else None
        append(r, f"s4{i}", '"INBOX"', raw, flags)
    append(r, "s5", '"Archive"', MESSAGES[0][1], "\\Seen")
    r.cmd("s6", "LOGOUT")
    r.close()


def run(host, port, user, password, outdir, version, recorded):
    written = []

    def record(name, body):
        rec = Recorder(host, port)
        try:
            body(rec)
        finally:
            chunks = rec.chunks
            rec.close()
        written.append(write_transcript(outdir, name, chunks, version, recorded))

    def login(rec):
        rec.greeting()
        rec.cmd("a1", f"LOGIN {user} {password}")

    # 1 -- 2.1/2.2. The pre-login list differs from the post-login one, which
    # is exactly why 2.1 forbids trusting the greeting's copy after STARTTLS.
    def s1(rec):
        rec.greeting()
        rec.cmd("a1", "CAPABILITY")
        rec.cmd("a2", f"LOGIN {user} {password}")
        rec.cmd("a3", "CAPABILITY")
        rec.cmd("a4", "LOGOUT")

    record("01-greeting-capability-login", s1)

    # 2 -- 2.2 special-use detection, first source in the precedence order.
    def s2(rec):
        login(rec)
        rec.cmd("a2", 'LIST "" "*" RETURN (SPECIAL-USE)')
        rec.cmd("a3", 'LIST (SUBSCRIBED) "" "*"')
        rec.cmd("a4", 'LIST "" "%" RETURN (STATUS (MESSAGES UIDNEXT UIDVALIDITY HIGHESTMODSEQ))')
        rec.cmd("a5", 'NAMESPACE')
        rec.cmd("a6", "LOGOUT")

    record("02-list-special-use", s2)

    # 3 -- 2.3 step 1. ENABLE then SELECT, with the three values the sync
    # algorithm records: UIDVALIDITY, UIDNEXT, HIGHESTMODSEQ.
    def s3(rec):
        login(rec)
        rec.cmd("a2", "ENABLE QRESYNC")
        rec.cmd("a3", 'SELECT "INBOX"')
        rec.cmd("a4", 'STATUS "Archive" (MESSAGES UIDNEXT UIDVALIDITY HIGHESTMODSEQ)')
        rec.cmd("a5", 'EXAMINE "INBOX"')
        rec.cmd("a6", "LOGOUT")

    record("03-enable-select-qresync", s3)

    # 4 -- 2.4 envelope pass, verbatim, plus the chunking shape.
    def s4(rec):
        login(rec)
        rec.cmd("a2", "ENABLE QRESYNC")
        rec.cmd("a3", 'SELECT "INBOX"')
        rec.cmd("a4", "UID FETCH 1:* (UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE)")
        rec.cmd("a5", "UID FETCH 1:2 (UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE)")
        rec.cmd("a6", "LOGOUT")

    record("04-fetch-envelope-bodystructure", s4)

    # 5 -- 2.4 body pass. PEEK everywhere so \Seen is never set implicitly,
    # and the header-fields form because it is the one that returns a literal.
    def s5(rec):
        login(rec)
        rec.cmd("a2", 'SELECT "INBOX"')
        rec.cmd("a3", "UID FETCH 1 (BODY.PEEK[TEXT])")
        rec.cmd("a4", "UID FETCH 2 (BODY.PEEK[1] BODY.PEEK[2])")
        rec.cmd("a5", "UID FETCH 3 (BODY.PEEK[HEADER.FIELDS (FROM SUBJECT MESSAGE-ID)])")
        rec.cmd("a6", "UID FETCH 4 (BODY.PEEK[])")
        rec.cmd("a7", "UID FETCH 1 (BODY.PEEK[TEXT]<0.12>)")
        rec.cmd("a8", "LOGOUT")

    record("05-fetch-body-peek", s5)

    # 6 -- 2.3's fast path. Expunge, then resync with QRESYNC and read
    # VANISHED (EARLIER) rather than diffing a UID SEARCH.
    def s6(rec):
        login(rec)
        rec.cmd("a2", "ENABLE QRESYNC")
        lines = rec.cmd("a3", 'SELECT "INBOX"')
        uidvalidity = modseq = None
        for line in lines:
            m = re.search(rb"\[UIDVALIDITY (\d+)\]", line)
            if m:
                uidvalidity = m.group(1).decode()
            m = re.search(rb"\[HIGHESTMODSEQ (\d+)\]", line)
            if m:
                modseq = m.group(1).decode()
        rec.cmd("a4", "UID STORE 5 +FLAGS (\\Deleted)")
        rec.cmd("a5", "UID EXPUNGE 5")
        rec.cmd("a6", "CLOSE")
        rec.cmd("a7", f'SELECT "INBOX" (QRESYNC ({uidvalidity} {modseq} 1:5))')
        rec.cmd("a8", "LOGOUT")

    record("06-qresync-vanished", s6)

    # 7 -- 2.3's flag-delta path without QRESYNC: CONDSTORE CHANGEDSINCE.
    def s7(rec):
        login(rec)
        rec.cmd("a2", "ENABLE CONDSTORE")
        lines = rec.cmd("a3", 'SELECT "INBOX"')
        modseq = "1"
        for line in lines:
            m = re.search(rb"\[HIGHESTMODSEQ (\d+)\]", line)
            if m:
                modseq = m.group(1).decode()
        rec.cmd("a4", "UID STORE 2 +FLAGS (\\Flagged)")
        rec.cmd("a5", "UID STORE 3 +FLAGS (\\Answered)")
        rec.cmd("a6", f"UID FETCH 1:* (FLAGS) (CHANGEDSINCE {modseq})")
        rec.cmd("a7", "UID SEARCH ALL")
        rec.cmd("a8", "UID SEARCH UNSEEN")
        rec.cmd("a9", "LOGOUT")

    record("07-condstore-flag-deltas", s7)

    # 8 -- 2.2's MOVE row and UIDPLUS's APPENDUID/COPYUID.
    def s8(rec):
        login(rec)
        rec.cmd("a2", 'SELECT "INBOX"')
        rec.cmd("a3", 'UID MOVE 4 "Archive"')
        rec.cmd("a4", 'UID COPY 3 "Projects"')
        rec.cmd("a5", "LOGOUT")

    record("08-move-uidplus", s8)

    # 9 -- 2.2's UTF8=ACCEPT row (RFC 6855) and a LITERAL+ append, which is
    # the one that does NOT wait for a continuation.
    def s9(rec):
        login(rec)
        rec.cmd("a2", "ENABLE UTF8=ACCEPT")
        rec.send('a3 CREATE "Grüße/受信箱"'.encode("utf-8") + CRLF)
        rec.read_until_tagged(b"a3")
        rec.cmd("a4", 'LIST "" "*"')
        payload = MESSAGES[3][1].encode("utf-8")
        rec.send(f'a5 APPEND "INBOX" {{{len(payload)}+}}'.encode() + CRLF + payload + CRLF)
        rec.read_until_tagged(b"a5")
        rec.cmd("a6", "LOGOUT")

    record("09-utf8-literal-plus", s9)

    # 10 -- 2.3 step 2. A mailbox recreated server-side gets a new
    # UIDVALIDITY, which is the signal to drop local UIDs and resync.
    def s10(rec):
        login(rec)
        rec.cmd("a2", 'CREATE "Ephemeral"')
        rec.cmd("a3", 'SELECT "Ephemeral"')
        append(rec, "a4", '"Ephemeral"', MESSAGES[0][1])
        rec.cmd("a5", "CLOSE")
        rec.cmd("a6", 'DELETE "Ephemeral"')
        rec.cmd("a7", 'CREATE "Ephemeral"')
        rec.cmd("a8", 'SELECT "Ephemeral"')
        rec.cmd("a9", "LOGOUT")

    record("10-uidvalidity-bump", s10)

    # 11 -- 2.5. The interesting bytes are unsolicited, so a second connection
    # does the poking and only the idler is recorded.
    def s11(rec):
        login(rec)
        rec.cmd("a2", 'SELECT "INBOX"')
        rec.send(b"a3 IDLE" + CRLF)
        rec.read_until_continuation()
        poker = Recorder(host, port)
        poker.greeting()
        poker.cmd("p1", f"LOGIN {user} {password}")
        append(poker, "p2", '"INBOX"', MESSAGES[4][1])
        rec.drain(3.0)
        poker.cmd("p3", 'SELECT "INBOX"')
        poker.cmd("p4", "UID STORE 1 +FLAGS (\\Flagged)")
        poker.cmd("p5", "LOGOUT")
        poker.close()
        rec.drain(3.0)
        rec.send(b"DONE" + CRLF)
        rec.read_until_tagged(b"a3")
        rec.cmd("a4", "LOGOUT")

    record("11-idle-exists", s11)

    return written


def main():
    host, port, user, password, outdir, version = (
        sys.argv[1],
        int(sys.argv[2]),
        sys.argv[3],
        sys.argv[4],
        Path(sys.argv[5]),
        sys.argv[6],
    )
    recorded = sys.argv[7]
    outdir.mkdir(parents=True, exist_ok=True)
    print(f"seeding {user}@{host}:{port}")
    seed(host, port, user, password)
    print(f"recording into {outdir}")
    written = run(host, port, user, password, outdir, version, recorded)
    print(f"\n{len(written)} transcripts, all round-tripped")


if __name__ == "__main__":
    main()
