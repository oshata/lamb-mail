#!/usr/bin/env python3
"""Generate a sync-session transcript for N messages.

Spike tool. The committed recording holds four messages; NFR-1/2/3 are
specified against 200,000, and there is no other way on this machine to put
that many messages into a store through the product's own ingest path.

WHAT IS SYNTHETIC AND WHAT IS NOT. The conversation is synthetic. Everything
below the transport is real: --seed-from replays this through
lm_imap::Session::sync_mailbox -> lm_sync::apply -> the store, so lm-mime
parses it, lm-ingest ingests it, lm-thread threads it and ICU builds the sort
keys. seed.rs already argues that this is the honest line.

The ReplayServer checks DIVERGENCE: every client command must match what the
client actually sends, byte for byte. So the command sequence here is copied
from the committed recording rather than invented.

Stream is CRLF. Literal sizes and RFC822.SIZE count CRLF, measured from the
committed recording rather than assumed.
"""
import os
import sys

N = int(sys.argv[1])
OUT = sys.argv[2]

# ⚠⚠ THREAD SIZE — messages per conversation. DEFAULTS TO 1, which reproduces
# every earlier run of this generator BYTE FOR BYTE. Sessions 25 and 26 both
# measured on the default, and their numbers must stay re-derivable.
#
# ⚠ WHY IT EXISTS. At 1 every message is a SINGLETON: no References, no
# In-Reply-To, a unique Subject. That corpus has no conversations at all, so
# lm-thread does no real work and `threading_closure`'s thread-closure step
# returns only the batch. An O(N^2) measured on it cannot be attributed to
# threading, and cannot be called "what a real mailbox does" either.
#
# ⚠ Threading is read from the MESSAGE HEADERS, not from ENVELOPE —
# lm-ingest/src/lib.rs:2625 uses header_text(msg, "in-reply-to") / "references".
# The headers below are therefore the load-bearing part; the ENVELOPE is kept
# consistent with them so the two sources cannot disagree.
THREAD = int(sys.argv[3]) if len(sys.argv) > 3 else 1
if THREAD < 1:
    sys.exit("thread size must be >= 1")

# ⚠⚠ VOCABULARY — `LM_VOCAB=real` (default) or `flat`.
#
# ❗ WHY THIS EXISTS. Every body used to read "Body of generated message N.
# Filler so the part has length.", so EVERY message contained the same words.
# A one-word full-text query therefore matched all 200,000 rows and bm25 had to
# rank the entire mailbox — which is the worst case there is, and it is the
# corpus session 28 measured NFR-3 on: 257-523 ms against a 150 ms bar, beside
# 39 ms for a selective query. The requirement names no selectivity, so that
# measurement could not say whether the product misses the bar or the FIXTURE
# does.
#
# ⚠ `flat` reproduces the old corpus byte for byte, for the same reason
# `LM_PROFILE=debug` was kept: sessions 25 through 28 measured on it and their
# numbers must stay re-derivable.
#
# ⚠⚠ AND THE FREQUENCIES ARE PINNED ON PURPOSE. The point is not "more
# realistic words" — it is a corpus whose SELECTIVITY IS KNOWN, so latency can
# be reported against hit fraction instead of against a word nobody can count.
# Four markers are injected at fixed intervals; everything else is drawn from a
# pool by a deterministic hash of the message index.
VOCAB = os.environ.get("LM_VOCAB", "real")
if VOCAB not in ("real", "flat"):
    sys.exit("LM_VOCAB must be 'real' or 'flat'")

# ⚠ Ordinary mail words, not lorem: the tokeniser folds diacritics and splits on
# punctuation, and a pool of nonsense would exercise neither.
POOL = (
    "meeting agenda budget proposal deadline schedule review approve reject "
    "shipment delivery tracking warehouse invoice payment refund receipt "
    "contract renewal clause signature draft revision comment feedback "
    "server database migration deployment rollback incident postmortem "
    "holiday travel booking hotel flight expense reimbursement policy "
    "recruitment interview candidate offer onboarding handover resignation "
    "quarterly annual monthly weekly forecast target revenue margin"
).split()

