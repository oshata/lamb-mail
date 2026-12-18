# `lm-mime`

MIME parsing — [04 §4](../../docs/04-mail-engine.md#4-mime-handling-lm-mime).

**Everything except message generation and IDN.** The header block, RFC 2047,
RFC 5322 addresses, `Content-Type` with RFC 2231 parameters, transfer-encodings,
the multipart tree with its three limits, and 04 §4 rule 4's charset chain.

Evidence: [mime-headers-2026-08-18.md](../../docs/spike/mime-headers-2026-08-18.md).

## The one thing to know

Every byte this crate reads was chosen by **T1** — a sender who can send
arbitrary MIME ([10 §1](../../docs/10-security-privacy.md)). That shapes three
rules:

1. **`#![forbid(unsafe_code)]`**, which cannot be overridden by an inner `allow`.
   ⚠ Two dependencies sit on this path — `chardetng` and `encoding_rs` — and
   that is the cost 04 §4 rule 4 asks for by name. `cargo-deny` was run
   **before** they were added, not after, and they bring nothing transitively.
2. **Limits produce a partial result, never an error.** A message that breaches a
   limit is usually hostile *or* is one of the many real messages that violate
   the RFCs, and in both cases the user is better served by a list row with a
   subject on it. Everything dropped is recorded.
3. **Leniency is recorded.** Bare LF, bare CR, 8-bit headers, duplicate
   singletons, malformed encoded words — each sets a bit in `Quirks`, so *"why
   did this message parse strangely"* is answerable from the stored row rather
   than from mail the user may have deleted.

⚠️ **A quirk bit is a diagnostic, not a security verdict.** A message with no
quirks is not trustworthy and one with several is not hostile. Nothing should
branch on these to decide what to render — that is the sanitiser's job (10 §4
layer 2), and it does not get to relax because the headers looked tidy.

## Six things that are easy to get wrong and hard to notice

**The 8 KB header limit applies to the UNFOLDED value.** Applied per line it is
trivially evaded: fold every 70 bytes and the value is unbounded while no single
line breaches anything.

**A boundary delimiter counts only at the START of a line** (RFC 2046 §5.1.1).
Matched anywhere, a crafted body splits itself into parts a loose scanner never
saw. `a_boundary_string_inside_a_line_does_not_split_the_message` is the control.

**`_` is a space in an encoded WORD and a literal in a BODY.** One shared
quoted-printable implementation corrupts every body containing an underscore.
There are two functions on purpose.

**The decoded-size budget is message-wide, not per part.** Per part it bounds
nothing: 500 parts × 100 MB is 50 GB, which is a number rather than a limit.

**The declared charset wins even when it decodes badly.** 04 §4 rule 4's chain is
a *fallback* chain: a step that yields an answer ends it. A parser that
second-guesses the sender's own declaration produces a different order of
wrongness rather than less of it, and does so invisibly. The disagreement is
recorded as `CHARSET_MISDECLARED` instead. **Never a UTF-8 fallback** — that
turns legacy mail into a field of U+FFFD which cannot be undone.

**A display name is `None` when absent, never `Some("")` and never filled in from
the address.** [03 §272](../../docs/03-ui-spec.md) makes *"was there a display
name at all?"* a security fact — the address is omitted from the list when it
merely repeats the name — so inventing one makes that rule silently wrong and the
list looks completely normal afterwards. `lm-ingest::sender_display` is the only
place the two collapse.

## The corpus, and what is missing from it

[12 §3.2](../../docs/12-testing-quality.md) assembles ~4,000 messages from three
sources. Only one of them is something this machine can produce without mail:

- ❌ public torture-test corpora — needs the corpora;
- ❌ quirks observed in the wild — needs mail;
- ✅ **generated messages** exercising deep nesting, huge headers, mixed
  encodings, broken boundaries and RFC 2047 malformations — `adversarial_corpus_
  parses_as_committed` and `generated_hostile_messages_all_terminate_and_stay_
  within_their_limits`.

⚠️ 12 §3.2's rule applies to what exists: *a change that alters any expected parse
must update the expectation in the same commit with a justification.* A failure
there is a question, not a number to bump.

## Testing

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash -lc 'export PATH=/root/.cargo/bin:$PATH; cargo test -p lm-mime'
```

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash packaging/perturb-mime.sh
```

⚠️ **One row goes red by HANGING, and that is the point.** A parser that never
returns cannot fail an assertion. `pathological_input_terminates_and_returns_
something` is the only check that can catch it, and the harness scores a timeout
as RED rather than as something to investigate — the same shape as
`perturb-store.sh` P3 and P7.

⚠️ **This crate shipped with that hang for about an hour.** A refused encoded
word left the literal scan on a `=?` it never stepped over. The test found it by
hanging the whole test binary. The perturbation that reintroduces it then
reported **STILL TERMINATES**, because the fixture had no input of the shape that
reproduces — `=?=?=?…` parses structurally and is merely *rejected*, so it never
reaches the branch. The inputs that do are committed.

## Why the nine-image matrix does not check this crate

It would be **ceremony**, for the same reason the store's reader pool is not
matrix-covered: this is pure Rust with no dependencies, no FFI, no filesystem and
no locale input, so the axis the matrix varies is one this code is completely
insensitive to. Nine identical answers would not be evidence. The corpus is the
verification here, and 12 §3.2 says so.

## Deliberately not here

- **IDN / punycode and the confusable check** (04 §4 rule 6) — belongs with the
  UI that surfaces the warning.
- **Message generation** (04 §4's second half).
- **Anything above the parse.** `lm_ingest::from_mime` consumes this crate and
  is tested end to end, but nothing in the product calls *that* either — there is
  no sync engine to supply bytes and a `Delivery`.
