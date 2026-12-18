//! The typed forms of what a server can say.
//!
//! # Two deliberate non-decisions
//!
//! **`BODYSTRUCTURE` is kept as an S-expression, not modelled.** It is the
//! largest grammar in RFC 3501 and every field of it exists to answer one
//! question — *which parts do I fetch?* — which is 04 §2.4's fetch planner, in
//! the next slice. Typing it here would mean guessing the shape the planner
//! wants before the planner exists, and a wrong guess is worse than none:
//! [`SExp`] cannot lose information, and a mis-typed struct silently can.
//!
//! **Header bytes are never decoded here.** An `ENVELOPE` subject arrives as
//! `=?UTF-8?Q?Rechnung_f=C3=BCr_Gr=C3=BC=C3=9Fe?=` and stays that way. RFC 2047
//! decoding, address parsing and charset handling are `lm-mime`'s, tested
//! against 41 perturbations there. A second implementation on this side would
//! not merely duplicate that work — it would drift from it, and the drift would
//! show up as two different subjects for one message depending on whether it
//! came from a FETCH ENVELOPE or a FETCH BODY[].

use std::collections::BTreeSet;

/// A capability name, compared case-insensitively as RFC 3501 requires.
#[derive(Debug, Clone)]
pub struct Capability(pub String);

impl Capability {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl PartialEq for Capability {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}
impl Eq for Capability {}

/// The set a server advertises.
///
/// ⚠ 04 §2.1: the list read before authentication is not the list that applies
/// after it, and the pre-TLS list is not the list that applies after STARTTLS.
/// This type deliberately has no notion of "the" capabilities — the caller
/// holds whichever set it most recently read, and replacing it is an explicit
/// act.
#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    names: BTreeSet<String>,
}

impl Capabilities {
    pub fn from_iter_str<I: IntoIterator<Item = String>>(it: I) -> Self {
        Capabilities {
            names: it.into_iter().map(|s| s.to_ascii_uppercase()).collect(),
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.names.contains(&name.to_ascii_uppercase())
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(|s| s.as_str())
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// A parsed but uninterpreted IMAP value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SExp {
    Nil,
    /// An unquoted word: a number, a flag, a keyword.
    Atom(String),
    /// A quoted string or a literal, with the quoting removed and the bytes
    /// left exactly as they arrived.
    String(Vec<u8>),
    List(Vec<SExp>),
}

impl SExp {
    pub fn as_atom(&self) -> Option<&str> {
        match self {
            SExp::Atom(a) => Some(a),
            _ => None,
        }
    }

    /// Bytes of a quoted/literal string, or of an atom.
    ///
    /// ⚠ `NIL` returns `None`, which is not the same as an empty string — RFC
    /// 3501 distinguishes an absent header from a present empty one, and the
    /// list UI shows those differently.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            SExp::String(b) => Some(b),
            SExp::Atom(a) => Some(a.as_bytes()),
            SExp::Nil => None,
            SExp::List(_) => None,
        }
    }

    pub fn as_list(&self) -> Option<&[SExp]> {
        match self {
            SExp::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<u64> {
        match self {
            SExp::Atom(a) => a.parse().ok(),
            _ => None,
        }
    }
}

/// Completion status of a command, or the kind of an untagged status response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    No,
    Bad,
    Bye,
    PreAuth,
}

/// The `[BRACKETED]` part of a status response.
///
/// ⚠ Unknown codes are kept, not dropped. 04 §2.2's table is a list of what we
/// *use*, not of what a server may send, and a code we discard is a code the
/// next slice cannot discover we were already receiving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseCode {
    Alert,
    Capability(Vec<String>),
    Parse,
    PermanentFlags(Vec<String>),
    ReadOnly,
    ReadWrite,
    TryCreate,
    UidNext(u32),
    UidValidity(u32),
    Unseen(u32),
    HighestModSeq(u64),
    NoModSeq,
    /// RFC 7162 `[MODIFIED <set>]` — the UIDs a conditional `UID STORE` did
    /// NOT apply to, because their `MODSEQ` was higher than the
    /// `UNCHANGEDSINCE` the client supplied.
    ///
    /// ⚠⚠ IT ARRIVES ON A TAGGED **OK**, not on a `NO`. RFC 7162 §3.1.3 is
    /// explicit: a conditional store whose every message was refused is still a
    /// SUCCESSFUL command — nothing went wrong, the condition simply did not
    /// hold. A client that reads success as "the flags are set" is exactly the
    /// lost update this extension exists to prevent, so this code has to be
    /// read on the success path or not at all.
    Modified(crate::UidSet),
    Closed,
    /// RFC 4315 `APPENDUID`.
    AppendUid {
        uidvalidity: u32,
        uids: String,
    },
    /// RFC 4315 `COPYUID`.
    CopyUid {
        uidvalidity: u32,
        from: String,
        to: String,
    },
    /// Anything else, name and arguments preserved verbatim.
    Other {
        name: String,
        args: String,
    },
}