# marker -> every Nth message carries it. The last is deliberately rarer than
# one in a hundred thousand, so "almost nothing matches" is on the curve too.
# ⚠ The two middle intervals were added after the first curve came back with a
# gap in it: 5% answered in 16 ms and ~49% in 178 ms, so the 150 ms bar crosses
# somewhere between them and nothing measured where. A curve with a hole at the
# only interesting point is not a curve.
MARKERS = {
    "zzalpha": 1,        # every message      100%
    "zzepsilon": 5,      # every 5th           20%
    "zzzeta": 10,        # every 10th          10%
    "zzbeta": 20,        # every 20th           5%
    "zzgamma": 100,      # every 100th          1%
    "zzdelta": 50_000,   # every 50,000th       0.002%
}

def _words(i, count):
    """`count` words drawn from POOL, deterministic in i."""
    out = []
    h = (i * 2_654_435_761) & 0xFFFFFFFF
    for k in range(count):
        h = (h * 1_103_515_245 + 12_345) & 0xFFFFFFFF
        out.append(POOL[h % len(POOL)])
    return out

def body_text(i):
    if VOCAB == "flat":
        return f"Body of generated message {i}. Filler so the part has length."
    words = _words(i, 40)
    for marker, every in MARKERS.items():
        if i % every == 0:
            words.insert((i * 7) % len(words), marker)
    return " ".join(words) + "."

