//! The adversarial server — 12 §3.1.
//!
//! > *"oversized literals, unsolicited untagged responses at arbitrary points,
//! > `BAD` mid-sequence, mismatched tags, and `UIDVALIDITY` changes
//! > mid-session. The client must not hang, panic, or corrupt local state
//! > under any of them."*
//!
//! HANDOFF called this the half of 12 §3.1 that can be built on this machine,
//! and it is also the half that finds things: a recording shows what a correct
//! server does, and nothing else.
//!
//! # ⚠ What "must not hang" can and cannot mean here
//!
//! Two different hangs, and only one of them is this crate's to prevent.
//!
//! **A server that talks forever** is a protocol problem and is tested below:
//! [`Endless`] never stops producing legal untagged responses and never sends a
//! tag, and the client is required to give up. Nothing in the IMAP grammar
//! distinguishes that from a busy mailbox, so a *count* is the only defence and
//! `Limits::max_untagged` is it.
//!
//! **A server that says nothing** blocks in `read(2)`, and no parser can fix
//! that — it is a socket timeout, and it belongs to the transport slice with
//! the rest of the connection lifecycle. In-process a silent reader returns
//! EOF, so the test below asserts the honest thing (`Eof`) rather than
//! pretending to have tested a timeout that does not exist yet.
//!
//! ⚠ `packaging/perturb-imap.sh` scores a TIMEOUT as red, because a
//! non-terminating parser cannot fail an assertion — that is how `lm-mime`'s
//! infinite loop was caught, and it is the only way this class of bug shows up.

use lm_imap::{Client, Command, Error, Limits, Reader, Response, Untagged};
use std::cell::RefCell;
use std::io::{Cursor, Read, Write};
use std::rc::Rc;

/// A write sink whose contents stay readable after the client has taken it.
///
/// `Client` owns its writer, so proving what was *not* sent needs a handle the
/// test keeps. That matters for exactly one property here and it is an
/// important one: a refused synchronising literal must not put the payload on
/// the wire.
#[derive(Clone, Default)]
struct Sink(Rc<RefCell<Vec<u8>>>);

