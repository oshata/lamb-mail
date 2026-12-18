//! The command/response loop.
//!
//! This is where "the server said something" becomes "my command finished",
//! and it is the layer an adversarial server attacks: by answering a tag that
//! was never sent, by never answering at all, by talking forever without ever
//! completing, or by saying `BYE` in the middle.
//!
//! ⚠ Every one of those has to end in an error rather than a hang, and only
//! one of them can be detected syntactically. Unsolicited untagged responses
//! are legal at nearly any point — 04 §2.5's IDLE depends on it — so nothing
//! in the grammar separates a busy mailbox from a peer stringing us along.
//! [`Limits::max_untagged`] is the whole defence, and it is why that bound is a
//! protocol rule rather than a tuning knob.

use crate::reader::{Limits, Reader};
use crate::response::{Response, ResponseCode, Status, Untagged};
use crate::{parse_response, Error, Result};
use std::io::{Read, Write};

/// A command tag. Opaque on purpose: nothing outside this module should be
/// able to construct one that does not match a command actually sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag(String);

impl Tag {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Tag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A command, ready to send.
#[derive(Debug, Clone)]
pub struct Command {
    text: String,
    literal: Option<Vec<u8>>,
}

impl Command {
    pub fn new(text: impl Into<String>) -> Self {
        Command {
            text: text.into(),
            literal: None,
        }
    }

    /// A command ending in a synchronising literal, e.g. `APPEND "INBOX" {n}`.
    ///
    /// ⚠ Synchronising deliberately, even against a server advertising
    /// `LITERAL+`. The non-synchronising form saves one round trip and gives
    /// up the server's only chance to refuse before we have sent the payload —
    /// which for an APPEND of a large message is the difference between a
    /// rejection and a wasted upload.
    pub fn with_literal(text: impl Into<String>, payload: Vec<u8>) -> Self {
        Command {
            text: text.into(),
            literal: Some(payload),
        }
    }
}

/// What a command produced.
#[derive(Debug, Clone)]
pub struct Completed {
    pub tag: Tag,
    pub status: Status,
    pub code: Option<ResponseCode>,
    pub text: String,
    /// Everything untagged that arrived while this command was outstanding,
    /// in order.
    ///
    /// ⚠ Not necessarily caused by this command. A server may report another
    /// client's `EXPUNGE` here, and 04 §2.3 depends on those being kept rather
    /// than filtered — dropping them is how local state silently diverges from
    /// the mailbox.
    pub untagged: Vec<Untagged>,
}

impl Completed {
    /// The completion, if the server said `OK`.
    pub fn into_ok(self) -> Result<Completed> {
        match self.status {
            Status::Ok => Ok(self),
            Status::No => Err(Error::No {
                tag: self.tag.0,
                text: self.text,
                code: self.code,
            }),
            _ => Err(Error::Bad {
                tag: self.tag.0,
                text: self.text,
                code: self.code,
            }),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.status == Status::Ok
    }
}

/// An IMAP client over any byte seam.
///
/// `R` and `W` are separate so a duplex socket can be split, and so tests can
/// hand it a script on one side and a sink on the other.
pub struct Client<R, W> {
    reader: Reader<R>,
    writer: W,
    limits: Limits,
    counter: u64,
    /// Set when the server says `BYE`, so that the EOF which usually follows
    /// is reported as the goodbye it was rather than as a bare disconnect.
    /// ⚠ The BYE's text AND its `[BRACKETED]` code. It was the text alone
    /// until 2026-08-29, which threw away the only machine-readable part of a
    /// farewell — see the note on `Error::No`.
    farewell: Option<(String, Option<ResponseCode>)>,
}

/// How a SASL exchange answers a server challenge.
///
/// ⚠ A named type because clippy asks for one, and the name earns its place:
/// `&mut dyn FnMut(&str) -> Vec<u8>` at three call sites says nothing about
/// which direction the bytes travel. The argument is the challenge as the
/// server sent it; the return value is the line to send back, ALREADY encoded.
pub type SaslAnswer<'a> = &'a mut dyn FnMut(&str) -> Vec<u8>;

impl<R: Read, W: Write> Client<R, W> {
    pub fn new(read: R, write: W) -> Self {
        Self::with_limits(read, write, Limits::default())
    }