def _root(i):
    """First message of i's conversation."""
    return ((i - 1) // THREAD) * THREAD + 1

def subject_for(i):
    r = _root(i)
    # ⚠ Replies carry the SAME base subject, prefixed. lm-thread uses
    # references first and base_subject as a fallback; a thread whose members
    # had unrelated subjects would exercise only half of it.
    return f"Generated message {r}" if i == r else f"Re: Generated message {r}"

CAPS_PRE = ("IMAP4rev1 IMAP4rev2 LOGIN-REFERRALS ID ENABLE IDLE SASL-IR "
            "LITERAL+ STARTTLS AUTH=PLAIN")
CAPS_POST = ("IMAP4rev1 IMAP4rev2 SASL-IR LOGIN-REFERRALS ID ENABLE IDLE SORT "
             "SORT=DISPLAY THREAD=REFERENCES THREAD=REFS THREAD=ORDEREDSUBJECT "
             "MULTIAPPEND URL-PARTIAL CATENATE UNSELECT CHILDREN NAMESPACE "
             "UIDPLUS LIST-EXTENDED I18NLEVEL=1 CONDSTORE QRESYNC ESEARCH ESORT "
             "SEARCHRES WITHIN CONTEXT=SEARCH LIST-STATUS BINARY MOVE REPLACE "
             "SNIPPET=FUZZY PREVIEW=FUZZY PREVIEW SPECIAL-USE STATUS=SIZE "
             "SAVEDATE COMPRESS=DEFLATE INPROGRESS NOTIFY LITERAL+ UTF8=ACCEPT "
             "FILTER=SIEVE")

# ⚠ Senders cycle rather than repeat. A store where every message has the same
#   correspondent would make threading and any future list grouping trivial in
#   a way a real mailbox is not, and NFR-2 is about a list that has to sort and
#   group real variety.
SENDERS = [
    ("Alex Rivera", "alex"), ("Bea Lindqvist", "bea"), ("Carol Nwosu", "carol"),
    ("Dov Peled", "dov"), ("Emi Tanaka", "emi"), ("Farid Haddad", "farid"),
    ("Greta Olsen", "greta"), ("Hugo Marchand", "hugo"),
]

def body_for(i):
    name, local = SENDERS[i % len(SENDERS)]
    lines = [
        f"From: {name} <{local}@example.com>",
        "To: Test User <test@example.test>",
        f"Subject: {subject_for(i)}",
        # ⚠ Dates spread across days so date grouping and sort keys have real
        #   work to do; a mailbox stamped one instant is not a mailbox.
        f"Date: {_date_for(i)}",
        f"Message-ID: <gen-{i}@example.com>",
        # ⚠ Emitted ONLY for replies, so THREAD=1 stays byte-identical to every
        # earlier run. References names the whole ancestry, not just the parent.
        *( [] if i == _root(i) else [
            f"In-Reply-To: <gen-{i - 1}@example.com>",
            "References: " + " ".join(
                f"<gen-{j}@example.com>" for j in range(_root(i), i)),
        ] ),
        "MIME-Version: 1.0",
        "Content-Type: text/plain; charset=us-ascii",
        "",
        body_text(i),
        "",
    ]
    return "\r\n".join(lines).encode()

def _date_for(i):
    day = (i % 28) + 1
    hour = i % 24
    minute = i % 60
    month = ["Jan","Feb","Mar","Apr","May","Jun",
             "Jul","Aug","Sep","Oct","Nov","Dec"][(i // 28) % 12]
    return f"Mon, {day:02d} {month} 2026 {hour:02d}:{minute:02d}:00 +0000"

def envelope(i):
    name, local = SENDERS[i % len(SENDERS)]
    addr = f'(("{name}" NIL "{local}" "example.com"))'
    # ⚠ Field order: date subject from sender reply-to to cc bcc in-reply-to
    # message-id. in-reply-to was hardcoded NIL; it now tracks the headers so
    # the two descriptions of the same message cannot disagree.
    irt = "NIL" if i == _root(i) else f'"<gen-{i - 1}@example.com>"'
    return (f'("{_date_for(i)}" "{subject_for(i)}" '
            f'{addr} {addr} {addr} '
            f'(("Test User" NIL "test" "example.test")) NIL NIL {irt} '
            f'"<gen-{i}@example.com>")')

out = []
def S(line): out.append(b"S: " + line + b"\r\n")
def C(line): out.append(b"C: " + line + b"\r\n")

out.append(b"# lm-mail IMAP dialogue -- GENERATED, not recorded.\n")
out.append(f"# messages: {N}\n".encode())
out.append(b"# Generated by a spike tool to reach the scale NFR-1/2/3 name.\n")
out.append(b"# The conversation is synthetic; the ingest path it drives is real.\n")

S(f"* OK [CAPABILITY {CAPS_PRE}] Dovecot ready.".encode())
C(b'a0001 LOGIN "test" "testpass"')
S(f"a0001 OK [CAPABILITY {CAPS_POST}] Logged in".encode())
C(b"a0002 ENABLE QRESYNC")
S(b"* ENABLED QRESYNC")
S(b"a0002 OK Enabled (0.001 + 0.040 + 0.039 secs).")
C(b'a0003 SELECT "INBOX"')
S(b"* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft)")
S(b"* OK [PERMANENTFLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft \\*)] Flags permitted.")
S(f"* {N} EXISTS".encode())
S(f"* {N} RECENT".encode())
S(b"* OK [UNSEEN 1] First unseen.")
S(b"* OK [UIDVALIDITY 1787196507] UIDs valid")
S(f"* OK [UIDNEXT {N+1}] Predicted next UID".encode())
S(b"* OK [HIGHESTMODSEQ 6] Highest")
S(b"a0003 OK [READ-WRITE] Select completed (0.002 + 0.041 + 0.042 secs).")

C(b"a0004 UID SEARCH RETURN (ALL) ALL")
# ⚠⚠ THE PREDICTION ABOVE CAME TRUE, 2026-08-31, AND THIS IS WHAT REPLACED IT.
#    This block used to be:
#
#        C(b"a0004 UID SEARCH ALL")
#        # ⚠⚠ ONE LINE, however long. At 200k this is ~1.4 MB on a single line,
#        #    which is the first thing likely to hit lm-imap's parse limits —
#        #    and finding that out is part of the point of running this rather
#        #    than reasoning about it.
#        S(b"* SEARCH " + b" ".join(str(u).encode() for u in range(1, N + 1)))
#
#    It was the first thing to hit them. Seeding succeeded at 12,500 messages
#    and failed at 12,800, tracking the LINE LENGTH across `max_line`'s 64 KiB
#    rather than any message count —
#    docs/spike/uid-search-line-limit-2026-08-31-s27.log.
#
# ⚠ `CAPS_POST` advertises ESEARCH, so the client now sends the RFC 4731 form
#   and this must answer in kind. The shape is not invented here: it is what a
#   REAL Dovecot sent when the live fixture was re-recorded the same day —
#   `* ESEARCH (TAG "a0004") UID ALL 1:4` — see
#   crates/lm-imap/tests/dialogues/live/sync-session.imap.
S(f'* ESEARCH (TAG "a0004") UID ALL 1:{N}'.encode())
S(b"a0004 OK Search completed (0.001 + 0.041 secs).")

bodies = [body_for(i) for i in range(1, N + 1)]

# ⚠⚠ CHUNKED AT 200, AND THIS IS NOT A STYLE CHOICE. 04 §2.4 says the envelope
#    pass goes "in chunks of 200 UIDs" and `sync.rs` implements it with
#    ENVELOPE_CHUNK = 200, so the client sends ceil(N/200) metadata commands,
#    not one. An earlier version of this generator emitted a single
#    `UID FETCH 1:N` and PASSED AT N=4 — because 4 is under the chunk size —
#    then died at N=5000 with "connection closed by the server", which is what
#    a divergence looks like from the client's end. Measured, not reasoned.
CHUNK = 200
n_chunks = (N + CHUNK - 1) // CHUNK
for c in range(n_chunks):
    lo = c * CHUNK + 1
    hi = min((c + 1) * CHUNK, N)
    # `UidSet::to_imap` renders a contiguous run as "lo:hi", and a single UID
    # as just "lo" — so a final chunk of one must not be written "lo:lo".
    uset = f"{lo}:{hi}" if lo != hi else f"{lo}"
    tag = f"a{5 + c:04d}"
    C(f"{tag} UID FETCH {uset} (UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE)".encode())
    for i in range(lo, hi + 1):
        b = bodies[i - 1]
        # Body octets after the blank line, and the line count, as Dovecot reports.
        part = b.split(b"\r\n\r\n", 1)[1]
        nlines = part.count(b"\r\n")
        S((f"* {i} FETCH (UID {i} FLAGS (\\Recent) "
           f'INTERNALDATE "20-Aug-2026 03:28:27 +0000" RFC822.SIZE {len(b)} '
           f"ENVELOPE {envelope(i)} "
           f'BODYSTRUCTURE ("text" "plain" ("charset" "us-ascii") NIL NIL "7bit" '
           f"{len(part)} {nlines} NIL NIL NIL NIL))").encode())
    S(f"{tag} OK Fetch completed (0.001 + 0.042 secs).".encode())

BODY_TAG0 = 5 + n_chunks
for i in range(1, N + 1):
    tag = f"a{i + BODY_TAG0 - 1:04d}"
    b = bodies[i - 1]
    C(f"{tag} UID FETCH {i} (BODY.PEEK[])".encode())
    S(f"* {i} FETCH (UID {i} BODY[] {{{len(b)}}}".encode())
    # ⚠ The literal's bytes go out as their own lines, each already CRLF
    #   terminated inside `b`; the closing paren is a line of its own, exactly
    #   as the committed recording has it.
    for ln in b.split(b"\r\n")[:-1]:
        S(ln)
    S(b")")
    S(f"{tag} OK Fetch completed (0.001 + 0.042 secs).".encode())

C(f"a{N + BODY_TAG0:04d} LOGOUT".encode())
S(b"* BYE Logging out")
S(f"a{N + BODY_TAG0:04d} OK Logout completed (0.001 + 0.000 secs).".encode())

with open(OUT, "wb") as f:
    f.write(b"".join(out))
print(f"wrote {OUT}: {N} messages, {sum(len(x) for x in out)} bytes")
