//! IMAP — [04 §2](../../../docs/04-mail-engine.md#2-imap-client).
//!
//! Reading a response stream, turning it into typed responses, driving commands
//! over a byte seam — and, since session 10, the TLS transport ([`connect`])
//! and 04 §2.3's sync algorithm ([`Session`]) and §2.5's IDLE lifecycle
//! ([`idle_wait`]) on top of it. See *What is deliberately not here* at the
//! bottom of this file for what genuinely is not.
//!
//! ⚠⚠ **This header read "There is no socket, no TLS, no runtime and no
//! account here" until 2026-08-20, by which point three of the four were
//! false.** `tls::connect` opens a `TcpStream` and wraps it in rustls. Rule 4
//! below is still exactly right and is why the seam survived the transport
//! landing underneath it — but the *inventory* rotted, and a header is the
//! comment a reader trusts most and verifies least.
//!
//! # The four rules that shape everything
//!
//! **1. No `unsafe`.** Every byte this crate reads was chosen by whoever is on
//! the other end of the connection. 10 §1 puts a mail server in the same threat
//! tier as a sender: reachable by an attacker who does not need an account
//! here. `#![forbid(unsafe_code)]` cannot be overridden by an inner `allow`.
//!
//! **2. Every loop must be able to stop.** `lm-mime` shipped an infinite loop
//! on attacker-chosen input and no assertion could have caught it — the test
//! binary hung instead. A protocol reader is worse: it loops on input the peer
//! controls *and* on input it has not received yet, so "wait for more" is
//! indistinguishable from "make no progress". Every bound in [`Limits`] exists
//! to make a non-terminating peer terminate us instead.
//!
//! **3. A limit is an ERROR here, not a partial result.** This is the opposite
//! of `lm_mime`'s rule 2 and the difference is worth stating, because copying
//! the wrong one across a crate boundary is exactly how a rule gets lost. A
//! truncated *message* is still worth showing to the user; a truncated
//! *protocol stream* leaves the connection at an unknown offset, and the next
//! thing parsed from it is whatever the attacker arranged. There is nothing to
//! salvage: the connection is the unit that fails.
//!
//! **4. The transport is a seam, not a dependency.** Everything here works over
//! [`std::io::Read`] + [`std::io::Write`]. That is what lets the whole protocol
//! be tested against a recorded Dovecot and an adversarial in-process server
//! with no network at all — and it is why choosing a TLS stack and an async
//! runtime is a separate decision from getting the parser right.
//!
//! # What talks to what
//!
//! ```text
//!   bytes ──▶ Reader ──▶ Line ──▶ parse ──▶ Response ──▶ Client
//!             literal-  tokens   typed     tagged/       command
//!             aware              forms     untagged      state
//! ```
//!
//! [`Reader`] is the only part that touches the byte stream, and it is the only
//! part that can block. Everything above it is a pure function of bytes it has
//! already read, which is why the parser can be fuzzed and replayed without a
//! server.

#![forbid(unsafe_code)]

mod bodystructure;
mod client;
mod idle;
mod mutf7;
mod parse;
mod reader;
mod response;
mod sync;
mod transcript;

pub use bodystructure::{
    parse as parse_bodystructure, plan as plan_fetch, BodyPart, FetchLimits, FetchPlan, SkipReason,
    Skipped,
};
pub use client::{Client, Command, Completed, Tag};
pub use idle::{is_mailbox_change, wait as idle_wait, Waiting, Woke, RFC2177_LIMIT};
pub use mutf7::{decode_name, Mutf7Error};
pub use parse::parse_response;
pub use reader::{Limits, Reader};
pub use reader::{Line, Piece};
pub use response::{
    Address, Capabilities, Capability, Envelope, Fetch, FetchItem, ListItem, MailboxStatus,
    Response, ResponseCode, SExp, Section, Status, Untagged,
};
pub use sync::{
    DeletionCheck, FetchedBody, FlagSource, FlagUpdate, MailboxState, MessageSummary, Reconcile,
    SelectResult, Session, SyncPass, UidSet, VanishedSource, ENVELOPE_CHUNK,
};
// ⚠ Slice 2b's write surface. `AppendUid`/`CopyUid` are `Option`al at every
// sender that can produce one, because UIDPLUS is optional — see `CopyUid`.
pub use sync::{AppendUid, CopyUid, StoreMode};
// ⚠ `encode` beside `decode_name`, deliberately: the two directions have to
// agree about UTF8=ACCEPT, and a caller that can reach only one of them will
// eventually hand-roll the other.
pub use mutf7::encode;
pub use sync::starttls_connect;
// ⚠⚠ RE-EXPORTED FROM `lm-tls`, WHICH THIS MODULE USED TO BE. The transport
// moved out on 2026-09-03 so `lm-smtp` could share it without depending on the
// IMAP crate. These names are kept here deliberately: `lm-sync`, `lm-app` and
// three examples all say `lm_imap::client_config` and `lm_imap::connect`, and
// moving ~15 call sites would have bought nothing — in a tree with no compiler
// on the host, churn is risk.
pub use lm_tls::{
    client_config, connect, connect_plaintext, negotiated, upgrade, ConnectError, TlsDuplex,
    TlsStream, DEFAULT_TIMEOUT, MIN_VERSION,
};
// ⚠ Re-exported because `client_config` returns an `Arc<rustls::ClientConfig>`
// and `connect` takes one, so a caller already needs the type. Without this a
// downstream crate would have to depend on rustls DIRECTLY to name it — which
// would put a second, independently-versioned TLS stack one `Cargo.toml` edit
// away, and 10 §3 makes "no OpenSSL anywhere, rustls throughout" a property of
// the whole tree rather than of this crate.
pub use rustls;
pub use transcript::{
    Divergence, Recorder, ReplayRead, ReplayServer, ReplayWrite, Run, Transcript,
};