    pub fn with_limits(read: R, write: W, limits: Limits) -> Self {
        Client {
            reader: Reader::with_limits(read, limits),
            writer: write,
            limits,
            counter: 0,
            farewell: None,
        }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    fn next_tag(&mut self) -> Tag {
        self.counter += 1;
        Tag(format!("a{:04}", self.counter))
    }

    /// Read one response, mapping EOF-after-BYE to [`Error::Bye`].
    fn read_one(&mut self) -> Result<Response> {
        let line = match self.reader.read_line() {
            Ok(l) => l,
            Err(Error::Eof) => {
                return Err(match self.farewell.take() {
                    Some((text, code)) => Error::Bye { text, code },
                    None => Error::Eof,
                })
            }
            Err(e) => return Err(e),
        };
        let resp = parse_response(&line, self.limits)?;
        if let Response::Untagged(Untagged::Status {
            status: Status::Bye,
            text,
            code,
            ..
        }) = &resp
        {
            self.farewell = Some((text.clone(), code.clone()));
        }
        Ok(resp)
    }

    /// The server's opening line. Must be read before anything is sent.
    pub fn greeting(&mut self) -> Result<Response> {
        self.read_one()
    }

    /// Send a command and read to its completion.
    pub fn execute(&mut self, cmd: Command) -> Result<Completed> {
        let tag = self.next_tag();
        match &cmd.literal {
            None => {
                write!(self.writer, "{} {}\r\n", tag, cmd.text)?;
                self.writer.flush()?;
            }
            Some(payload) => {
                write!(self.writer, "{} {}{{{}}}\r\n", tag, cmd.text, payload.len())?;
                self.writer.flush()?;
                self.await_continuation()?;
                self.writer.write_all(payload)?;
                self.writer.write_all(b"\r\n")?;
                self.writer.flush()?;
            }
        }
        self.collect(&tag)
    }

    /// `AUTHENTICATE` — the one command whose CONTINUATIONS are part of the
    /// protocol rather than a fault.
    ///
    /// ⚠⚠ `Self::collect` treats an unsolicited `+` as `Malformed`, and that
    /// is right for every other command: a client that reads on after one hangs
    /// waiting for a tag the server will never send. A SASL exchange is the
    /// exception, so it gets its own method rather than a flag that would
    /// weaken the rule everywhere.
    ///
    /// `answer` is called with the DECODED-length-unchecked base64 text of each
    /// challenge and returns the line to send back, already encoded. It is
    /// called for every challenge, including the ones a failing mechanism
    /// sends.
    ///
    /// ⚠⚠ **A FAILING SASL EXCHANGE STILL HAS TO BE FINISHED.** XOAUTH2 reports
    /// an invalid token by sending a `+` carrying a base64 JSON error and then
    /// waiting for the client to send one more line before it will emit the
    /// tagged `NO`. A client that gives up at the challenge leaves the
    /// connection desynchronised — the next command reads the `NO` belonging to
    /// this one, and every response after that is attributed to the wrong
    /// command. See `Session::authenticate_xoauth2`, which answers with an
    /// empty line for exactly this reason.
    ///
    /// ⚠ Bounded by `max_untagged` challenges for the same reason
    /// `Self::await_continuation` is bounded: a server that answers every
    /// line with another `+` would otherwise loop forever.
    pub fn authenticate(
        &mut self,
        mechanism: &str,
        initial: Option<&[u8]>,
        answer: SaslAnswer<'_>,
    ) -> Result<Completed> {
        let tag = self.next_tag();
        match initial {
            // SASL-IR (RFC 4959): the initial response rides on the command and
            // saves a round trip.
            Some(ir) => {
                self.writer.write_all(tag.to_string().as_bytes())?;
                write!(self.writer, " AUTHENTICATE {mechanism} ")?;
                self.writer.write_all(ir)?;
                self.writer.write_all(b"\r\n")?;
            }
            None => write!(self.writer, "{tag} AUTHENTICATE {mechanism}\r\n")?,
        }
        self.writer.flush()?;

        // ⚠⚠ THE TAIL IS `collect`'S, NOT A SECOND COPY OF IT. The first version
        // of this method inlined the tag check and the `Completed`
        // construction, and `perturb-imap` P17 immediately went STILL GREEN —
        // its mutation is a first-occurrence substitution and the duplicate
        // appeared EARLIER in the file, so the row silently moved onto the copy
        // its test does not exercise. A rule enforced in two places is proved
        // by neither; the harness said so before a human did.
        self.collect_with(&tag, Some(answer))
    }

    /// Read until the server invites the literal.
    ///
    /// ⚠ Bounded by `max_untagged` for the same reason as [`Self::collect`]: a
    /// server that answers a synchronising literal with an endless stream of
    /// untagged responses and never a `+` would otherwise wedge us here with a
    /// payload we have not sent and cannot abandon.
    fn await_continuation(&mut self) -> Result<()> {
        let mut seen = 0usize;
        loop {
            match self.read_one()? {
                Response::Continuation { .. } => return Ok(()),
                Response::Tagged {
                    tag,
                    status,
                    text,
                    code,
                } => {
                    // The server refused before the payload. That is the point
                    // of a synchronising literal.
                    return Err(match status {
                        Status::No => Error::No { tag, text, code },
                        _ => Error::Bad { tag, text, code },
                    });
                }
                Response::Untagged(_) => {
                    seen += 1;
                    if seen > self.limits.max_untagged {
                        return Err(Error::TooManyUntagged {
                            limit: self.limits.max_untagged,
                        });
                    }
                }
            }
        }
    }

    /// Read responses until the one carrying `tag`.
    fn collect(&mut self, tag: &Tag) -> Result<Completed> {
        self.collect_with(tag, None)
    }

    /// The same, optionally answering continuations — see [`Self::authenticate`].
    ///
    /// ⚠ `challenges` is bounded separately from `untagged` rather than sharing
    /// the counter: a server alternating `+` and untagged responses would
    /// otherwise take twice as long to hit either bound, and the two are
    /// different attacks.
    fn collect_with(&mut self, tag: &Tag, mut answer: Option<SaslAnswer<'_>>) -> Result<Completed> {
        let mut untagged = Vec::new();
        let mut challenges = 0usize;
        loop {
            match self.read_one()? {
                Response::Untagged(u) => {
                    if untagged.len() >= self.limits.max_untagged {
                        return Err(Error::TooManyUntagged {
                            limit: self.limits.max_untagged,
                        });
                    }
                    untagged.push(u);
                }
                // ⚠ A continuation with no literal outstanding is a protocol
                // error, and it is one an adversarial server sends: the client
                // that treats it as "keep reading" is the client that hangs
                // waiting for a tag the server will never send.
                // ⚠⚠ Unless a SASL exchange is in progress, which is the ONE
                // command where a `+` is the protocol working. That is why the
                // handler is passed in rather than being a mode flag on the
                // client: there is no way to be in this state by accident.
                Response::Continuation { text } => match answer.as_mut() {
                    None => return Err(Error::Malformed("unsolicited continuation request")),
                    Some(f) => {
                        challenges += 1;
                        if challenges > self.limits.max_untagged {
                            return Err(Error::TooManyUntagged {
                                limit: self.limits.max_untagged,
                            });
                        }
                        let reply = f(&text);
                        self.writer.write_all(&reply)?;
                        self.writer.write_all(b"\r\n")?;
                        self.writer.flush()?;
                    }
                },
                Response::Tagged {
                    tag: got,
                    status,
                    code,
                    text,
                } => {
                    // ⚠ Required, not defensive. A server answering a tag we
                    // never sent has desynchronised the stream, and continuing
                    // to read would attribute the NEXT command's responses to
                    // this one. There is no recovery that keeps the connection.
                    if got != tag.0 {
                        return Err(Error::UnexpectedTag {
                            got,
                            want: tag.0.clone(),
                        });
                    }
                    return Ok(Completed {
                        tag: tag.clone(),
                        status,
                        code,
                        text,
                        untagged,
                    });
                }
            }
        }
    }

    /// `NOOP` — RFC 3501 §6.1.2.
    ///
    /// ⚠⚠ THIS EXISTS FOR 04 §2.1'S CONNECTION POOL, AND WITHOUT IT A POOL IS A
    /// DOWNGRADE. A pooled connection may have been dropped by the server, a
    /// NAT, or a laptop's sleep since it was last used, and nothing about a
    /// dead socket is visible until something is written to it. `lm-imap`'s
    /// rule 3 is that every protocol error is FATAL TO THE CONNECTION — there
    /// is no partial recovery — so reusing a silently-dead connection does not
    /// cost a retry, it costs the whole pass. Opening a fresh connection every
    /// time always works; a pool that cannot tell live from dead is strictly
    /// worse than the thing it replaces.
    ///
    /// ⚠ It is also the cheapest liveness check there is: one round trip, no
    /// state change, and any untagged responses the server has been saving up
    /// arrive with it — which is exactly what a caller returning to a pooled
    /// connection wants to know.
    pub fn noop(&mut self) -> Result<Completed> {
        self.execute(Command::new("NOOP"))
    }

    /// Begin `IDLE` (04 §2.5). Returns once the server has said `+`.
    ///
    /// ⚠ The lifecycle around this — re-issuing every 29 minutes, `DONE` on a
    /// change, rebuilding on resume from sleep — is 04 §2.5 and belongs with
    /// the transport slice, because every one of its triggers is a timer, a
    /// socket error or a `logind` signal. What is here is the protocol half.
    pub fn idle_start(&mut self) -> Result<Tag> {
        let tag = self.next_tag();
        write!(self.writer, "{tag} IDLE\r\n")?;
        self.writer.flush()?;
        self.await_continuation()?;
        Ok(tag)
    }

    /// End an `IDLE` begun by [`Self::idle_start`].
    pub fn idle_done(&mut self, tag: Tag) -> Result<Completed> {
        self.writer.write_all(b"DONE\r\n")?;
        self.writer.flush()?;
        self.collect(&tag)
    }

    /// Read one unsolicited response during `IDLE`.
    pub fn idle_next(&mut self) -> Result<Untagged> {
        match self.read_one()? {
            Response::Untagged(u) => Ok(u),
            Response::Continuation { .. } => Err(Error::Malformed("continuation during IDLE")),
            Response::Tagged {
                tag,
                status,
                text,
                code,
            } => Err(match status {
                Status::Ok => Error::Malformed("tagged completion before DONE"),
                Status::No => Error::No { tag, text, code },
                _ => Error::Bad { tag, text, code },
            }),
        }
    }

    /// The underlying reader, for tests that assert where the stream was left.
    pub fn reader(&self) -> &Reader<R> {
        &self.reader
    }
}
