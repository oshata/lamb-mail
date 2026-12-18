# `lm-imap` — the wire, and only the wire

[04 §2](../../docs/04-mail-engine.md#2-imap-client) describes a client with a
connection pool, TLS, capability negotiation, QRESYNC sync, a fetch planner and
an IDLE lifecycle. **This crate is the bottom of that: reading what a server
says, without hanging, panicking, or mis-parsing.** Nothing here opens a socket.

## Why the transport was missing on purpose

> ⚠⚠ **THIS SECTION DESCRIBES A STATE THAT ENDED ON 2026-08-19, and it is kept
> rather than deleted because the reasoning is what was worth writing down.**
> The transport arrived, the sync engine works, and **the TLS module has since
> left this crate entirely** — it became `lm-tls` on 2026-09-03 so that
> `lm-smtp` could share it. `lm_imap::client_config` and `lm_imap::connect`
> still resolve, as re-exports.
>
> ✅ The prediction below held: TLS needed **no async runtime**, because
> `rustls` hands back something implementing `std::io::Read` + `Write`. A
> runtime did arrive later, but owed to 04 §2.5's IDLE rather than to TLS —
> which is exactly the separation this section argued for.
> ⚠ Of the three decisions, the HTTP client is still not this crate's: `10 §5`
> and `deny.toml` still say `lm-policy` owns the only one in the workspace, and
> OAuth is what finally brought it.

Three decisions sat between here and a working sync engine, and each had a blast
radius bigger than this crate:

- **A TLS stack.** 04 §2.1 says `rustls` with `rustls-native-certs`. That is the
  workspace's first, and `deny.toml` already bans the OpenSSL family.
- **An async runtime.** `tokio` is in the workspace today with
  `default-features = false, features = ["sync"]` — channels only. Nothing here
  has a `net`, `io-util` or `rt` feature, and turning them on is a decision
  about the whole application's shape, not about IMAP.
- **An HTTP client**, for autoconfiguration (and later JMAP and OAuth). `10 §5`
  and `deny.toml` say `lm-policy` owns the only one in the workspace.

None of the three is needed to answer whether the parser is correct, and all
three are easier to get right against a parser that is already known to be. So
the seam is [`std::io::Read`] + [`std::io::Write`], and the whole protocol is
exercised against a recorded Dovecot and an adversarial in-process server with
no network at all.

⚠ **`Read`/`Write` is a slice-1 seam, not a final answer.** 04 §2.5's IDLE has
to wait on a socket *and* a wakeup *and* a cancellation token at the same time,
which blocking `Read` cannot express. Expect this to become an async trait, or
to be driven from a blocking thread per connection. What will not change is that
the parser is a pure function of bytes.

## The rule that is inverted from `lm-mime`

`lm-mime` turns a limit breach into a **partial result**, deliberately and for
good reason: a truncated message still has a subject worth showing, and refusing
it would hide mail the user has.

**Here a limit breach is an error, and the connection is the unit that fails.**
A truncated *message* is salvageable; a truncated *protocol stream* leaves the
reader at an offset it cannot reason about, and whatever it parses next is
whatever the peer arranged. There is nothing to keep.

Copying the wrong rule across this boundary is a realistic mistake, which is why
it is written at the top of `lib.rs` as well as here.

## What "must not hang" can actually mean

12 §3.1 requires that the client not hang under an adversarial server. There are
two hangs and only one is this crate's:

| | Cause | Defence |
| --- | --- | --- |
| The server **talks forever** | Legal untagged responses, never a tag | `Limits::max_untagged` — tested |
| The server **says nothing** | A silent socket | A read timeout, in the transport slice — **not here** |

Nothing in the IMAP grammar separates "a busy mailbox" from "a peer stringing
me along": unsolicited untagged responses are legal at nearly any point and
04 §2.5 depends on that. A **count** is the only available defence, which is why
`max_untagged` is a protocol bound rather than a tuning knob.

The second row is stated rather than faked. In-process, a silent reader returns
EOF, so the test asserts `Eof` instead of pretending to have exercised a timeout
that does not exist yet.

⚠ `packaging/perturb-imap.sh` scores a **timeout as red**. A non-terminating
parser cannot fail an assertion — that is how `lm-mime`'s infinite loop was
found, and it is the only way this class of bug ever shows up.

## Two grammars, one protocol

`FETCH`, `LIST` and `STATUS` are parenthesised and are tokenised.

`resp-text` — the tail of `OK`/`NO`/`BAD`/`BYE`/`PREAUTH` — is **not**. It is
free-form human text and may legally contain unbalanced parentheses, quotes and
braces. Tokenising it makes

```
a1 NO Can't open "Inbox (old)
```

a parse error instead of a message. It is scanned as raw bytes: an optional
`[BRACKETED CODE]` (depth-counted, because `[BADCHARSET ([UTF-8])]` nests), then
everything else verbatim.

Being lenient where the grammar is strict loses data; being strict where it is
free turns a server's prose into a dropped connection. Both directions are real.

## What is modelled, and what is deliberately not

**`ENVELOPE` is typed.** It is fixed-shape, small, and it is what ingest needs.

**`BODYSTRUCTURE` is kept as an `SExp`.** Every field of it exists to answer one
question — *which parts do I fetch?* — which is 04 §2.4's fetch planner, in a
later slice. Typing it now means guessing the shape that planner wants before it
exists, and a wrong guess is worse than none: an `SExp` cannot lose information
and a mis-typed struct silently can.

**Header bytes are never decoded here.** An `ENVELOPE` subject arrives as
`=?UTF-8?Q?Rechnung_f=C3=BCr_Gr=C3=BC=C3=9Fe?=` and stays that way. RFC 2047
decoding, address parsing and charset selection are `lm-mime`'s, tested against
41 perturbations there. A second implementation would not merely duplicate that
work — it would drift, and the drift shows up as two different subjects for one
message depending on which FETCH it came from.

**Mailbox names are raw bytes.** Whether a name is modified-UTF-7 or UTF-8
depends on whether `UTF8=ACCEPT` was enabled, which is session state this crate
does not hold. Decoding here would need that state and would be wrong half the
time.

## The corpus is a recording, not a fixture

`tests/dialogues/dovecot/` holds eleven dialogues captured from a real Dovecot
2.4.4 by `packaging/record-dovecot.sh`. Four of the forms in them would not have
been in a hand-written mock:

- **A literal followed by more of the same response line.** `BODY[1] {29}` …
  payload … ` BODY[2] {34}` … payload … `)`. A parser that treats a literal as
  ending the response returns one section and silently drops the other.
- **A partial fetch echoes the origin only.** Request `BODY.PEEK[TEXT]<0.12>`,
  response `BODY[TEXT]<0> {12}`. Echoing `<0.12>` is the natural thing to write.
- **Both `VANISHED` forms**, live and `(EARLIER)`, which 04 §2.3 treats
  differently.
- **`MODSEQ` before `FLAGS` on one message and after it on another**, in one
  session. Anything positional reads the modseq as flags.

⚠ Byte-exact **as recorded**, not reproducible: `UIDVALIDITY`, session ids and
the `(0.001 + 0.000 secs)` timings are server-chosen and move every run. These
are fixtures to replay, not a diff target to re-record against — and no test
here may assert on them.

⚠ A replay suite over an empty directory passes every test in it.
`the_corpus_is_present_and_was_not_silently_emptied` is the check that goes red,
and `perturb-imap.sh` deletes the corpus to prove it fires.