impl Sink {
    fn contents(&self) -> Vec<u8> {
        self.0.borrow().clone()
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A server whose response stream is fixed in advance.
fn canned(bytes: &str) -> Client<Cursor<Vec<u8>>, Vec<u8>> {
    Client::new(Cursor::new(bytes.as_bytes().to_vec()), Vec::new())
}

fn read_only(bytes: &[u8]) -> Reader<Cursor<Vec<u8>>> {
    Reader::new(Cursor::new(bytes.to_vec()))
}

// ---------------------------------------------------------------------------
// Oversized and malformed literals
// ---------------------------------------------------------------------------

#[test]
fn an_oversized_literal_is_refused_on_the_declared_length() {
    // ⚠ Before a single payload byte is read and before anything is allocated.
    // The declaration is four gigabytes; the stream that follows is nine bytes.
    // If this test is slow or memory-hungry, the check moved to the wrong side
    // of the read.
    let mut r = read_only(b"* 1 FETCH (BODY[] {4294967296}\r\nnot really\r\n");
    match r.read_line() {
        Err(Error::LiteralTooLong { declared, limit }) => {
            // ⚠ The DECLARED length, not the running total. These were one
            // error variant until this assertion caught them being conflated.
            assert_eq!(declared, 4_294_967_296);
            assert_eq!(limit, Limits::default().max_literal);
        }
        other => panic!("expected LiteralTooLong, got {other:?}"),
    }
}

#[test]
fn a_literal_length_that_overflows_u64_is_refused_not_wrapped() {
    // `{99999999999999999999999}` must not become a small number. A wrapping
    // parse is the classic route from "absurd declaration" to "short read
    // accepted as complete".
    let mut r = read_only(b"* 1 FETCH (BODY[] {99999999999999999999999}\r\nx\r\n");
    assert!(matches!(r.read_line(), Err(Error::BadLiteral)));
}

#[test]
fn a_truncated_literal_is_an_error_not_a_short_read() {
    // Declares 100 bytes, sends 10, closes. Returning the 10 as if they were
    // the section would hand a truncated message body to the store as a
    // complete one.
    let mut r = read_only(b"* 1 FETCH (BODY[] {100}\r\nshort\r\n");
    assert!(matches!(r.read_line(), Err(Error::Eof)));
}

#[test]
fn many_small_literals_on_one_line_hit_the_response_bound() {
    // ⚠ Each literal is individually legal. `max_literal` bounds one piece and
    // cannot see the sum; without `max_response` a peer grows one logical line
    // without limit, which is a memory-exhaustion primitive built entirely out
    // of valid IMAP.
    let limits = Limits {
        max_response: 512,
        ..Default::default()
    };
    let mut line = String::from("* 1 FETCH (");
    for _ in 0..50 {
        line.push_str("X {32}\r\n");
        line.push_str(&"a".repeat(32));
        line.push(' ');
    }
    line.push_str(")\r\n");
    let mut r = Reader::with_limits(Cursor::new(line.into_bytes()), limits);
    // ⚠ `ResponseTooLong`, NOT `LiteralTooLong`: every individual literal here
    // is 32 bytes and perfectly legal. The complaint is about the sum, and the
    // two are separate variants so that this distinction survives into the log.
    match r.read_line() {
        Err(Error::ResponseTooLong { total, limit }) => {
            assert_eq!(limit, 512);
            assert!(total > 512, "total {total} should have exceeded the bound");
        }
        other => panic!("expected ResponseTooLong, got {other:?}"),
    }
}

#[test]
fn a_zero_length_literal_is_valid_and_empty() {
    let mut r = read_only(b"* 1 FETCH (BODY[TEXT] {0}\r\n)\r\n");
    let line = r.read_line().expect("a {0} literal is legal");
    let resp = lm_imap::parse_response(&line, Limits::default()).expect("parses");
    let Response::Untagged(Untagged::Fetch(f)) = resp else {
        panic!("expected a FETCH")
    };
    match &f.items[0] {
        lm_imap::FetchItem::Body { data, .. } => {
            assert_eq!(data.as_deref(), Some(&b""[..]), "empty is not absent")
        }
        other => panic!("expected a BODY item, got {other:?}"),
    }
}

#[test]
fn literal_payload_is_never_re_lexed() {
    // ⚠ The single most important property in this file. A message body is
    // attacker-chosen and will contain `)`, `"` and CRLF. If those are lexed
    // as structure, the sender chooses where the response ends — and therefore
    // what the next response appears to be.
    let payload = "\") evil (\r\n* 9 EXPUNGE\r\n";
    let stream = format!(
        "* 1 FETCH (UID 7 BODY[TEXT] {{{}}}\r\n{}) \r\na0001 OK done\r\n",
        payload.len(),
        payload
    );
    let mut r = Reader::new(Cursor::new(stream.into_bytes()));
    let line = r.read_line().expect("reads");
    let resp = lm_imap::parse_response(&line, Limits::default()).expect("parses");
    let Response::Untagged(Untagged::Fetch(f)) = resp else {
        panic!("expected a FETCH, got {resp:?}")
    };
    assert_eq!(f.uid(), Some(7));
    let body = f
        .items
        .iter()
        .find_map(|i| match i {
            lm_imap::FetchItem::Body { data, .. } => data.as_deref(),
            _ => None,
        })
        .expect("body");
    assert_eq!(
        body,
        payload.as_bytes(),
        "the payload must arrive byte for byte, structure characters and all"
    );
    // And the smuggled EXPUNGE must NOT have become a response of its own.
    let next = r.read_line().expect("second line");
    let resp2 = lm_imap::parse_response(&next, Limits::default()).expect("parses");
    assert!(
        matches!(resp2, Response::Tagged { .. }),
        "the next response should be the tagged completion, not the smuggled \
         EXPUNGE: {resp2:?}"
    );
}

// ---------------------------------------------------------------------------
// Line and structure bounds
// ---------------------------------------------------------------------------

#[test]
fn a_line_that_never_terminates_is_bounded() {
    // 200 KiB with no CRLF anywhere.
    let limits = Limits {
        max_line: 4096,
        ..Default::default()
    };
    let junk = vec![b'x'; 200 * 1024];
    let mut r = Reader::with_limits(Cursor::new(junk), limits);
    assert!(matches!(
        r.read_line(),
        Err(Error::LineTooLong { limit: 4096 })
    ));
}

/// A source that produces line bytes forever and never a terminator.
struct EndlessLine;

impl Read for EndlessLine {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        out.fill(b'x');
        Ok(out.len())
    }
}

#[test]
fn an_unterminated_line_from_an_endless_source_is_bounded() {
    // ⚠ THIS TEST CAN ONLY FAIL BY HANGING, and that is why it exists. The
    // finite-Cursor version above proves the bound produces the right error;
    // it cannot prove the bound is what STOPS the loop, because a Cursor
    // reaches EOF on its own and rescues a reader with no bound at all.
    //
    // `perturb-imap.sh` P4 removes the pre-fill check and requires this row to
    // time out. An assertion cannot catch a reader that never returns —
    // lm-mime's infinite loop was found the same way.
    let limits = Limits {
        max_line: 8192,
        ..Default::default()
    };
    let mut r = Reader::with_limits(EndlessLine, limits);
    assert!(matches!(
        r.read_line(),
        Err(Error::LineTooLong { limit: 8192 })
    ));
}

#[test]
fn nesting_is_bounded() {
    let limits = Limits {
        max_depth: 16,
        ..Default::default()
    };
    // ⚠ Nested inside BODYSTRUCTURE rather than bare after FETCH. The first
    // draft put the parens straight after `FETCH`, where the grammar rejects
    // them as a missing item name — so it went red for the wrong reason and
    // proved nothing about the depth bound.
    let deep = format!(
        "* 1 FETCH (BODYSTRUCTURE {}{})\r\n",
        "(".repeat(64),
        ")".repeat(64)
    );
    let mut r = Reader::with_limits(Cursor::new(deep.into_bytes()), limits);
    let line = r.read_line().expect("the line itself is fine");
    assert!(matches!(
        lm_imap::parse_response(&line, limits),
        Err(Error::TooDeep { limit: 16 })
    ));
}

#[test]
fn a_token_flood_is_bounded() {
    let limits = Limits {
        max_tokens: 64,
        ..Default::default()
    };
    let many = format!("* 1 FETCH ({})\r\n", "X 1 ".repeat(500));
    let mut r = Reader::with_limits(Cursor::new(many.into_bytes()), limits);
    let line = r.read_line().expect("line reads");
    assert!(matches!(
        lm_imap::parse_response(&line, limits),
        Err(Error::TooManyTokens { limit: 64 })
    ));
}

#[test]
fn structural_nonsense_is_an_error_not_a_panic() {
    for junk in [
        "* 1 FETCH (UID 1\r\n",              // unclosed list
        "* 1 FETCH )\r\n",                   // unbalanced close
        "* 1 FETCH (UID \"unterminated\r\n", // unterminated quoted string
        "* 1 FETCH\r\n",                     // no data list at all
        "* \r\n",                            // untagged with no content
        "\r\n",                              // empty
        "* 1 FETCH (UID notanumber)\r\n",    // wrong type
        "* STATUS\r\n",                      // STATUS with nothing
        "* LIST\r\n",                        // LIST with nothing
        "zzz\r\n",                           // a tag with no status word
    ] {
        let mut r = read_only(junk.as_bytes());
        let result = r
            .read_line()
            .and_then(|l| lm_imap::parse_response(&l, Limits::default()));
        // Either outcome is acceptable; a panic is not, and that is what this
        // test exists to catch.
        let _ = result;
    }
}

// ---------------------------------------------------------------------------
// The command loop
// ---------------------------------------------------------------------------

/// A server that produces legal untagged responses forever and never a tag.
struct Endless {
    buf: Vec<u8>,
    pos: usize,
    n: u64,
}

impl Endless {
    fn new() -> Self {
        Endless {
            buf: Vec::new(),
            pos: 0,
            n: 0,
        }
    }
}

impl Read for Endless {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.buf.len() {
            self.n += 1;
            self.buf = format!("* {} EXISTS\r\n", self.n).into_bytes();
            self.pos = 0;
        }
        let n = (self.buf.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[test]
fn a_server_that_never_sends_a_tag_is_given_up_on() {
    // ⚠ If this test ever hangs rather than failing, the bound is gone. There
    // is no assertion that can catch that — only a timeout, which is why
    // perturb-imap.sh scores one as red.
    let limits = Limits {
        max_untagged: 100,
        ..Default::default()
    };
    let mut client = Client::with_limits(Endless::new(), Vec::new(), limits);
    match client.execute(Command::new("NOOP")) {
        Err(Error::TooManyUntagged { limit }) => assert_eq!(limit, 100),
        other => panic!("expected TooManyUntagged, got {other:?}"),
    }
}

#[test]
fn a_server_that_says_nothing_is_reported_as_eof_not_awaited() {
    // See the module header: a genuinely silent socket blocks, and that is a
    // transport timeout rather than anything this slice can decide. In-process
    // the honest outcome is EOF and this test asserts exactly that, rather than
    // claiming to have tested a timeout.
    let mut client = canned("");
    assert!(matches!(
        client.execute(Command::new("NOOP")),
        Err(Error::Eof)
    ));
}

#[test]
fn a_tag_we_never_sent_ends_the_connection() {
    // ⚠ Not defensive tidiness. A server answering someone else's tag has
    // desynchronised the stream; a client that keeps reading will attribute the
    // NEXT command's responses to this one, which is how local state silently
    // stops matching the mailbox.
    let mut client = canned("* 1 EXISTS\r\nb0002 OK not your tag\r\n");
    match client.execute(Command::new("NOOP")) {
        Err(Error::UnexpectedTag { got, want }) => {
            assert_eq!(got, "b0002");
            assert_eq!(want, "a0001");
        }
        other => panic!("expected UnexpectedTag, got {other:?}"),
    }
}

#[test]
fn bad_mid_sequence_completes_the_command_as_bad() {
    let mut client =
        canned("* 1 EXISTS\r\na0001 BAD Error in IMAP command received by server.\r\n");
    let done = client
        .execute(Command::new("SELECT \"INBOX\""))
        .expect("completes");
    assert_eq!(done.status, lm_imap::Status::Bad);
    assert_eq!(
        done.untagged.len(),
        1,
        "untagged responses are still delivered"
    );
    match done.into_ok() {
        Err(Error::Bad { tag, text, .. }) => {
            assert_eq!(tag, "a0001");
            assert!(text.contains("Error in IMAP"));
        }
        other => panic!("expected Bad, got {other:?}"),
    }
}

#[test]
fn an_unsolicited_continuation_is_refused() {
    // ⚠ The client that treats `+` as "keep reading" is the client that waits
    // forever for a tag the server has no intention of sending.
    let mut client = canned("+ go ahead\r\na0001 OK never reached\r\n");
    assert!(matches!(
        client.execute(Command::new("NOOP")),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn bye_mid_command_is_reported_as_bye_not_as_a_bare_disconnect() {
    // The diagnostic difference matters: `Eof` reads as a network fault and
    // sends 04 §2.5's reconnect logic down the wrong path, when the server in
    // fact said why it was going.
    let mut client = canned("* BYE Server shutting down\r\n");
    match client.execute(Command::new("NOOP")) {
        Err(Error::Bye { text, .. }) => assert!(text.contains("shutting down")),
        other => panic!("expected Bye, got {other:?}"),
    }
}

#[test]
fn unsolicited_untagged_responses_arrive_intact_at_arbitrary_points() {
    // 12 §3.1's "at arbitrary points". These are legal and 04 §2.3 depends on
    // them being kept: they may report another client's expunge, and dropping
    // one is how the local mailbox silently diverges.
    let mut client = canned(
        "* 5 EXISTS\r\n\
         * 3 EXPUNGE\r\n\
         * 1 FETCH (FLAGS (\\Seen))\r\n\
         * OK [UIDVALIDITY 99] mid-command\r\n\
         * CAPABILITY IMAP4rev1 IDLE\r\n\
         a0001 OK NOOP completed\r\n",
    );
    let done = client.execute(Command::new("NOOP")).expect("completes");
    assert_eq!(
        done.untagged.len(),
        5,
        "every untagged response must survive"
    );
    assert!(matches!(done.untagged[0], Untagged::Exists(5)));
    assert!(matches!(done.untagged[1], Untagged::Expunge(3)));
    assert!(matches!(done.untagged[2], Untagged::Fetch(_)));
}

#[test]
fn an_unknown_untagged_response_is_kept_not_refused() {
    // ⚠ 04 §2.2 lists extensions this slice does not implement. A server
    // sending `* NOTIFY ...` or `* XCONVERSATION ...` must not become "the
    // connection dropped".
    let mut client = canned(
        "* XCONVERSATION (id 4) something entirely unknown\r\n\
         a0001 OK done\r\n",
    );
    let done = client.execute(Command::new("NOOP")).expect("completes");
    match &done.untagged[0] {
        Untagged::Other { name, rest } => {
            assert_eq!(name, "XCONVERSATION");
            assert!(
                rest.contains("entirely unknown"),
                "the payload is preserved"
            );
        }
        other => panic!("expected Other, got {other:?}"),
    }
}

#[test]
fn a_uidvalidity_change_mid_session_reaches_the_caller() {
    // 12 §3.1's fifth case. 04 §2.3 step 2 makes this the signal to drop local
    // UIDs and resync — so the one unacceptable outcome is that the client
    // notices no difference. Two SELECTs, two values, both delivered.
    use lm_imap::ResponseCode;
    let mut client = canned(
        "* OK [UIDVALIDITY 1000] UIDs valid\r\n\
         a0001 OK [READ-WRITE] Select completed\r\n\
         * OK [UIDVALIDITY 2000] UIDs valid\r\n\
         a0002 OK [READ-WRITE] Select completed\r\n",
    );
    let mut seen = Vec::new();
    for _ in 0..2 {
        let done = client
            .execute(Command::new("SELECT \"INBOX\""))
            .expect("completes");
        for u in &done.untagged {
            if let Untagged::Status {
                code: Some(ResponseCode::UidValidity(v)),
                ..
            } = u
            {
                seen.push(*v);
            }
        }
    }
    assert_eq!(seen, vec![1000, 2000], "both values must reach the caller");
}

#[test]
fn a_synchronising_literal_refused_before_the_payload_does_not_send_it() {
    // ⚠ This is why `Command::with_literal` synchronises even against a server
    // advertising LITERAL+. The server says NO to the command line; the payload
    // must never go out.
    let payload = vec![b'M'; 4096];
    let sink = Sink::default();
    let mut client = Client::new(
        Cursor::new(b"a0001 NO [OVERQUOTA] Quota exceeded\r\n".to_vec()),
        sink.clone(),
    );
    let err = client
        .execute(Command::with_literal("APPEND \"INBOX\" ", payload.clone()))
        .expect_err("must fail");
    assert!(matches!(err, Error::No { .. }), "got {err:?}");
    let written = sink.contents();
    let text = String::from_utf8_lossy(&written).into_owned();
    assert!(text.contains("APPEND \"INBOX\" {4096}"), "wrote: {text:?}");
    assert!(
        !written.windows(8).any(|w| w == b"MMMMMMMM"),
        "the payload was sent despite the refusal: {} bytes written",
        written.len()
    );
}

// ---------------------------------------------------------------------------
// Nothing panics, on anything
// ---------------------------------------------------------------------------

/// A deterministic byte source. No `rand` dependency, and a fixed seed so a
/// failure is reproducible from the test name alone.
fn lcg(seed: &mut u64) -> u8 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*seed >> 33) as u8
}

#[test]
fn no_random_byte_stream_panics_or_loops() {
    // ⚠ Not a fuzzer and not claimed to be one — 4,000 short streams from a
    // fixed seed. What it is good for is the shape of bug that takes an
    // unbounded path on input nobody would write by hand, which is exactly the
    // class `lm-mime` shipped.
    let mut seed: u64 = 0x5EED_0114_A9E5_1337;
    for case in 0..4000u32 {
        let len = 1 + (lcg(&mut seed) as usize % 240);
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            let b = lcg(&mut seed);
            // Bias towards structural characters; uniform noise almost never
            // produces a parse worth exercising.
            bytes.push(match b % 12 {
                0 => b'(',
                1 => b')',
                2 => b'"',
                3 => b'{',
                4 => b'}',
                5 => b'*',
                6 => b' ',
                7 => b'\r',
                8 => b'\n',
                9 => b'\\',
                _ => b,
            });
        }
        let mut r = Reader::new(Cursor::new(bytes.clone()));
        // Bounded: a stream of 240 bytes cannot yield more than 240 responses.
        for _ in 0..256 {
            match r.read_line() {
                Ok(line) => {
                    if line.is_empty() {
                        break;
                    }
                    let _ = lm_imap::parse_response(&line, Limits::default());
                }
                Err(_) => break,
            }
        }
        let _ = case;
    }
}