use std::fmt;

/// Everything that can go wrong reading or driving an IMAP connection.
///
/// ⚠ There is no "recoverable" variant. Every one of these leaves the stream
/// at an offset the client cannot reason about, so the only correct response is
/// to drop the connection — see rule 3 above. The variants are distinguished so
/// the *reason* can be logged and so tests can require a specific failure
/// rather than merely a failure, not so a caller can decide to continue.
#[derive(Debug)]
pub enum Error {
    /// The peer closed the connection, or a read returned no bytes.
    Eof,
    /// I/O below us.
    Io(std::io::Error),
    /// A line exceeded [`Limits::max_line`] before its terminator arrived.
    LineTooLong { limit: usize },
    /// A search returned more UIDs than one call is willing to hold.
    ///
    /// ⚠ Reachable only through ESEARCH, and that is the point: a range set is
    /// compact on the wire, so `1:4294967295` costs a dozen bytes to send and
    /// 16 GB to expand. The plain `* SEARCH` form cannot reach this because the
    /// line limit stops it first — which is the ceiling ESEARCH exists to lift.
    TooManyUids { limit: usize },
    /// A literal declared a length over [`Limits::max_literal`].
    ///
    /// ⚠ Refused on the DECLARED length, before a single payload byte is read
    /// and before anything is allocated. A server that announces `{4294967295}`
    /// must cost us nothing.
    LiteralTooLong { declared: u64, limit: u64 },
    /// One logical line exceeded [`Limits::max_response`] in total.
    ///
    /// ⚠ Distinct from `LiteralTooLong` on purpose. They were one variant
    /// until a test asserted on the declared length and got the running total
    /// instead: a server declaring `{4294967296}` was refused — correctly — and
    /// told it had declared 4294967328, because the line's own 32 bytes were in
    /// the number. An error that misreports the value it is complaining about
    /// sends the next reader looking for a bug in the wrong place.
    ResponseTooLong { total: u64, limit: u64 },
    /// A literal's `{n}` could not be read as a number.
    BadLiteral,
    /// Parenthesis nesting exceeded [`Limits::max_depth`].
    TooDeep { limit: usize },
    /// A single response line produced more tokens than [`Limits::max_tokens`].
    TooManyTokens { limit: usize },
    /// The server sent more untagged responses in a row than
    /// [`Limits::max_untagged`] while a command was outstanding.
    ///
    /// ⚠ This is the bound that makes an endlessly-chattering server a failure
    /// rather than a hang. Unsolicited untagged responses are legal at almost
    /// any point, so there is no syntactic way to tell "a busy mailbox" from
    /// "a peer that will never send my tag".
    TooManyUntagged { limit: usize },
    /// A tagged response arrived carrying a tag that was never sent.
    UnexpectedTag { got: String, want: String },
    /// The response did not match the grammar.
    Malformed(&'static str),
    /// The command completed with `NO`.
    ///
    /// ⚠⚠ `code` CARRIES THE `[BRACKETED]` PART, ADDED 2026-08-29, AND ITS
    /// ABSENCE MADE A REAL SIGNAL UNREACHABLE. `Response::Tagged` and
    /// [`Completed`] both carry `code: Option<ResponseCode>`; every one of the
    /// four sites that built this error DROPPED it, one layer before anything
    /// could act on it. So `NO [LIMIT] Maximum number of connections from
    /// user+IP exceeded` was indistinguishable from any other `NO`.
    /// ❗ MEASURED, not assumed: that is the exact line Dovecot 2.4.4 sends
    /// when `mail_max_userip_connections` is hit — see
    /// `docs/spike/dovecot-limit-2026-08-29-s24.log`. 04 §2.1's reactive
    /// connection-limit path has no other machine-readable signal.
    /// ⚠ The CODE, never the text. `[LIMIT]` is a token; the English after it
    /// is provider prose, and matching on prose is what carrying this avoids.
    No {
        tag: String,
        text: String,
        code: Option<ResponseCode>,
    },
    /// The command completed with `BAD`.
    Bad {
        tag: String,
        text: String,
        code: Option<ResponseCode>,
    },
    /// The server said `BYE` while a command was outstanding.
    Bye {
        text: String,
        code: Option<ResponseCode>,
    },
    /// The operation needs a capability the server does not advertise, and
    /// there is no safe way to do it without one.
    ///
    /// ⚠⚠ AN ERROR, NEVER A DEGRADED PATH. The case this exists for is
    /// `UID EXPUNGE` without `UIDPLUS`: plain `EXPUNGE` removes EVERY
    /// `\Deleted` message in the mailbox, including ones another client marked
    /// and has not expunged yet. So it is not a fallback for a targeted delete
    /// — it is a different, destructive operation, and silently substituting it
    /// destroys other clients' mail.
    /// ❗ Same shape as the STARTTLS refusal: no silent downgrade. 04 §8 asks
    /// for failure that is "visible ... and does not block the rest of the
    /// queue", which is exactly what an error on one operation gives.
    Unsupported {
        capability: &'static str,
        operation: &'static str,
    },
}

impl Error {
    /// The `[BRACKETED]` response code, when this failure carried one.
    ///
    /// ⚠ Deliberately returns the CODE and nothing else. A caller wanting to
    /// know "was this a connection limit" must also know WHERE it happened —
    /// RFC 5530's `[LIMIT]` means "an implementation limit of some kind", which
    /// on a `LOGIN` can only be connections but elsewhere might be flags per
    /// message. Scoping that judgement to the caller is the point; a helper
    /// here called `is_connection_limit` would answer a question this type
    /// cannot see enough to answer.
    pub fn code(&self) -> Option<&ResponseCode> {
        match self {
            Error::No { code, .. } | Error::Bad { code, .. } | Error::Bye { code, .. } => {
                code.as_ref()
            }
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Eof => write!(f, "connection closed by the server"),
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::LineTooLong { limit } => write!(f, "response line exceeded {limit} bytes"),
            Error::TooManyUids { limit } => {
                write!(f, "the search returned more than {limit} UIDs")
            }
            Error::LiteralTooLong { declared, limit } => {
                write!(f, "literal declared {declared} bytes, limit is {limit}")
            }
            Error::ResponseTooLong { total, limit } => {
                write!(f, "response line reached {total} bytes, limit is {limit}")
            }
            Error::BadLiteral => write!(f, "malformed literal length"),
            Error::TooDeep { limit } => write!(f, "nesting deeper than {limit}"),
            Error::TooManyTokens { limit } => write!(f, "more than {limit} tokens in one response"),
            Error::TooManyUntagged { limit } => {
                write!(
                    f,
                    "more than {limit} untagged responses with no tagged reply"
                )
            }
            Error::UnexpectedTag { got, want } => {
                write!(f, "server answered tag `{got}`, we sent `{want}`")
            }
            Error::Malformed(what) => write!(f, "malformed response: {what}"),
            Error::No { tag, text, .. } => write!(f, "{tag} NO {text}"),
            Error::Bad { tag, text, .. } => write!(f, "{tag} BAD {text}"),
            Error::Bye { text, .. } => write!(f, "server said BYE: {text}"),
            Error::Unsupported {
                capability,
                operation,
            } => write!(
                f,
                "the server does not advertise {capability}, which {operation} requires; \
                 refusing rather than doing something else"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------------------
// What is deliberately not here
// ---------------------------------------------------------------------------
//
// ⚠⚠ CORRECTED 2026-08-20. Four of the five entries below had become false
// while still reading as current. They are kept with their original reasoning
// and marked, rather than deleted, because the reasoning is why the seam held.
//
// - ✅ **DONE, session 10 — TLS and the socket.** This said "No socket, no TLS,
//   no runtime. 04 §2.1 wants rustls over TCP with the platform trust store,
//   and a pool of connections per account." `tls::connect` is that, minus the
//   pool: it opens a `TcpStream`, checks the egress policy first, and returns a
//   `rustls::StreamOwned`. ⚠ **No runtime was needed after all** —
//   `StreamOwned` is `Read` + `Write`, so TLS slid in *underneath* the seam.
//   ⚠ **The per-account connection POOL is still absent**: `driver` in
//   `lm-sync` opens one connection per pass.
//
// - ✅ **DONE, session 10 — the egress check.** This said "There is no connect
//   here to check." There is now, and `connect` calls
//   `EgressPolicy::check_endpoint` **before** the socket, with no
//   `connect_unchecked` escape hatch. See 10 §5.
//
// - ✅ **DONE, sessions 8 and 10 — the sync algorithm.** This said "nothing
//   consumes it yet" of 04 §2.3's QRESYNC/CONDSTORE logic, §2.4's fetch planner
//   and §2.5's IDLE lifecycle. All three are here: `sync.rs`, `bodystructure.rs`
//   and `idle.rs`.
//
// - ✅ **STILL TRUE — no `Delivery` construction.** `lm_ingest::Delivery` takes
//   the server's clock as a required parameter; wiring `INTERNALDATE` into it is
//   the sync engine's job, and `lm-sync` does it. This crate still has zero
//   workspace dependencies, which is the property that entry was protecting.
//
// - ✅ **STILL TRUE — no HTTP client**, and now for a narrower reason than
//   above: autoconfiguration, JMAP and OAuth's token endpoint all need one, and
//   none of the three is built. `deny.toml`'s ban remains unexercised.