/// `* LIST (flags) "sep" name`, and `LSUB` in the same shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub attributes: Vec<String>,
    /// `None` for a `NIL` separator, which RFC 3501 allows.
    pub delimiter: Option<char>,
    /// ⚠ Raw bytes. A mailbox name is modified-UTF-7 unless `UTF8=ACCEPT` was
    /// enabled, and which of the two it is depends on session state this type
    /// does not have. Decoding here would need that state and would be wrong
    /// half the time.
    pub name: Vec<u8>,
}

impl ListItem {
    /// Whether the server gave this mailbox a `\Special-Use` attribute.
    ///
    /// 04 §2.2's precedence puts this first, ahead of Gmail's `X-GM` attributes
    /// and ahead of localised name matching — and ahead of all of them, the
    /// user's own assignment, which this crate never sees.
    pub fn special_use(&self) -> Option<&str> {
        const KNOWN: [&str; 6] = [
            "\\Drafts",
            "\\Junk",
            "\\Sent",
            "\\Trash",
            "\\Archive",
            "\\All",
        ];
        self.attributes
            .iter()
            .find(|a| KNOWN.iter().any(|k| k.eq_ignore_ascii_case(a)))
            .map(|s| s.as_str())
    }
}

/// `* STATUS mailbox (MESSAGES n UIDNEXT n ...)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MailboxStatus {
    pub mailbox: Vec<u8>,
    pub messages: Option<u32>,
    pub recent: Option<u32>,
    pub uidnext: Option<u32>,
    pub uidvalidity: Option<u32>,
    pub unseen: Option<u32>,
    pub size: Option<u64>,
    pub highest_modseq: Option<u64>,
}

/// One address in an `ENVELOPE`. All four fields are raw and undecoded.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    pub name: Option<Vec<u8>>,
    /// RFC 822 at-domain-list. Obsolete; kept because it occupies a slot.
    pub adl: Option<Vec<u8>>,
    pub mailbox: Option<Vec<u8>>,
    pub host: Option<Vec<u8>>,
}

/// `ENVELOPE`, positional exactly as RFC 3501 defines it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Envelope {
    pub date: Option<Vec<u8>>,
    pub subject: Option<Vec<u8>>,
    pub from: Vec<Address>,
    pub sender: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub in_reply_to: Option<Vec<u8>>,
    pub message_id: Option<Vec<u8>>,
}

/// The `BODY[...]` part specifier of a FETCH item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Text between the brackets, verbatim: `""`, `"TEXT"`, `"1"`,
    /// `"HEADER.FIELDS (FROM SUBJECT)"`.
    pub spec: String,
    /// The `<n>` origin octet of a partial fetch.
    ///
    /// ⚠ The response carries the ORIGIN only, never the length — a request for
    /// `BODY.PEEK[TEXT]<0.12>` is answered `BODY[TEXT]<0> {12}`. Measured
    /// against a real Dovecot, and it is the detail a hand-written fixture gets
    /// wrong, because echoing the request back is the natural thing to write.
    pub origin: Option<u32>,
}

/// One data item inside a `FETCH` response.
///
/// ⚠ Order is not fixed. A real Dovecot sends `UID … FLAGS … MODSEQ` for one
/// message and `UID … MODSEQ … FLAGS` for another in the same session, so
/// anything positional is wrong. Items are matched by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchItem {
    Uid(u32),
    Flags(Vec<String>),
    /// Verbatim; `dd-Mmm-yyyy HH:MM:SS +ZZZZ`. Not parsed here — 04 §2.3 makes
    /// this the server's clock and `lm_ingest::Delivery` takes it as such.
    InternalDate(Vec<u8>),
    Rfc822Size(u64),
    Envelope(Envelope),
    BodyStructure {
        /// True for `BODYSTRUCTURE`, false for the shorter `BODY`.
        extended: bool,
        value: SExp,
    },
    Body {
        section: Section,
        /// `None` when the server answered `NIL` for the section.
        data: Option<Vec<u8>>,
    },
    ModSeq(u64),
    /// An item this slice does not model, preserved so it is discoverable.
    Other {
        name: String,
        value: SExp,
    },
}

/// `* n FETCH (...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch {
    /// ⚠ Message SEQUENCE number, not a UID, even in the reply to a `UID FETCH`.
    /// The UID is an item in `items` and is only present because we asked for
    /// it. 04 §2.3 stores UIDs; sequence numbers are not stable across a
    /// session and must never be persisted.
    pub seq: u32,
    pub items: Vec<FetchItem>,
}

impl Fetch {
    pub fn uid(&self) -> Option<u32> {
        self.items.iter().find_map(|i| match i {
            FetchItem::Uid(u) => Some(*u),
            _ => None,
        })
    }

    pub fn flags(&self) -> Option<&[String]> {
        self.items.iter().find_map(|i| match i {
            FetchItem::Flags(f) => Some(f.as_slice()),
            _ => None,
        })
    }
}

/// Everything a server can say without a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Untagged {
    Status {
        status: Status,
        code: Option<ResponseCode>,
        text: String,
    },
    Capability(Vec<String>),
    Enabled(Vec<String>),
    List(ListItem),
    Lsub(ListItem),
    MailboxStatus(MailboxStatus),
    Search(Vec<u64>),
    /// RFC 4731's `ESEARCH`, which answers a `SEARCH RETURN (ALL)` with a
    /// SEQUENCE SET instead of one number per match.
    ///
    /// ⚠⚠ THIS IS THE DIFFERENCE BETWEEN A MAILBOX THAT SYNCS AND ONE THAT DOES
    /// NOT. `* SEARCH` writes every UID out in full, so a 200,000-message
    /// mailbox answers in a 1.3 MB line and `reader::Limits::max_line` (64 KiB)
    /// refuses it. Measured 2026-08-31: seeding succeeded at 12,500 messages
    /// and failed at 12,800 — docs/spike/uid-search-line-limit-2026-08-31-s27.log.
    /// The same mailbox as an ESEARCH range set is a dozen bytes.
    ///
    /// ⚠ `all` is `None` when the search matched nothing: RFC 4731 says the
    /// ALL item is OMITTED rather than sent empty, so "no matches" and "no ALL
    /// item" are the same answer and must not be read as a parse failure.
    ESearch {
        /// The result is in UIDs rather than sequence numbers — i.e. the
        /// command was `UID SEARCH`. A caller that asked for UIDs and got
        /// sequence numbers would corrupt its own mailbox state, so this is
        /// carried rather than assumed.
        uid: bool,
        all: Option<String>,
    },
    Flags(Vec<String>),
    Exists(u32),
    Recent(u32),
    Expunge(u32),
    Fetch(Fetch),
    /// RFC 7162. `earlier` distinguishes the QRESYNC catch-up form from the
    /// live one; both were recorded against Dovecot in one session.
    Vanished {
        earlier: bool,
        uids: String,
    },
    Namespace(Vec<SExp>),
    /// ⚠ Not an error. A server may send untagged responses this slice does not
    /// model, at almost any point, and 04 §2.2 lists extensions we have not
    /// implemented. Failing here would turn "the server supports NOTIFY" into
    /// "the connection dropped".
    Other {
        name: String,
        rest: String,
    },
}

/// A complete response line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Tagged {
        tag: String,
        status: Status,
        code: Option<ResponseCode>,
        text: String,
    },
    Untagged(Untagged),
    /// `+ ...` — the server is ready for a literal or for `DONE`.
    Continuation {
        text: String,
    },
}
