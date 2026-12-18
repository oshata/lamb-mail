//! The sync algorithm — [04 §2.3](../../../docs/04-mail-engine.md#23-sync-algorithm)
//! and the passes of §2.4.
//!
//! ⚠ **Still zero workspace dependencies.** This drives a conversation and
//! returns what the server said; it does not parse MIME, does not open a
//! store, and does not know what a `Delivery` is. 02 §3's dependency direction
//! is strictly downward, and `lm-imap` sits below `lm-mime` and `lm-ingest`
//! rather than above them. The crate that puts the pieces together is
//! `lm-sync`.
//!
//! # The one thing that can silently corrupt local state
//!
//! ⚠⚠ **`UIDVALIDITY`.** Every other failure here is loud: a bad response is a
//! parse error, a lost connection is an I/O error. A `UIDVALIDITY` change is
//! neither — the server is behaving correctly, the responses are well-formed,
//! and the *meaning* of every UID we have stored has changed underneath us.
//! Missing it does not produce an error at any layer; it produces a mailbox
//! where local UID 5 and remote UID 5 are different messages, permanently.
//!
//! So [`SelectResult::reset`] is not advisory. When it is set, 04 §2.3 step 2
//! requires the caller to drop local UIDs for that mailbox before applying
//! anything else in the same result.

use crate::bodystructure::{self, BodyPart};
use crate::client::{Client, Command, Completed};
use crate::response::{Capabilities, Envelope, FetchItem, ResponseCode, Status, Untagged};
use crate::{Error, Result};
use std::io::{Read, Write};

/// A set of UIDs, kept as ranges.
///
/// ⚠ **Never expanded eagerly, and that is a safety property rather than an
/// optimisation.** `* VANISHED (EARLIER) 1:4294967295` is a legal response and
/// four bytes of it. Expanding on receipt turns it into 16 GB of `u32`; the
/// server does not have to be malicious to send a wide range, only to have had
/// a large mailbox emptied.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UidSet {
    ranges: Vec<(u32, u32)>,
}

impl UidSet {
    /// Parse `1:3,7,9:11`. Unparseable elements are skipped, not fatal — a
    /// server that sends one malformed element in a long set should not cost
    /// the whole resync.
    pub fn parse(s: &str) -> UidSet {
        let mut ranges = Vec::new();
        for part in s.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            match part.split_once(':') {
                None => {
                    if let Ok(n) = part.parse() {
                        ranges.push((n, n));
                    }
                }
                Some((a, b)) => {
                    // `*` means "the highest UID"; without knowing it we
                    // cannot bound the range, so it is recorded as open-ended
                    // at u32::MAX and callers use `contains`, never `expand`.
                    let lo: u32 = a.trim().parse().unwrap_or(0);
                    let hi: u32 = if b.trim() == "*" {
                        u32::MAX
                    } else {
                        b.trim().parse().unwrap_or(lo)
                    };
                    ranges.push((lo.min(hi), lo.max(hi)));
                }
            }
        }
        UidSet {
            ranges: normalise(ranges),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }

    pub fn contains(&self, uid: u32) -> bool {
        self.ranges.iter().any(|&(lo, hi)| uid >= lo && uid <= hi)
    }

    /// Every UID, up to `limit`. Returns `None` when the set is larger.
    ///
    /// ⚠ The `None` is the point. A caller that needs the individual UIDs has
    /// to say how many it is willing to hold, and find out when the answer is
    /// "more than that" rather than discovering it as memory pressure.
    pub fn expand(&self, limit: usize) -> Option<Vec<u32>> {
        let mut out = Vec::new();
        for &(lo, hi) in &self.ranges {
            let count = (hi as u64 - lo as u64 + 1) as usize;
            if out.len().saturating_add(count) > limit {
                return None;
            }
            out.extend(lo..=hi);
        }
        Some(out)
    }

    /// IMAP sequence-set syntax, for sending back.
    pub fn to_imap(&self) -> String {
        self.ranges
            .iter()
            .map(|&(lo, hi)| {
                if lo == hi {
                    lo.to_string()
                } else {
                    format!("{lo}:{hi}")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn from_uids(uids: &[u32]) -> UidSet {
        UidSet {
            ranges: normalise(uids.iter().map(|&u| (u, u)).collect()),
        }
    }
}

/// Sort and merge overlapping or adjacent ranges.
///
/// ⚠ Shared by both constructors so that [`UidSet::to_imap`] is CANONICAL —
/// the same set produces the same string however it was built. That is not
/// cosmetic: this string is sent to the server as the QRESYNC known-set, and
/// `3,4,5` where `3:5` would do makes a command that grows with the mailbox
/// instead of with the number of gaps in it.
fn normalise(mut ranges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        match out.last_mut() {
            // `hi as u64 + 1` because `hi` may be u32::MAX, which `9:*`
            // produces and which would wrap.
            Some(last) if lo as u64 <= last.1 as u64 + 1 => last.1 = last.1.max(hi),
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// What we remember about a mailbox between syncs — 04 §2.3 step 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxState {
    pub uidvalidity: u32,
    pub uidnext: u32,
    pub highest_modseq: Option<u64>,
    /// UIDs already stored locally, for the QRESYNC known-set.
    pub known: UidSet,
}

/// A flag change reported for one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagUpdate {
    pub uid: Option<u32>,
    pub seq: u32,
    pub flags: Vec<String>,
    pub modseq: Option<u64>,
}

/// The state of a mailbox after `SELECT`, and every delta the server
/// volunteered while doing it.
#[derive(Debug, Clone, Default)]
pub struct SelectResult {
    pub uidvalidity: u32,
    pub uidnext: u32,
    pub exists: u32,
    pub recent: u32,
    pub highest_modseq: Option<u64>,
    pub read_write: bool,
    /// ⚠⚠ **Set when the mailbox is not the one we synced before**, either
    /// because `UIDVALIDITY` changed or because there was no prior state.
    /// 04 §2.3 step 2: drop local UIDs for this mailbox before applying
    /// anything else here. Nothing else in this struct is meaningful against
    /// stored rows while this is true.
    pub reset: bool,
    /// From `VANISHED (EARLIER)` and `VANISHED`, and from `EXPUNGE` converted
    /// to nothing — see the note on [`Session::select`].
    pub vanished: UidSet,
    pub flag_updates: Vec<FlagUpdate>,
    /// Untagged responses this crate does not model, kept so that what a real
    /// server volunteers is discoverable rather than silently dropped.
    pub unmodelled: Vec<String>,
}

/// Where a pass's flag deltas came from, and whether its VANISHED set can be
/// believed — **FR-2.2's tiers, made a value instead of an assumption.**
///
/// ⚠⚠ **The distinction this type exists for is "nothing changed" against "we
/// cannot know what changed".** Both leave [`SelectResult::flag_updates`] empty and
/// [`SelectResult::vanished`] empty, and they mean opposite things: the first
/// is a mailbox in sync, the second is a mailbox quietly drifting. A caller
/// that reads only the collections gets the same answer for both — which is
/// the one-sided bound this tree keeps finding, expressed in a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reconcile {
    pub flag_source: FlagSource,
    pub vanished_source: VanishedSource,
}

/// How this pass learned about flag changes on messages it already had.
///
/// 04 §2.3 lists three routes and FR-2.2 requires the first two be used *when
/// advertised*. The fourth variant here is the honest name for the case where
/// none applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagSource {
    /// `select.reset` — every message in this pass is new, so its flags
    /// arrived with it and there is no such thing as a delta.
    FirstSync,
    /// QRESYNC volunteered them during `SELECT`, in the same round trip as
    /// `VANISHED (EARLIER)`. 04 §2.3's fast path.
    Qresync,
    /// CONDSTORE, asked explicitly:
    /// `UID FETCH 1:* (FLAGS) (CHANGEDSINCE <modseq>)`.
    Condstore,
    /// ❗ Neither extension is enabled, so **nothing here says what changed**.
    ///
    /// 04 §2.3's answer is *"flags are refetched for the visible window on
    /// mailbox open"* — a full `UID FETCH 1:* (FLAGS)` costs O(mailbox) on
    /// every poll, and "the visible window" is a UI concept this crate has no
    /// access to. So the pass reports that it could not tell rather than
    /// guessing, and a caller may treat that as a reason to say so.
    Unavailable,
}

/// How this pass learned which messages were expunged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VanishedSource {
    /// `select.reset` — there is no local UID for a deletion to be measured
    /// against, so the whole mailbox is being refetched anyway.
    FirstSync,
    /// `VANISHED (EARLIER)`, from the QRESYNC `SELECT`.
    Qresync,
    /// 04 §2.3's fallback ran: `UID SEARCH ALL`, diffed against the known set.
    ///
    /// ⚠ Works on any IMAP4rev1 server, and costs one response proportional to
    /// the mailbox — which is why the caller has to ask for it.
    UidScan,
    /// A scan is the only route on this server and **the caller did not
    /// authorise one this pass** — see [`DeletionCheck`].
    ///
    /// ⚠⚠ Distinct from [`VanishedSource::Unavailable`] on purpose. This says
    /// *"nobody looked"*, which is recoverable by looking; `Unavailable` says
    /// *"we looked and cannot trust the answer"*, which is not. Collapsing them
    /// would let a caller stamp a rate limit against a scan that never
    /// produced a usable result and then not retry for fifteen minutes.
    UidScanDeferred,
    /// ❗ **We cannot tell, and must not guess.**
    ///
    /// Reached when a scan ran and its result failed the guard in
    /// `Session::vanished_by_scan` — the only outcome where an empty
    /// `vanished` would otherwise mean "unfile the mailbox".
    Unavailable,
}

/// Whether a pass may pay for 04 §2.3's expensive deletion check.
///
/// ⚠⚠ **The rate limit is the CALLER's, and that is not a delegation of
/// convenience.** 04 §2.3 says *"rate-limited to once per 15 min per mailbox
/// because it is expensive"* — this crate has no clock, no store to remember
/// the last scan in, and no view of the other mailboxes competing for the same
/// connection. A default of "always scan" here would put a full `UID SEARCH
/// ALL` on every poll of every mailbox, which on a 30-second floor is roughly
/// the worst thing this client could do to a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeletionCheck {
    /// Only what the server volunteers — QRESYNC's `VANISHED`, or nothing.
    #[default]
    Volunteered,
    /// Also run `UID SEARCH ALL` and diff it against the known set.
    FullScan,
}

/// One message as the envelope pass sees it — 04 §2.4.
#[derive(Debug, Clone, Default)]
pub struct MessageSummary {
    /// ⚠ Sequence number, not a UID, and never to be stored: it changes when
    /// anything before it is expunged.
    pub seq: u32,
    pub uid: Option<u32>,
    pub flags: Vec<String>,
    /// `INTERNALDATE`, verbatim. **This is the server's clock**, which is what
    /// `lm_ingest::Delivery` requires — taking the `Date:` header instead
    /// would let a sender choose where their mail sorts.
    pub internal_date: Option<Vec<u8>>,
    pub size: Option<u64>,
    pub envelope: Option<Envelope>,
    pub structure: Option<BodyPart>,
    pub modseq: Option<u64>,
}

/// One complete pass over a mailbox — 04 §2.3 and §2.4 together.
#[derive(Debug, Clone)]
pub struct SyncPass {
    pub select: SelectResult,
    /// One per message the pass decided to fetch.
    pub summaries: Vec<MessageSummary>,
    /// Aligned with `summaries` by index.
    pub bodies: Vec<FetchedBody>,
    /// Flag changes to apply to messages the store ALREADY holds — the half of
    /// 04 §2.3 that `summaries` is not.
    ///
    /// ⚠ Merged from whichever of FR-2.2's tiers applied, so a caller has one
    /// field to read. [`SelectResult::flag_updates`] stays beside it as the
    /// raw wire fact: what `SELECT` itself volunteered, which is empty on
    /// every tier but QRESYNC.
    /// ⚠ May name UIDs this pass is also inserting. Applying a flag update for
    /// a UID the store does not have is a no-op, which is why the two do not
    /// have to be de-duplicated against each other.
    pub flag_changes: Vec<FlagUpdate>,
    /// UIDs to unfile from this mailbox — the DECIDED set, whichever route
    /// found it.
    ///
    /// ⚠ [`SelectResult::vanished`] stays beside it as the raw wire fact: what
    /// `VANISHED` itself carried, which is empty on every tier but QRESYNC. A
    /// scan-derived set is not something `SELECT` said, so it does not go
    /// there — a field named after a response that never arrived is the
    /// two-copies-that-drift problem wearing a protocol name.
    /// ⚠⚠ **Empty here is not a verdict.** Read [`Reconcile::vanished_source`]
    /// before concluding that nothing was expunged.
    pub vanished: UidSet,
    /// Whether the two collections above can be believed to be COMPLETE.
    pub reconcile: Reconcile,
    /// What to remember for next time.
    ///
    /// ⚠ Only meaningful if the caller has applied `select.reset` first. Storing
    /// this against rows that were not dropped is how a UIDVALIDITY change
    /// becomes permanent corruption instead of a resync.
    pub next_state: MailboxState,
}

/// A message body as fetched.
#[derive(Debug, Clone)]
pub struct FetchedBody {
    pub uid: Option<u32>,
    /// Whole RFC822 bytes when the plan said `whole_message`.
    pub whole: Option<Vec<u8>>,
    /// `(section, bytes)` otherwise, header first.
    pub sections: Vec<(String, Vec<u8>)>,
}

/// An authenticated conversation with one server.
///
/// Holds the capability set because 04 §2.1 makes *when* it was read part of
/// its meaning: the pre-authentication list is not the post-authentication one,
/// and the pre-STARTTLS list must never be trusted after.
pub struct Session<R, W> {
    client: Client<R, W>,
    caps: Capabilities,
    enabled: Vec<String>,
    selected: Option<String>,
    /// `UIDNEXT` as the last `SELECT` reported it.
    ///
    /// ⚠ Kept for ONE purpose: it is the upper bound that lets a plain
    /// `UID SEARCH` be asked in windows instead of all at once, on servers
    /// without ESEARCH. It comes from the server's own SELECT response — a
    /// bound this client invented would be a guess about somebody else's
    /// mailbox.
    last_uidnext: Option<u32>,
}

/// 04 §2.4: "in chunks of 200 UIDs".
pub const ENVELOPE_CHUNK: usize = 200;

/// Most UIDs one search may return.
///
/// ⚠ A bound, not a guess about mailbox sizes: an ESEARCH range set is compact
/// on the wire, so `1:4294967295` is a dozen bytes that would expand to 16 GB of
/// `u32`. `UidSet::expand` reports "more than that" rather than allocating it,
/// and this is the number it is told. Five million is comfortably above the
/// 200,000 M1's NFRs name and far below anything that would hurt.
const MAX_SEARCH_UIDS: usize = 5_000_000;

/// UIDs per `UID SEARCH` window on a server without ESEARCH.
///
/// ⚠ Chosen from the LINE LIMIT, not from taste: a UID is at most ten digits
/// and a separator, so 4,000 of them is ~44 KB — comfortably inside
/// `reader::Limits::max_line`'s 64 KiB with room for the response preamble,
/// and large enough that a 200,000-message mailbox costs 50 round trips rather
/// than one impossible line.
const SEARCH_WINDOW: u32 = 4_000;

impl<R: Read, W: Write> Session<R, W> {
    /// Read the greeting and take whatever capabilities came with it.
    pub fn connect(read: R, write: W) -> Result<Self> {
        let mut s = Session {
            client: Client::new(read, write),
            last_uidnext: None,
            caps: Capabilities::default(),
            enabled: Vec::new(),
            selected: None,
        };
        let greeting = s.client.greeting()?;
        match greeting {
            crate::Response::Untagged(Untagged::Status {
                status: Status::Bye,
                text,
                code,
                ..
            }) => return Err(Error::Bye { text, code }),
            crate::Response::Untagged(Untagged::Status {
                code: Some(ResponseCode::Capability(c)),
                ..
            }) => s.caps = Capabilities::from_iter_str(c),
            _ => {}
        }
        Ok(s)
    }

    /// Build a session on a socket that has ALREADY completed STARTTLS.
    ///
    /// ⚠⚠ **Reads no greeting, and that is the protocol rather than an
    /// optimisation.** A server does not re-issue a greeting after STARTTLS, so
    /// a session built here with [`Session::connect`] would block waiting for a
    /// line the server will never send, until the read timeout — which reads as
    /// a hung server.
    ///
    /// ❗ **The capability re-read is MANDATORY and is why this exists.** The
    /// pre-TLS list was delivered in cleartext and is attacker-choosable, so it
    /// is discarded entirely rather than merged. This is the same discipline
    /// [`Session::login`] applies one step later, for the same reason and with
    /// the same recorded Dovecot dialogue behind it.
    pub fn after_starttls(read: R, write: W) -> Result<Self> {
        let mut s = Session {
            client: Client::new(read, write),
            last_uidnext: None,
            caps: Capabilities::default(),
            enabled: Vec::new(),
            selected: None,
        };
        // ⚠ Not `if the greeting had none` — ALWAYS. Nothing from before the
        // handshake survives into `s.caps`, which starts empty above.
        s.capability()?;
        Ok(s)
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    pub fn enabled(&self) -> &[String] {
        &self.enabled
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Ask for the capability list and replace what we hold.
    pub fn capability(&mut self) -> Result<&Capabilities> {
        let done = self.client.execute(Command::new("CAPABILITY"))?.into_ok()?;
        for u in &done.untagged {
            if let Untagged::Capability(c) = u {
                self.caps = Capabilities::from_iter_str(c.clone());
            }
        }
        Ok(&self.caps)
    }

    /// `LOGIN`, and re-read the capabilities afterwards.
    ///
    /// ⚠ 04 §2.1 requires this, and the recorded Dovecot dialogue shows why in
    /// one response: before authentication the server advertises `STARTTLS`
    /// and `LOGINDISABLED`; after it, `QRESYNC`, `CONDSTORE`, `MOVE`,
    /// `UIDPLUS` and twenty more. A client that keeps the greeting's list
    /// concludes the server supports none of the things sync depends on.
    pub fn login(&mut self, user: &str, password: &str) -> Result<()> {
        let done = self
            .client
            .execute(Command::new(format!(
                "LOGIN {} {}",
                quote(user),
                quote(password)
            )))?
            .into_ok()?;
        // Most servers hand the new list back in the completion; the rest need
        // asking. Both paths end with a list read AFTER authentication.
        if let Some(ResponseCode::Capability(c)) = &done.code {
            self.caps = Capabilities::from_iter_str(c.clone());
        } else {
            self.capability()?;
        }
        Ok(())
    }

    /// `AUTHENTICATE XOAUTH2` — FR-1.4's *"XOAUTH2 where required"*, which for
    /// Gmail and Outlook.com means *always*: neither accepts `LOGIN` with an
    /// OAuth token, and neither offers a password.
    ///
    /// ⚠ Takes the access token as a `&str`, like [`Session::login`] takes the
    /// password. This is the one place it leaves `lm_secrets::Secret`; it is
    /// written to the socket and neither stored, logged nor copied elsewhere.
    /// ⚠ The base64 of the token exists un-zeroized for the length of this
    /// call. `lm-imap` has no `zeroize` dependency and taking one for this
    /// would not remove the exposure — 10 §2.2 already records the same
    /// bounded residual for the password path.
    ///
    /// ⚠⚠ **THE FAILURE PATH IS THE PART TO GET RIGHT, AND IT IS NOT
    /// OPTIONAL.** A server rejecting the token does NOT answer `NO`. It sends
    /// a continuation carrying a base64 JSON error and waits for one more line
    /// before emitting the tagged `NO`. A client that stops at the challenge
    /// leaves the connection desynchronised: the `NO` is then read as the
    /// response to whatever command runs next, and every response after that is
    /// attributed to the wrong one. So every challenge after the initial
    /// response is answered with an **empty line**, which is what the mechanism
    /// specifies and what completes the exchange.
    ///
    /// ⚠ SASL-IR (RFC 4959) is used when advertised and the two-step form
    /// otherwise. Both are exercised — a server without `SASL-IR` is not
    /// hypothetical, and the two-step path is the one where the initial
    /// response has to be sent as a challenge answer instead.
    pub fn authenticate_xoauth2(&mut self, user: &str, access_token: &str) -> Result<()> {
        let initial = lm_sasl::xoauth2(user, access_token);
        let has_ir = self.caps.has("SASL-IR");

        // ⚠ `sent` is what makes the two-step path answer the FIRST challenge
        // with the credential and every later one with an empty line. Without
        // it a server that challenges twice would be handed the token again,
        // which is neither what the mechanism says nor safe to repeat.
        let mut sent = has_ir;
        let mut answer = |_challenge: &str| -> Vec<u8> {
            if sent {
                // The empty response that completes a FAILED exchange.
                Vec::new()
            } else {
                sent = true;
                initial.clone().into_bytes()
            }
        };

        let done = self.client.authenticate(
            "XOAUTH2",
            if has_ir {
                Some(initial.as_bytes())
            } else {
                None
            },
            &mut answer,
        )?;
        let done = done.into_ok()?;

        // Same rule as `login`: the post-authentication capability list is a
        // different list, and 04 §2.1 requires reading it.
        if let Some(ResponseCode::Capability(c)) = &done.code {
            self.caps = Capabilities::from_iter_str(c.clone());
        } else {
            self.capability()?;
        }
        Ok(())
    }

    /// `ENABLE` the named extensions, returning those the server confirmed.
    ///
    /// ⚠ Returns what was ENABLED, not what was asked for. `QRESYNC` must be
    /// enabled before `SELECT` can carry its parameters, and a server that
    /// advertises it and declines to enable it exists.
    pub fn enable(&mut self, names: &[&str]) -> Result<Vec<String>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let done = self
            .client
            .execute(Command::new(format!("ENABLE {}", names.join(" "))))?
            .into_ok()?;
        let mut got = Vec::new();
        for u in &done.untagged {
            if let Untagged::Enabled(list) = u {
                got.extend(list.clone());
            }
        }
        self.enabled.extend(got.clone());
        Ok(got)
    }

    /// `LIST "" "*" RETURN (SPECIAL-USE)` where the server supports it.
    ///
    /// 04 §2.2's special-use detection is the first source in the precedence
    /// order; the localised-name table and the user's own assignment are the
    /// UI's, not this crate's.
    pub fn list(&mut self) -> Result<Vec<crate::ListItem>> {
        let cmd = if self.caps.has("SPECIAL-USE") || self.caps.has("LIST-EXTENDED") {
            r#"LIST "" "*" RETURN (SPECIAL-USE)"#
        } else {
            r#"LIST "" "*""#
        };
        let done = self.client.execute(Command::new(cmd))?.into_ok()?;
        Ok(done
            .untagged
            .into_iter()
            .filter_map(|u| match u {
                Untagged::List(item) => Some(item),
                _ => None,
            })
            .collect())
    }

    /// `SELECT`, with QRESYNC parameters when both sides support it.
    ///
    /// ⚠⚠ Read [`SelectResult::reset`] before anything else in the result.
    ///
    /// ⚠ `EXPUNGE` responses are deliberately NOT folded into `vanished`. An
    /// `EXPUNGE` names a **sequence number**, and sequence numbers renumber as
    /// the responses arrive — so a list of them is only meaningful applied in
    /// order against a live view. `VANISHED` names UIDs and is stable. Mixing
    /// the two would put sequence numbers into a UID set, which is not wrong
    /// in a way any type would catch.
    /// Whether the session negotiated RFC 6855's `UTF8=ACCEPT`.
    ///
    /// ⚠ Read from `ENABLED` rather than assumed. Nothing enables it today, so
    /// it is always `false` — hardcoding that would be a constant that silently
    /// becomes wrong the day `ENABLE UTF8=ACCEPT` is sent, and the symptom
    /// would be every non-ASCII mailbox name mangled while `INBOX` stayed
    /// perfect.
    fn utf8_accept(&self) -> bool {
        self.enabled
            .iter()
            .any(|e| e.eq_ignore_ascii_case("UTF8=ACCEPT"))
    }

    // -----------------------------------------------------------------------
    // The write senders — 04 §8's operation kinds, on the wire.
    //
    // ⚠⚠ Until 2026-09-04 this crate was READ-ONLY on the wire: its whole
    // command surface was `noop`, `idle`, `select` and `fetch_body`. The queue
    // in `lm_store::operations` could order, coalesce and retry work the client
    // had no way to carry out.
    // ❗ The UIDPLUS response parsers were already here (`APPENDUID`,
    // `COPYUID`), so the expensive half was inherited and only the commands
    // were missing.
    // -----------------------------------------------------------------------

    /// `UID STORE` — 04 §8's `SetFlags`, and the `\Deleted` half of `Delete`.
    ///
    /// ⚠ An empty UID set is a no-op rather than a command. `UID STORE  +FLAGS`
    /// with an empty set is a syntax error, and a queue that coalesced its way
    /// down to nothing should not provoke one.
    /// `UID STORE`, optionally CONDITIONAL — RFC 7162 §3.1.3.
    ///
    /// Returns the UIDs the server did **not** apply the change to. An empty
    /// set means every message was updated, which is also what an
    /// unconditional store always returns.
    ///
    /// # ⚠⚠ WHY A REFUSAL COMES BACK AS `Ok`, NOT AS AN ERROR
    ///
    /// A conditional store that changed nothing is a **successful command**.
    /// The server understood it, executed it, and the condition did not hold —
    /// so it answers `OK [MODIFIED 7]`, not `NO`. Mapping that to `Err` would
    /// put a conflict through `decide_imap`'s protocol-error path, which drops
    /// the connection and is wrong twice over: the socket is fine, and a
    /// conflict is not a failure of ours.
    /// ❗ The converse is the trap this extension exists for: a caller that
    /// reads the `OK` and stops has performed a **silent lost update**, which
    /// is precisely the bug an unconditional store has by construction.
    ///
    /// ⚠ `unchanged_since` is IGNORED when the server does not advertise
    /// `CONDSTORE`. Sending the modifier anyway is a syntax error on such a
    /// server, and refusing to write at all would make flag changes stop
    /// working against everything older — so the fallback is the unconditional
    /// store this had before, and the caller is told which it got by the
    /// returned set being empty. ⚠ That means an empty set is *"nothing was
    /// refused"*, NOT *"the condition was checked and held"*; see
    /// [`Session::condstore`] for the discriminator.
    pub fn uid_store_flags(
        &mut self,
        uids: &[u32],
        flags: &[&str],
        mode: StoreMode,
        unchanged_since: Option<u64>,
    ) -> Result<UidSet> {
        if uids.is_empty() {
            return Ok(UidSet::default());
        }
        let set = UidSet::from_uids(uids).to_imap();
        let cond = match unchanged_since {
            Some(m) if self.caps.has("CONDSTORE") => format!(" (UNCHANGEDSINCE {m})"),
            _ => String::new(),
        };
        let cmd = format!(
            "UID STORE {set}{cond} {} ({})",
            mode.item(),
            flags.join(" ")
        );
        let done = self.client.execute(Command::new(cmd))?.into_ok()?;
        Ok(match &done.code {
            Some(ResponseCode::Modified(m)) => m.clone(),
            _ => UidSet::default(),
        })
    }

    /// Whether this session can make a `UID STORE` conditional at all.
    ///
    /// ⚠ Exists so a caller can tell *"nothing was refused"* from *"the
    /// condition was never checked"*. Both come back from
    /// [`Session::uid_store_flags`] as an empty set, and treating the second as
    /// the first is the lost update again, one level up.
    pub fn condstore(&self) -> bool {
        self.caps.has("CONDSTORE")
    }

    /// `UID COPY`. `Ok(None)` means the server does not advertise `UIDPLUS`.
    pub fn uid_copy(&mut self, uids: &[u32], dest: &str) -> Result<Option<CopyUid>> {
        if uids.is_empty() {
            return Ok(None);
        }
        let set = UidSet::from_uids(uids).to_imap();
        let dest = encode_mailbox(dest, self.utf8_accept());
        let done = self
            .client
            .execute(Command::new(format!("UID COPY {set} {dest}")))?
            .into_ok()?;
        Ok(copy_uid_of(&done))
    }

    /// `UID EXPUNGE` — remove exactly these messages, and only these.
    ///
    /// # ⚠⚠ GATED ON `UIDPLUS`, WITH NO FALLBACK, AND THAT IS THE POINT
    ///
    /// Plain `EXPUNGE` removes **every** `\Deleted` message in the mailbox —
    /// including ones another client marked and has not expunged yet. 04 §8's
    /// `Delete`/`Expunge` are about *specific messages*, so plain `EXPUNGE` is
    /// not a degraded version of this: it is a different, destructive
    /// operation. Substituting it silently destroys other clients' mail.
    ///
    /// ❗ So a server without `UIDPLUS` gets [`Error::Unsupported`] and the
    /// operation fails visibly — §8's *"failure is visible ... and it does not
    /// block the rest of the queue"*. Same shape as the STARTTLS refusal: no
    /// silent downgrade.
    pub fn uid_expunge(&mut self, uids: &[u32]) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        if !self.caps.has("UIDPLUS") {
            return Err(Error::Unsupported {
                capability: "UIDPLUS",
                operation: "expunging specific messages",
            });
        }
        let set = UidSet::from_uids(uids).to_imap();
        self.client
            .execute(Command::new(format!("UID EXPUNGE {set}")))?
            .into_ok()?;
        Ok(())
    }

    /// `UID MOVE`, or the three-command fallback when `MOVE` is not advertised.
    ///
    /// # ⚠⚠ THE FALLBACK IS NOT ATOMIC, AND THE QUEUE IS WHY THAT IS SURVIVABLE
    ///
    /// `UID COPY`, then `UID STORE +FLAGS \Deleted`, then `UID EXPUNGE`. A
    /// crash between the copy and the expunge leaves the message in **both**
    /// mailboxes. That is recoverable only because there is a durable queue
    /// underneath: the operation replays, `COPYUID` says the copy already
    /// landed, and the replay resumes at the delete.
    /// ❗ **A move is only safe because slice 2a exists** — the concrete
    /// argument for having built the queue first.
    ///
    /// ⚠ The fallback needs `UIDPLUS` too, for its `UID EXPUNGE`. A server with
    /// neither `MOVE` nor `UIDPLUS` cannot move a message safely at all and is
    /// refused rather than being allowed to expunge the whole mailbox.
    pub fn uid_move(&mut self, uids: &[u32], dest: &str) -> Result<Option<CopyUid>> {
        if uids.is_empty() {
            return Ok(None);
        }
        if self.caps.has("MOVE") {
            let set = UidSet::from_uids(uids).to_imap();
            let encoded = encode_mailbox(dest, self.utf8_accept());
            let done = self
                .client
                .execute(Command::new(format!("UID MOVE {set} {encoded}")))?
                .into_ok()?;
            return Ok(copy_uid_of(&done));
        }

        // ⚠ Checked BEFORE the copy, so a server that cannot finish the
        // sequence does not leave a duplicate behind on its way to failing.
        if !self.caps.has("UIDPLUS") {
            return Err(Error::Unsupported {
                capability: "MOVE or UIDPLUS",
                operation: "moving specific messages",
            });
        }
        let copied = self.uid_copy(uids, dest)?;
        // ⚠ `None`: this is the MOVE fallback's own bookkeeping, not a user flag
        // change. The copy has already happened; refusing to mark the source
        // deleted because somebody else touched it would leave a duplicate,
        // which is the exact failure `uid_move` is written to avoid.
        self.uid_store_flags(uids, &["\\Deleted"], StoreMode::Add, None)?;
        self.uid_expunge(uids)?;
        Ok(copied)
    }

    /// `APPEND` — 04 §8's `Append`, and where a sent copy lands in Sent.
    ///
    /// ⚠ The message rides as a **synchronising** literal. `Command::with_literal`
    /// explains the choice: the non-synchronising form saves a round trip and
    /// gives up the server's only chance to refuse before the payload is sent,
    /// which for a large message is the difference between a rejection and a
    /// wasted upload.
    pub fn append(
        &mut self,
        mailbox: &str,
        flags: &[&str],
        message: Vec<u8>,
    ) -> Result<Option<AppendUid>> {
        let encoded = encode_mailbox(mailbox, self.utf8_accept());
        // ⚠ The flag list is omitted entirely when empty. `APPEND "x" () {n}`
        // is legal but means "no flags" explicitly, and some servers differ on
        // whether that clears `\Recent`; omitting the parenthesised list is the
        // form RFC 3501's own examples use.
        let head = if flags.is_empty() {
            format!("APPEND {encoded} ")
        } else {
            format!("APPEND {encoded} ({}) ", flags.join(" "))
        };
        let done = self
            .client
            .execute(Command::with_literal(head, message))?
            .into_ok()?;
        Ok(append_uid_of(&done))
    }

    /// `CREATE`.
    ///
    /// ⚠ The one command whose mailbox name is **user-supplied** rather than
    /// echoed back from a `LIST`, which is what makes [`encode_mailbox`] load
    /// bearing here rather than merely correct.
    pub fn create_mailbox(&mut self, name: &str) -> Result<()> {
        let encoded = encode_mailbox(name, self.utf8_accept());
        self.client
            .execute(Command::new(format!("CREATE {encoded}")))?
            .into_ok()?;
        Ok(())
    }

    pub fn select(&mut self, mailbox: &str, prior: Option<&MailboxState>) -> Result<SelectResult> {
        let use_qresync = self
            .enabled
            .iter()
            .any(|e| e.eq_ignore_ascii_case("QRESYNC"));
        // ⚠ Read ONCE, before the borrow of `self` the command build needs.
        let utf8_accept = self
            .enabled
            .iter()
            .any(|e| e.eq_ignore_ascii_case("UTF8=ACCEPT"));
        let cmd = match (prior, use_qresync) {
            (Some(p), true) => {
                let known = if p.known.is_empty() {
                    String::new()
                } else {
                    format!(" {}", p.known.to_imap())
                };
                format!(
                    "SELECT {} (QRESYNC ({} {}{}))",
                    encode_mailbox(mailbox, utf8_accept),
                    p.uidvalidity,
                    p.highest_modseq.unwrap_or(1),
                    known
                )
            }
            _ => format!("SELECT {}", encode_mailbox(mailbox, utf8_accept)),
        };

        let done = self.client.execute(Command::new(cmd))?.into_ok()?;
        self.selected = Some(mailbox.to_string());
        let mut out = interpret_select(&done);
        // The bound the windowed fallback in `search_uids` needs.
        self.last_uidnext = if out.uidnext > 0 {
            Some(out.uidnext)
        } else {
            None
        };

        // ⚠ The comparison, and the whole reason this function exists. No
        // prior state also counts as a reset: there is nothing local that the
        // server's UIDs can be trusted against.
        out.reset = match prior {
            None => true,
            Some(p) => p.uidvalidity != out.uidvalidity,
        };
        Ok(out)
    }

    /// One `UID SEARCH`, asking for a RANGE SET when the server can send one.
    ///
    /// ⚠⚠ WHY THIS EXISTS, MEASURED 2026-08-31. `* SEARCH` writes out every
    /// matching UID as a separate number, so a first sync of a large mailbox
    /// answers in ONE line of a megabyte or more, and
    /// [`crate::reader::Limits::max_line`] (64 KiB) refuses it. Seeding
    /// succeeded at 12,500 messages and failed at 12,800, tracking the line
    /// length across the cap rather than any message count —
    /// docs/spike/uid-search-line-limit-2026-08-31-s27.log. That ceiling is why
    /// no store larger than 12,500 had ever been built here, while all three of
    /// M1's exit NFRs are specified against 200,000.
    ///
    /// RFC 4731's `SEARCH RETURN (ALL)` answers with a sequence set —
    /// `1:200000` — which is a dozen bytes for the same mailbox.
    ///
    /// ⚠ CAPABILITY-GATED, and the fallback is the old command unchanged. A
    /// server that does not advertise ESEARCH still gets `UID SEARCH …` and
    /// still has the ceiling; that is a KNOWN, MEASURED residue rather than an
    /// oversight, and chunking the fallback by UID window is the follow-up.
    /// ❗ Sending `RETURN (ALL)` to a server that does not advertise it is a
    /// syntax error, not a graceful degradation, so the gate is the fix's
    /// precondition and not politeness.
    fn search_uids(&mut self, criteria: &str, window_from: Option<u32>) -> Result<Vec<u32>> {
        if self.capabilities().has("ESEARCH") {
            let done = self
                .client
                .execute(Command::new(format!("UID SEARCH RETURN (ALL) {criteria}")))?
                .into_ok()?;
            // ⚠ `uid` is checked, not assumed. An ESEARCH answering in sequence
            // numbers would look like a plausible set of small integers and
            // corrupt the mailbox state that consumes it.
            let set = done.untagged.iter().find_map(|u| match u {
                Untagged::ESearch { uid: true, all } => Some(all.clone()),
                _ => None,
            });
            if let Some(all) = set {
                // ⚠ `None` from the server means NO MATCHES — RFC 4731 omits
                // the ALL item rather than sending it empty.
                let Some(all) = all else {
                    return Ok(Vec::new());
                };
                return UidSet::parse(&all)
                    .expand(MAX_SEARCH_UIDS)
                    .ok_or(Error::TooManyUids {
                        limit: MAX_SEARCH_UIDS,
                    });
            }
            // ⚠ A server may advertise ESEARCH and still answer THIS command
            // with a plain `* SEARCH`. Reading that rather than failing costs
            // one match arm and turns a compliant-enough server into a working
            // one.
            return Ok(collect_search_uids(&done));
        }

        // ⚠⚠ THE FALLBACK, IN WINDOWS — the residue ESEARCH does not cover.
        //
        // A server without the extension answers `* SEARCH` with every UID
        // written out in full, and that line stops being readable at 64 KiB:
        // seeding failed at 12,800 messages and worked at 12,500, measured
        // 2026-08-31. Asking for one window of UIDs at a time keeps every
        // answer short whatever the mailbox holds — it costs round trips, which
        // is the price of talking to a server that cannot summarise.
        //
        // ⚠ `SEARCH_WINDOW` UIDs is at most ~11 bytes each on the wire
        // (10 digits and a space), so a full window is ~44 KB — inside the
        // 64 KiB line limit with room for the response's own preamble.
        //
        // ⚠ Windowing needs an upper bound, and the only honest one comes from
        // the server: `UIDNEXT`, as the last SELECT reported it. Without a
        // SELECT there is no bound and the old single query is still what runs
        // — the same command, unchanged, for every caller that has one.
        if let (Some(lo), Some(next)) = (window_from, self.last_uidnext) {
            if next > lo && (next - lo) > SEARCH_WINDOW {
                let mut out = Vec::new();
                let mut start = lo;
                while start < next {
                    let end = start.saturating_add(SEARCH_WINDOW - 1).min(next - 1);
                    let done = self
                        .client
                        .execute(Command::new(format!("UID SEARCH UID {start}:{end}")))?
                        .into_ok()?;
                    out.extend(collect_search_uids(&done));
                    if out.len() > MAX_SEARCH_UIDS {
                        return Err(Error::TooManyUids {
                            limit: MAX_SEARCH_UIDS,
                        });
                    }
                    // ⚠ `end + 1` can wrap at the top of the UID space; a
                    // window ending at u32::MAX is the last one either way.
                    let Some(next_start) = end.checked_add(1) else {
                        break;
                    };
                    start = next_start;
                }
                return Ok(out);
            }
        }

        let done = self
            .client
            .execute(Command::new(format!("UID SEARCH {criteria}")))?
            .into_ok()?;
        Ok(collect_search_uids(&done))
    }

    /// UIDs above what we have seen — 04 §2.3's incremental step 1.
    pub fn new_uids(&mut self, since_uidnext: u32) -> Result<Vec<u32>> {
        let mut out: Vec<u32> = self
            .search_uids(
                &format!("UID {}:*", since_uidnext.max(1)),
                Some(since_uidnext.max(1)),
            )?
            .into_iter()
            // ⚠ `UID SEARCH UID n:*` matches the LAST message when n is above
            // the highest UID, which is a documented IMAP wart rather than a
            // server bug. Filtering here means "new" means new.
            .filter(|&uid| uid >= since_uidnext)
            .collect();
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// Every UID in the mailbox — 04 §2.3's expensive deletion check, for
    /// servers without QRESYNC. Rate-limiting it is the scheduler's job.
    pub fn all_uids(&mut self) -> Result<Vec<u32>> {
        let mut out = self.search_uids("ALL", Some(1))?;
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// Flag deltas since a modseq — 04 §2.3, the CONDSTORE path.
    pub fn flag_changes_since(&mut self, modseq: u64) -> Result<Vec<FlagUpdate>> {
        let done = self
            .client
            .execute(Command::new(format!(
                "UID FETCH 1:* (FLAGS) (CHANGEDSINCE {modseq})"
            )))?
            .into_ok()?;
        Ok(collect_flag_updates(&done))
    }

    /// 04 §2.4's envelope pass, verbatim, chunked at [`ENVELOPE_CHUNK`].
    pub fn envelope_pass(&mut self, uids: &[u32]) -> Result<Vec<MessageSummary>> {
        let mut out = Vec::new();
        for chunk in uids.chunks(ENVELOPE_CHUNK) {
            let set = UidSet::from_uids(chunk).to_imap();
            let done = self
                .client
                .execute(Command::new(format!(
                    "UID FETCH {set} (UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE)"
                )))?
                .into_ok()?;
            for u in &done.untagged {
                if let Untagged::Fetch(f) = u {
                    out.push(summarise(f));
                }
            }
        }
        Ok(out)
    }

    /// 04 §2.4's body pass for one message, following a [`FetchPlan`].
    ///
    /// [`FetchPlan`]: crate::FetchPlan
    pub fn fetch_body(&mut self, uid: u32, plan: &crate::FetchPlan) -> Result<FetchedBody> {
        let done = self
            .client
            .execute(Command::new(format!("UID FETCH {uid} ({})", plan.items())))?
            .into_ok()?;
        let mut body = FetchedBody {
            uid: None,
            whole: None,
            sections: Vec::new(),
        };
        for u in &done.untagged {
            let Untagged::Fetch(f) = u else { continue };
            if let Some(v) = f.uid() {
                body.uid = Some(v);
            }
            for item in &f.items {
                if let FetchItem::Body { section, data } = item {
                    let Some(data) = data else { continue };
                    if section.spec.is_empty() {
                        body.whole = Some(data.clone());
                    } else {
                        body.sections.push((section.spec.clone(), data.clone()));
                    }
                }
            }
        }
        Ok(body)
    }

    /// One full pass over a mailbox: 04 §2.3's algorithm, then §2.4's two
    /// passes over whatever it says is new.
    ///
    /// ⚠ **A reset means everything**, not just the new mail: when
    /// `select.reset` is set the whole mailbox is refetched, because there is
    /// no local UID that means anything any more. That is 04 §2.3 step 2, and
    /// it is why this returns the flag rather than quietly doing the right
    /// thing — the caller has rows to delete that this crate cannot see.
    ///
    /// ⚠ This is deliberately ONE round of the conversation and not a loop.
    /// Backfill, coalescing, prefetch and the retry schedule are 02 §8's, and
    /// they belong to a scheduler that can see every account at once.
    pub fn sync_mailbox(
        &mut self,
        mailbox: &str,
        prior: Option<&MailboxState>,
        limits: crate::FetchLimits,
        deletions: DeletionCheck,
    ) -> Result<SyncPass> {
        let select = self.select(mailbox, prior)?;

        let uids = if select.reset {
            self.all_uids()?
        } else {
            let from = prior.map(|p| p.uidnext).unwrap_or(1);
            self.new_uids(from)?
        };

        let summaries = self.envelope_pass(&uids)?;

        let mut bodies = Vec::with_capacity(summaries.len());
        for m in &summaries {
            let Some(uid) = m.uid else {
                // ⚠ A FETCH with no UID cannot be stored — 04 §2.3 keys on
                // UIDs and a sequence number is not stable. Skipped with a
                // placeholder so `bodies` stays index-aligned with
                // `summaries`; dropping it would silently shift every later
                // body onto the wrong message.
                bodies.push(FetchedBody {
                    uid: None,
                    whole: None,
                    sections: Vec::new(),
                });
                continue;
            };
            let plan = crate::plan_fetch(m.structure.as_ref(), m.size, limits);
            bodies.push(self.fetch_body(uid, &plan)?);
        }

        // ⚠⚠ FR-2.2's TIERS, AND THE NETWORK CALL THAT ONE OF THEM COSTS.
        // This happens AFTER the body pass on purpose: it is the last thing on
        // the wire, so a caller that abandons a pass midway has already got
        // whatever mail it fetched. It is also the only place
        // `flag_changes_since` has ever had a caller that is not an example —
        // the fifth such gap this tree has found.
        let mut reconcile = self.reconcile_for(&select, prior);
        // ⚠⚠ 04 §2.3's EXPENSIVE DELETION CHECK, and it is the last thing on the
        // wire for the same reason the flag delta is: a caller that abandons a
        // pass midway has already got whatever mail it fetched.
        let mut vanished = select.vanished.clone();
        if reconcile.vanished_source == VanishedSource::UidScanDeferred
            && deletions == DeletionCheck::FullScan
        {
            // `reconcile_for` only reports UidScanDeferred when there IS a
            // prior state, so this cannot be a first sync.
            let prior = prior.expect("UidScanDeferred implies a prior state");
            match self.vanished_by_scan(prior, select.exists)? {
                Some(set) => {
                    vanished = set;
                    reconcile.vanished_source = VanishedSource::UidScan;
                }
                None => reconcile.vanished_source = VanishedSource::Unavailable,
            }
        }
        let mut flag_changes = match reconcile.flag_source {
            // ⚠ `select.flag_updates` is COPIED rather than moved: it is the
            // raw wire fact and stays on `SelectResult` for a caller that
            // wants to know what SELECT itself said.
            FlagSource::Qresync => select.flag_updates.clone(),
            FlagSource::Condstore => {
                // Unwrap-free: `reconcile_for` only chooses Condstore when
                // there is a prior modseq to change since.
                let since = prior.and_then(|p| p.highest_modseq).unwrap_or(1);
                self.flag_changes_since(since)?
            }
            FlagSource::FirstSync | FlagSource::Unavailable => Vec::new(),
        };
        // ⚠ A FETCH that carried FLAGS but no UID cannot be applied to a stored
        // row — 04 §2.3 keys on UIDs and a sequence number names a different
        // message the moment anything before it is expunged. Dropped HERE,
        // where the reason is on the wire, rather than left for every caller to
        // rediscover.
        flag_changes.retain(|f| f.uid.is_some());

        let mut known = prior.map(|p| p.known.clone()).unwrap_or_default();
        if select.reset {
            known = UidSet::from_uids(&uids);
        } else {
            let mut all: Vec<u32> = known.expand(100_000).unwrap_or_default();
            all.extend(uids.iter().copied());
            // ⚠ The DECIDED set, not `select.vanished`. A known-set that still
            // named a scanned-away UID would be sent back as QRESYNC's
            // known-set on a server that has no QRESYNC — harmless there, but
            // it would also keep the store's idea of the mailbox and this
            // struct's disagreeing, which is the pair `load_state` rebuilds
            // from the store precisely to avoid.
            all.retain(|u| !vanished.contains(*u));
            known = UidSet::from_uids(&all);
        }

        let next_state = MailboxState {
            uidvalidity: select.uidvalidity,
            uidnext: select.uidnext,
            highest_modseq: select.highest_modseq,
            known,
        };

        Ok(SyncPass {
            select,
            summaries,
            bodies,
            flag_changes,
            vanished,
            reconcile,
            next_state,
        })
    }

    /// 04 §2.3's deletion check without QRESYNC: `UID SEARCH ALL`, diffed
    /// against what we already hold.
    ///
    /// `Ok(None)` means **the answer cannot be trusted** — see the guard below.
    ///
    /// ⚠⚠ **THE GUARD IS THE WHOLE OF THIS FUNCTION'S RISK.** The output is
    /// "every UID we have that the server did not list", and a `SEARCH`
    /// response that was truncated, misparsed, or answered for the wrong
    /// mailbox produces a SHORT list — which turns directly into *unfile most
    /// of the mailbox*. There is no error, no exception, and the next pass
    /// re-fetches nothing because the UIDs are above `uidnext`. So the count is
    /// checked against the `EXISTS` the server gave in `SELECT`, and the check
    /// is deliberately ONE-SIDED: mail can arrive between `SELECT` and
    /// `SEARCH`, so `found > exists` is ordinary, and `found < exists` is the
    /// only direction that can destroy anything.
    ///
    /// ⚠ New UIDs cannot appear in the result: the diff is taken against
    /// `prior.known`, which is what the store already holds, so a UID the scan
    /// reports and we have never seen is simply absent from both sides.
    fn vanished_by_scan(&mut self, prior: &MailboxState, exists: u32) -> Result<Option<UidSet>> {
        let all = self.all_uids()?;
        if (all.len() as u64) < exists as u64 {
            return Ok(None);
        }
        // ⚠ A known-set too large to expand is refused rather than truncated:
        // a partial expansion would make every UID beyond the limit look
        // expunged. Same reasoning as `UidSet::expand`'s own `None`.
        let Some(mine) = prior.known.expand(200_000) else {
            return Ok(None);
        };
        let present: std::collections::BTreeSet<u32> = all.into_iter().collect();
        let gone: Vec<u32> = mine.into_iter().filter(|u| !present.contains(u)).collect();
        Ok(Some(UidSet::from_uids(&gone)))
    }

    /// Which of FR-2.2's tiers this pass can use — a pure decision, so it can
    /// be tested without a server.
    ///
    /// ⚠⚠ **QRESYNC is read from `enabled`, not from `capabilities`.** A server
    /// may advertise it and decline to `ENABLE` it, and `SELECT` only carries
    /// QRESYNC parameters when it was enabled — so asking the capability list
    /// would claim a fast path that the very next command does not take. That
    /// mismatch is invisible: the pass succeeds, `vanished` is empty, and the
    /// mailbox drifts.
    /// ⚠ CONDSTORE is read from `capabilities`, because `CHANGEDSINCE` is a
    /// FETCH modifier that needs no ENABLE — RFC 7162 §3.1.
    fn reconcile_for(&self, select: &SelectResult, prior: Option<&MailboxState>) -> Reconcile {
        if select.reset {
            return Reconcile {
                flag_source: FlagSource::FirstSync,
                vanished_source: VanishedSource::FirstSync,
            };
        }
        let qresync = self
            .enabled
            .iter()
            .any(|e| e.eq_ignore_ascii_case("QRESYNC"));
        let flag_source = if qresync {
            FlagSource::Qresync
        } else if self.caps.has("CONDSTORE") && prior.and_then(|p| p.highest_modseq).is_some() {
            FlagSource::Condstore
        } else {
            FlagSource::Unavailable
        };
        Reconcile {
            flag_source,
            // ⚠ NOT derived from `flag_source`. CONDSTORE gives flags and says
            // nothing about deletions; only QRESYNC reports VANISHED. Folding
            // the two into one tier would make a CONDSTORE server look like it
            // had reported "nothing was expunged".
            // ⚠⚠ `UidScanDeferred`, NOT `Unavailable`. Without QRESYNC a
            // deletion CAN still be found — 04 §2.3's `UID SEARCH ALL` diff
            // works on any IMAP4rev1 server — so the honest report before the
            // caller has been asked is "nobody looked", not "nothing can look".
            // `sync_mailbox` upgrades this to `UidScan` or downgrades it to
            // `Unavailable` depending on what the scan actually returned.
            vanished_source: if qresync {
                VanishedSource::Qresync
            } else {
                VanishedSource::UidScanDeferred
            },
        }
    }

    /// `LOGOUT`. Errors are swallowed: the connection is going away regardless
    /// and a failure here has nothing the caller can do about it.
    pub fn logout(&mut self) {
        let _ = self.client.execute(Command::new("LOGOUT"));
    }

    /// The client underneath, for IDLE and for tests.
    /// `NOOP` — the liveness check 04 §2.1's pool needs before reusing a
    /// connection. See [`Client::noop`] for why a pool without one is worse
    /// than opening fresh every time.
    pub fn noop(&mut self) -> Result<()> {
        self.client.noop().map(|_| ())
    }

    pub fn client_mut(&mut self) -> &mut Client<R, W> {
        &mut self.client
    }
}

fn interpret_select(done: &Completed) -> SelectResult {
    let mut out = SelectResult {
        read_write: matches!(done.code, Some(ResponseCode::ReadWrite)),
        ..Default::default()
    };
    let mut vanished: Vec<(u32, u32)> = Vec::new();
    for u in &done.untagged {
        match u {
            Untagged::Exists(n) => out.exists = *n,
            Untagged::Recent(n) => out.recent = *n,
            Untagged::Status { code: Some(c), .. } => match c {
                ResponseCode::UidValidity(v) => out.uidvalidity = *v,
                ResponseCode::UidNext(v) => out.uidnext = *v,
                ResponseCode::HighestModSeq(v) => out.highest_modseq = Some(*v),
                _ => {}
            },
            Untagged::Vanished { uids, .. } => {
                vanished.extend(UidSet::parse(uids).ranges().iter().copied());
            }
            Untagged::Fetch(f) => {
                if let Some(fu) = flag_update(f) {
                    out.flag_updates.push(fu);
                }
            }
            Untagged::Other { name, rest } => out.unmodelled.push(format!("{name} {rest}")),
            _ => {}
        }
    }
    vanished.sort_unstable();
    out.vanished = UidSet { ranges: vanished };
    out
}

/// Every UID in the `* SEARCH` lines of a completed command.
///
/// ⚠ Shared by the ESEARCH and plain paths so that a server which advertises
/// the extension and then answers in the old form is read by the SAME code as
/// one that never advertised it.
fn collect_search_uids(done: &Completed) -> Vec<u32> {
    done.untagged
        .iter()
        .filter_map(|u| match u {
            Untagged::Search(ids) => Some(ids.clone()),
            _ => None,
        })
        .flatten()
        .map(|v| v as u32)
        .collect()
}

fn collect_flag_updates(done: &Completed) -> Vec<FlagUpdate> {
    done.untagged
        .iter()
        .filter_map(|u| match u {
            Untagged::Fetch(f) => flag_update(f),
            _ => None,
        })
        .collect()
}

fn flag_update(f: &crate::Fetch) -> Option<FlagUpdate> {
    let flags = f.flags()?.to_vec();
    Some(FlagUpdate {
        uid: f.uid(),
        seq: f.seq,
        flags,
        modseq: f.items.iter().find_map(|i| match i {
            FetchItem::ModSeq(m) => Some(*m),
            _ => None,
        }),
    })
}

fn summarise(f: &crate::Fetch) -> MessageSummary {
    let mut s = MessageSummary {
        seq: f.seq,
        ..Default::default()
    };
    for item in &f.items {
        match item {
            FetchItem::Uid(u) => s.uid = Some(*u),
            FetchItem::Flags(fl) => s.flags = fl.clone(),
            FetchItem::InternalDate(d) => s.internal_date = Some(d.clone()),
            FetchItem::Rfc822Size(n) => s.size = Some(*n),
            FetchItem::Envelope(e) => s.envelope = Some(e.clone()),
            FetchItem::BodyStructure { value, .. } => s.structure = bodystructure::parse(value),
            FetchItem::ModSeq(m) => s.modseq = Some(*m),
            _ => {}
        }
    }
    s
}

/// IMAP quoted-string, escaping the two characters that need it.
///
/// ⚠ Not cosmetic. A mailbox name containing `"` would otherwise end the
/// string early and turn the rest of the name into command syntax — which for
/// a server-supplied mailbox name is command injection.
/// How a `UID STORE` changes the flag set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    /// `+FLAGS` — add these, leave the rest.
    Add,
    /// `-FLAGS` — remove these, leave the rest.
    Remove,
    /// `FLAGS` — the message ends up with exactly these.
    ///
    /// ⚠ Destructive of flags this client never knew about. 04 §8's coalescing
    /// works on ADD/REMOVE deltas for that reason; this is here because the
    /// command has three forms and offering two would be a silent restriction.
    Replace,
}

impl StoreMode {
    fn item(self) -> &'static str {
        match self {
            // ⚠ NOT the `.SILENT` forms, deliberately. `.SILENT` suppresses the
            // untagged `FETCH` carrying the RESULTING flags — the only way to
            // learn what the message actually ended up with when another client
            // changed it in the same window. `Completed.untagged` already
            // collects those responses, so keeping the echo costs nothing and
            // is strictly more information.
            StoreMode::Add => "+FLAGS",
            StoreMode::Remove => "-FLAGS",
            StoreMode::Replace => "FLAGS",
        }
    }
}

/// RFC 4315 `COPYUID` — what a `COPY`/`MOVE` produced at the destination.
///
/// ⚠⚠ RETURNED AS AN `Option` BY EVERY SENDER THAT CAN PRODUCE ONE, because
/// `UIDPLUS` is optional and the type has to say so. A server without it
/// returns success and no ids; a non-`Option` return would force a lie, and
/// this is precisely where the queue's idempotency either works or does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyUid {
    pub uidvalidity: u32,
    /// The source UIDs, in the order they map onto `to`.
    pub from: String,
    pub to: String,
}

/// RFC 4315 `APPENDUID`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendUid {
    pub uidvalidity: u32,
    pub uids: String,
}

fn copy_uid_of(done: &Completed) -> Option<CopyUid> {
    match &done.code {
        Some(ResponseCode::CopyUid {
            uidvalidity,
            from,
            to,
        }) => Some(CopyUid {
            uidvalidity: *uidvalidity,
            from: from.clone(),
            to: to.clone(),
        }),
        _ => None,
    }
}

fn append_uid_of(done: &Completed) -> Option<AppendUid> {
    match &done.code {
        Some(ResponseCode::AppendUid { uidvalidity, uids }) => Some(AppendUid {
            uidvalidity: *uidvalidity,
            uids: uids.clone(),
        }),
        _ => None,
    }
}

/// A mailbox name, ready to put on the wire.
///
/// ⚠⚠ QUOTING AND mutf7 ARE ONE DECISION, WHICH IS WHY THIS IS ONE FUNCTION.
/// Two helpers is how a call site gets one of them right and the other wrong —
/// and the failure is quiet, because the two encodings agree on pure ASCII, so
/// `INBOX` works perfectly while the first folder with an accent does not.
///
/// ❗ `utf8_accept` is the session's, taking the SAME argument
/// [`crate::mutf7::decode_name`] takes, deliberately: the two directions have to
/// agree, and giving them the same signature is what makes a mismatch visible.
/// Nothing enables `UTF8=ACCEPT` today, so it is always `false` — but reading it
/// rather than hardcoding it is the point, for the reason
/// `ImapConnection::utf8_accept` states about the mirror case.
///
/// ⚠ NOT for credentials. `LOGIN` also quotes its arguments, and a username is
/// not a mailbox name — mutf7-encoding one would corrupt any non-ASCII password.
fn encode_mailbox(name: &str, utf8_accept: bool) -> String {
    if utf8_accept {
        // RFC 6855: names go as UTF-8, still quoted.
        quote(name)
    } else {
        quote(&crate::mutf7::encode(name))
    }
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Everything about STARTTLS that happens BEFORE the TLS handshake.
///
/// ⚠⚠ **EXTRACTED SO IT CAN BE TESTED WITHOUT A SOCKET.** The security
/// properties here — refusing a server that does not advertise the extension,
/// and refusing one that pipelines bytes before the handshake — cannot be
/// exercised through [`starttls_connect`], which needs a real `TcpStream` and a
/// real TLS peer. Over a `Cursor` they are three-line tests. A property that is
/// awkward to test is a property that stops being tested.
fn negotiate_starttls<R: Read, W: Write>(
    plain: &mut Session<R, W>,
    host: &str,
    port: u16,
) -> std::result::Result<(), lm_tls::ConnectError> {
    use lm_tls::ConnectError;

    // The greeting may or may not have carried a list. Ask only if it did not.
    if !plain.capabilities().has("STARTTLS") {
        plain
            .capability()
            .map_err(|e| ConnectError::StartTls(format!("asking for capabilities: {e}")))?;
    }
    // ⚠ The command is never sent hopefully. A server that does not advertise
    // the extension is told nothing about what we wanted.
    if !plain.capabilities().has("STARTTLS") {
        return Err(ConnectError::StartTls(format!(
            "{host}:{port} does not advertise STARTTLS, so this connection can never reach TLS"
        )));
    }

    plain
        .client_mut()
        .execute(Command::new("STARTTLS"))
        .and_then(|done| done.into_ok())
        .map_err(|e| ConnectError::StartTls(format!("the server refused STARTTLS: {e}")))?;

    // ❗❗ THE ASSERTION THE WHOLE SEQUENCE EXISTS FOR.
    // Bytes sitting here arrived in CLEARTEXT and were chosen by whoever is on
    // the wire. Draining them would execute an attacker's script under the
    // authority of the session that is about to be encrypted.
    let pipelined = plain.client_mut().reader().buffered();
    if pipelined != 0 {
        return Err(ConnectError::StartTls(format!(
            "the server sent {pipelined} byte(s) between its STARTTLS OK and the handshake; \
             those bytes are unauthenticated cleartext and this connection is refused \
             rather than drained"
        )));
    }
    Ok(())
}

/// Connect in cleartext and negotiate STARTTLS, returning a TLS stream.
///
/// The counterpart to [`crate::connect`] for
/// [`Security::StartTls`](../../lm_sync/account/enum.Security.html) accounts.
/// It returns the same [`TlsStream`](crate::TlsStream) that `connect` does, so
/// everything above the socket — `TlsDuplex`, the session, the sync engine — is
/// identical afterwards. ⚠ Build the session with [`Session::after_starttls`]
/// and NOT `Session::connect`; see that function for why.
///
/// # ⚠⚠ What makes this safe, in order
///
/// 1. The egress policy is asked first, inside
///    [`connect_plaintext`](crate::connect_plaintext) — there is no second
///    entry point that skips it.
/// 2. The server must ADVERTISE `STARTTLS`. The command is never sent hopefully.
/// 3. ❗ **The reader must hold zero unconsumed bytes at the handshake.** This
///    is the whole STARTTLS attack class: an attacker pipelines plaintext before
///    the handshake and a client that keeps its buffer executes it as though it
///    had arrived authenticated. **Bytes present here are an ERROR, never a
///    drain** — draining hides a server that pipelined, refusing names it.
/// 4. The capability list from before the handshake is discarded entirely.
/// 5. ⚠ **There is no downgrade.** Every failure below returns an error; none
///    of them returns a cleartext session. 10 §3 has no cleartext mode.
pub fn starttls_connect(
    policy: &lm_policy::EgressPolicy,
    host: &str,
    port: u16,
    config: std::sync::Arc<rustls::ClientConfig>,
    timeout: std::time::Duration,
) -> std::result::Result<lm_tls::TlsStream, lm_tls::ConnectError> {
    use lm_tls::ConnectError;

    let sock = lm_tls::connect_plaintext(policy, host, port, timeout)?;

    // ⚠ Two clones for the read and write halves, and the ORIGINAL is kept so
    // the upgrade has a socket to wrap. Dropping the clones below closes only
    // those descriptors; the connection lives as long as `sock`.
    let read = sock.try_clone()?;
    let write = sock.try_clone()?;

    let mut plain = Session::connect(read, write)
        .map_err(|e| ConnectError::StartTls(format!("before STARTTLS: {e}")))?;

    negotiate_starttls(&mut plain, host, port)?;

    // Drops the two cloned descriptors. `sock` still owns the connection.
    drop(plain);

    lm_tls::upgrade(sock, host, config)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canned server, for the decisions that do not need a whole dialogue.
    fn canned(script: &str) -> Session<std::io::Cursor<Vec<u8>>, Vec<u8>> {
        Session::connect(std::io::Cursor::new(script.as_bytes().to_vec()), Vec::new())
            .expect("greeting")
    }

    /// A writer that keeps what was sent, so a test can assert on the CLIENT's
    /// half of the dialogue rather than only on what it concluded.
    ///
    /// ⚠ Needed because the XOAUTH2 failure path is defined by a line the
    /// client must SEND — an empty response — and no return value can show
    /// whether it did.
    #[derive(Clone, Default)]
    struct Tee(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl std::io::Write for Tee {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Tee {
        fn sent(&self) -> String {
            String::from_utf8_lossy(&self.0.borrow()).into_owned()
        }
    }

    fn canned_tee(script: &str) -> (Session<std::io::Cursor<Vec<u8>>, Tee>, Tee) {
        let tee = Tee::default();
        let s = Session::connect(
            std::io::Cursor::new(script.as_bytes().to_vec()),
            tee.clone(),
        )
        .expect("greeting");
        (s, tee)
    }

    // -----------------------------------------------------------------
    // STARTTLS. See docs/spike/starttls-design-2026-09-02-s32.md.
    // -----------------------------------------------------------------

    /// ⚠⚠ **THE LOAD-BEARING TEST OF THE WHOLE FEATURE.**
    ///
    /// The STARTTLS attack class is plaintext pipelined before the handshake
    /// and executed after it, under the authority of the encrypted session. A
    /// client that DRAINS its buffer here runs the attacker's script; one that
    /// refuses names the server that did it.
    ///
    /// ⚠ The bytes below sit AFTER the tagged OK, which is exactly where an
    /// injector puts them — `execute` stops at the tag and leaves them in the
    /// reader, which is why `buffered()` is the thing that catches this and a
    /// response-level check would not.
    #[test]
    fn starttls_refuses_a_server_that_pipelines_before_the_handshake() {
        let (mut s, _tee) = canned_tee(concat!(
            "* OK [CAPABILITY IMAP4rev1 STARTTLS] ready\r\n",
            "a0001 OK Begin TLS negotiation now\r\n",
            "* BYE injected by whoever is on the wire\r\n",
        ));
        let e = negotiate_starttls(&mut s, "imap.example.test", 143)
            .expect_err("pipelined cleartext must be refused, not drained");
        let m = e.to_string();
        assert!(m.contains("rather than drained"), "got {m}");
    }

    /// The command is never sent hopefully: a server that does not advertise
    /// the extension is told nothing about what we wanted.
    ///
    /// ⚠ Asserted on what was WRITTEN, not only on the error. "It returned an
    /// error" would also be satisfied by a client that sent STARTTLS first and
    /// gave up afterwards, which is a different and worse behaviour.
    #[test]
    fn starttls_is_never_sent_to_a_server_that_does_not_advertise_it() {
        let (mut s, tee) = canned_tee(concat!(
            "* OK ready\r\n",
            "* CAPABILITY IMAP4rev1 LOGINDISABLED\r\n",
            "a0001 OK done\r\n",
        ));
        let e = negotiate_starttls(&mut s, "imap.example.test", 143)
            .expect_err("a server without STARTTLS must be refused");
        assert!(
            e.to_string().contains("does not advertise STARTTLS"),
            "got {e}"
        );
        assert!(
            !tee.sent().contains("STARTTLS"),
            "the command must not reach a server that did not offer it: {}",
            tee.sent()
        );
    }

    /// ⚠⚠ The script has NO greeting, and that is the protocol rather than an
    /// oversight: a server does not re-issue one after STARTTLS. A session
    /// built with `Session::connect` here would block until the read timeout
    /// waiting for a line that never comes, which reads as a hung server.
    ///
    /// ❗ And the capability list is re-read unconditionally, so the
    /// post-handshake list is the only one that survives.
    #[test]
    fn after_starttls_reads_no_greeting_and_rereads_capabilities() {
        let s = Session::after_starttls(
            std::io::Cursor::new(
                concat!(
                    "* CAPABILITY IMAP4rev1 QRESYNC CONDSTORE\r\n",
                    "a0001 OK done\r\n",
                )
                .as_bytes()
                .to_vec(),
            ),
            Vec::new(),
        )
        .expect("a session on an already-upgraded connection");
        assert!(
            s.capabilities().has("QRESYNC"),
            "the post-handshake list must be the one that survives"
        );
        assert!(
            !s.capabilities().has("STARTTLS"),
            "nothing from before the handshake may survive"
        );
    }

    const XOAUTH2_B64: &str = "dXNlcj11QGUudGVzdAFhdXRoPUJlYXJlciB0b2sBAQ==";

    /// SASL-IR (RFC 4959): the initial response rides on the command line.
    #[test]
    fn xoauth2_with_sasl_ir_sends_the_credential_on_the_command_line() {
        let (mut s, tee) = canned_tee(concat!(
            "* OK ready\r\n",
            "a0001 OK [CAPABILITY IMAP4rev1 QRESYNC] Logged in\r\n",
        ));
        s.caps = Capabilities::from_iter_str(["SASL-IR".to_string()]);

        s.authenticate_xoauth2("u@e.test", "tok").expect("auth");
        assert!(
            tee.sent()
                .contains(&format!("AUTHENTICATE XOAUTH2 {XOAUTH2_B64}\r\n")),
            "sent: {:?}",
            tee.sent()
        );
        // 04 §2.1: the post-authentication capability list is a different list.
        assert!(s.caps.has("QRESYNC"), "capabilities must be re-read");
    }

    /// ⚠ A server without `SASL-IR` is not hypothetical. The credential then
    /// has to go in the answer to the first challenge instead, and this is the
    /// path where a client that only ever implemented the one-line form fails.
    #[test]
    fn xoauth2_without_sasl_ir_answers_the_first_challenge_with_the_credential() {
        let (mut s, tee) = canned_tee(concat!(
            "* OK ready\r\n",
            "+ \r\n",
            "a0001 OK [CAPABILITY IMAP4rev1] Logged in\r\n",
        ));
        s.caps = Capabilities::from_iter_str(["IMAP4REV1".to_string()]);

        s.authenticate_xoauth2("u@e.test", "tok").expect("auth");
        let sent = tee.sent();
        assert!(
            sent.contains("AUTHENTICATE XOAUTH2\r\n"),
            "the command must carry no initial response: {sent:?}"
        );
        assert!(
            sent.contains(&format!("{XOAUTH2_B64}\r\n")),
            "the credential must answer the challenge: {sent:?}"
        );
    }

    /// ⚠⚠ **THE FAILURE PATH, WHICH IS THE WHOLE REASON THIS IS NOT A ONE-LINE
    /// COMMAND.** A server rejecting the token does not answer `NO`: it sends a
    /// continuation carrying a base64 JSON error and waits for one more line.
    /// A client that stops there leaves the `NO` unread, and the NEXT command
    /// reads it as its own — every response after that is attributed to the
    /// wrong command, and nothing reports a fault.
    #[test]
    fn a_rejected_token_is_answered_with_an_empty_line_and_read_to_its_no() {
        let (mut s, tee) = canned_tee(concat!(
            "* OK ready\r\n",
            // What Gmail actually sends: base64 of {"status":"401",...}
            "+ eyJzdGF0dXMiOiI0MDEifQ==\r\n",
            "a0001 NO Invalid credentials (Failure)\r\n",
        ));
        s.caps = Capabilities::from_iter_str(["SASL-IR".to_string()]);

        let err = s
            .authenticate_xoauth2("u@e.test", "bad")
            .expect_err("a rejected token must be an error");
        assert!(
            matches!(err, crate::Error::No { .. }),
            "expected the tagged NO to be reached, got {err:?}"
        );

        // ⚠ The line that finishes the exchange. Asserted on the BYTES,
        // because no return value can show whether it was sent.
        let sent = tee.sent();
        assert!(
            sent.ends_with("\r\n\r\n"),
            "the challenge must be answered with an EMPTY line: {sent:?}"
        );
    }

    const SELECT_OK: &str = "* OK ready\r\n        * 3 EXISTS\r\n        * OK [UIDVALIDITY 1000] UIDs valid\r\n        * OK [UIDNEXT 4] Predicted next UID\r\n        * OK [HIGHESTMODSEQ 9] Highest\r\n        a0001 OK [READ-WRITE] Select completed\r\n";

    // --- the write senders (slice 2b) -------------------------------------

    fn caps_of(names: &[&str]) -> Capabilities {
        Capabilities::from_iter_str(names.iter().map(|s| s.to_string()))
    }

    // --- the conditional store, RFC 7162 §3.1.3 ---------------------------
    //
    // ⚠⚠ WITHOUT `UNCHANGEDSINCE` EVERY FLAG WRITE IS LAST-WRITER-WINS. Two
    // clients touching one message means whichever spoke second silently
    // discards the other, and neither is told.

    #[test]
    fn a_conditional_store_carries_unchangedsince_when_the_server_can_take_it() {
        let (mut s, tee) =
            canned_tee("* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\na0001 OK done\r\n");
        let refused = s
            .uid_store_flags(&[7], &["\\Seen"], StoreMode::Add, Some(4242))
            .expect("store");
        let sent = tee.sent();
        // ⚠ The modifier goes BEFORE the item, per the grammar: the sequence
        // set, then the parenthesised modifiers, then `+FLAGS`.
        assert!(
            sent.contains("UID STORE 7 (UNCHANGEDSINCE 4242) +FLAGS (\\Seen)"),
            "sent: {sent:?}"
        );
        assert!(refused.is_empty(), "nothing was refused");
    }

    #[test]
    fn a_server_without_condstore_gets_no_modifier() {
        // ❗ NOT a nicety. `UNCHANGEDSINCE` against a server that never
        // advertised CONDSTORE is a syntax error, so sending it regardless
        // would stop flag writes working against everything older rather than
        // making them safer.
        let (mut s, tee) = canned_tee("* OK [CAPABILITY IMAP4rev1] ready\r\na0001 OK done\r\n");
        s.uid_store_flags(&[7], &["\\Seen"], StoreMode::Add, Some(4242))
            .expect("store");
        let sent = tee.sent();
        assert!(!sent.contains("UNCHANGEDSINCE"), "sent: {sent:?}");
        assert!(
            sent.contains("UID STORE 7 +FLAGS (\\Seen)"),
            "sent: {sent:?}"
        );
    }

    #[test]
    fn a_refused_conditional_store_comes_back_as_ok_with_the_refused_uids() {
        // ❗❗ THE SHAPE THE WHOLE EXTENSION TURNS ON. A conditional store that
        // changed nothing is a SUCCESSFUL command — the server understood it,
        // ran it, and the condition did not hold — so it answers
        // `OK [MODIFIED 7]`, never `NO`. A caller that reads the OK and stops
        // has performed a silent lost update.
        let (mut s, _tee) = canned_tee(
            "* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\n\
             a0001 OK [MODIFIED 7] Conditional STORE failed\r\n",
        );
        let refused = s
            .uid_store_flags(&[7], &["\\Seen"], StoreMode::Add, Some(1))
            .expect("a refusal is not an error");
        assert!(
            refused.contains(7),
            "uid 7 must be reported refused: {refused:?}"
        );
    }

    #[test]
    fn a_modified_set_with_several_uids_is_read_whole() {
        // ⚠ A range, because `MODIFIED` carries a sequence set and reading only
        // the first element would report one conflict where there were four.
        let (mut s, _tee) = canned_tee(
            "* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\n\
             a0001 OK [MODIFIED 7,9:11] Conditional STORE failed\r\n",
        );
        let refused = s
            .uid_store_flags(&[7, 9, 10, 11], &["\\Seen"], StoreMode::Add, Some(1))
            .expect("store");
        for uid in [7, 9, 10, 11] {
            assert!(refused.contains(uid), "uid {uid} missing from {refused:?}");
        }
    }

    #[test]
    fn condstore_reports_whether_the_condition_could_be_checked_at_all() {
        // ⚠ An empty refusal set means "nothing was refused", NOT "the
        // condition held" — on a server without CONDSTORE it was never asked.
        // Conflating the two is the lost update again, one level up.
        let (s, _t) = canned_tee("* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\n");
        assert!(s.condstore());
        let (s, _t) = canned_tee("* OK [CAPABILITY IMAP4rev1] ready\r\n");
        assert!(!s.condstore());
    }

    #[test]
    fn uid_store_sends_a_coalesced_set_and_keeps_the_flag_echo() {
        let (mut s, tee) = canned_tee("* OK ready\r\na0001 OK done\r\n");
        s.uid_store_flags(&[1, 2, 3, 9], &["\\Seen"], StoreMode::Add, None)
            .expect("store");
        let sent = tee.sent();
        assert!(
            sent.contains("UID STORE 1:3,9 +FLAGS (\\Seen)"),
            "sent: {sent:?}"
        );
        // ⚠ NOT `.SILENT`: the untagged FETCH carrying the resulting flags is
        // the only way to see what the message actually ended up with.
        assert!(!sent.contains("SILENT"), "sent: {sent:?}");
    }

    #[test]
    fn an_empty_uid_set_sends_no_command_at_all() {
        // ⚠ `UID STORE  +FLAGS ()` is a syntax error. A queue that coalesced
        // its way down to nothing must not provoke one.
        let (mut s, tee) = canned_tee("* OK ready\r\n");
        s.uid_store_flags(&[], &["\\Seen"], StoreMode::Add, None)
            .expect("store");
        assert_eq!(s.uid_copy(&[], "X").expect("copy"), None);
        s.uid_expunge(&[]).expect("expunge");
        assert_eq!(s.uid_move(&[], "X").expect("move"), None);
        assert_eq!(tee.sent(), "", "nothing may go on the wire");
    }

    #[test]
    fn uid_copy_encodes_the_destination_and_reads_copyuid() {
        let (mut s, tee) =
            canned_tee("* OK ready\r\na0001 OK [COPYUID 42 1:2 8:9] Copy completed\r\n");
        let got = s.uid_copy(&[1, 2], "Ren\u{e9}").expect("copy");
        assert!(
            tee.sent().contains("UID COPY 1:2 \"Ren&AOk-\""),
            "sent: {:?}",
            tee.sent()
        );
        assert_eq!(
            got,
            Some(CopyUid {
                uidvalidity: 42,
                from: "1:2".into(),
                to: "8:9".into()
            })
        );
    }

    #[test]
    fn a_server_without_uidplus_returns_no_ids_rather_than_inventing_them() {
        // ⚠ `Option` is the whole point: success with no ids is a real answer,
        // and this is where the queue's idempotency either works or does not.
        let (mut s, _tee) = canned_tee("* OK ready\r\na0001 OK Copy completed\r\n");
        assert_eq!(s.uid_copy(&[1], "Sent").expect("copy"), None);
    }

    #[test]
    fn uid_expunge_without_uidplus_refuses_and_sends_nothing() {
        // ❗❗ THE ROW THAT MATTERS. Plain EXPUNGE would remove every \Deleted
        // message in the mailbox, including another client's. It is not a
        // fallback, so there is none.
        let (mut s, tee) = canned_tee("* OK ready\r\n");
        s.caps = caps_of(&["IMAP4rev1"]);
        let e = s.uid_expunge(&[5]).expect_err("must refuse");
        assert!(
            matches!(
                e,
                Error::Unsupported {
                    capability: "UIDPLUS",
                    ..
                }
            ),
            "got {e:?}"
        );
        assert_eq!(tee.sent(), "", "nothing may reach the wire");
    }

    #[test]
    fn uid_expunge_with_uidplus_sends_the_targeted_form() {
        let (mut s, tee) = canned_tee("* OK ready\r\na0001 OK done\r\n");
        s.caps = caps_of(&["IMAP4rev1", "UIDPLUS"]);
        s.uid_expunge(&[5, 6]).expect("expunge");
        assert!(
            tee.sent().contains("UID EXPUNGE 5:6"),
            "sent: {:?}",
            tee.sent()
        );
    }

    #[test]
    fn uid_move_uses_the_atomic_command_when_the_server_has_one() {
        let (mut s, tee) = canned_tee("* OK ready\r\na0001 OK [COPYUID 7 3 11] Move completed\r\n");
        s.caps = caps_of(&["IMAP4rev1", "MOVE"]);
        let got = s.uid_move(&[3], "Archive").expect("move");
        let sent = tee.sent();
        assert!(sent.contains("UID MOVE 3 \"Archive\""), "sent: {sent:?}");
        assert!(
            !sent.contains("UID COPY"),
            "one command, not three: {sent:?}"
        );
        assert_eq!(got.map(|c| c.to), Some("11".to_string()));
    }

    #[test]
    fn the_move_fallback_is_copy_then_delete_then_expunge_in_that_order() {
        // ⚠ Not atomic. A crash between the copy and the expunge leaves the
        // message in BOTH mailboxes — survivable only because the durable queue
        // replays and COPYUID says the copy already landed.
        let (mut s, tee) = canned_tee(concat!(
            "* OK ready\r\n",
            "a0001 OK [COPYUID 7 3 11] Copy completed\r\n",
            "a0002 OK Store completed\r\n",
            "a0003 OK Expunge completed\r\n",
        ));
        s.caps = caps_of(&["IMAP4rev1", "UIDPLUS"]);
        let got = s.uid_move(&[3], "Archive").expect("move");
        let sent = tee.sent();
        let copy = sent.find("UID COPY").expect("a copy");
        let store = sent.find("UID STORE").expect("a store");
        let expunge = sent.find("UID EXPUNGE").expect("an expunge");
        assert!(copy < store && store < expunge, "order wrong: {sent:?}");
        assert!(sent.contains("+FLAGS (\\Deleted)"), "sent: {sent:?}");
        // ⚠ The COPYUID from the copy survives the other two commands — it is
        // what lets a replay know the copy already landed.
        assert_eq!(got.map(|c| c.to), Some("11".to_string()));
    }

    #[test]
    fn a_move_with_neither_capability_refuses_before_it_copies_anything() {
        // ❗ Checked BEFORE the copy: a server that cannot finish the sequence
        // must not leave a duplicate behind on its way to failing.
        let (mut s, tee) = canned_tee("* OK ready\r\n");
        s.caps = caps_of(&["IMAP4rev1"]);
        let e = s.uid_move(&[3], "Archive").expect_err("must refuse");
        assert!(matches!(e, Error::Unsupported { .. }), "got {e:?}");
        assert_eq!(tee.sent(), "", "no copy may have happened");
    }

    #[test]
    fn append_sends_a_synchronising_literal_and_reads_appenduid() {
        let (mut s, tee) = canned_tee(concat!(
            "* OK ready\r\n",
            "+ Ready for literal data\r\n",
            "a0001 OK [APPENDUID 38505 3955] Append completed\r\n",
        ));
        let got = s
            .append("Sent", &["\\Seen"], b"Subject: x\r\n\r\nbody\r\n".to_vec())
            .expect("append");
        let sent = tee.sent();
        assert!(
            // ⚠ 20, counted rather than guessed: the first draft of this test
            // asserted 24 and the implementation was right.
            sent.contains("APPEND \"Sent\" (\\Seen) {20}\r\n"),
            "the head must declare the literal length: {sent:?}"
        );
        assert!(
            sent.contains("Subject: x"),
            "the payload must follow: {sent:?}"
        );
        assert_eq!(
            got,
            Some(AppendUid {
                uidvalidity: 38505,
                uids: "3955".into()
            })
        );
    }

    #[test]
    fn append_omits_the_flag_list_entirely_when_there_are_no_flags() {
        let (mut s, tee) = canned_tee(concat!("* OK ready\r\n", "+ go\r\n", "a0001 OK done\r\n",));
        s.append("Drafts", &[], b"x".to_vec()).expect("append");
        let sent = tee.sent();
        assert!(sent.contains("APPEND \"Drafts\" {1}"), "sent: {sent:?}");
        assert!(
            !sent.contains("()"),
            "an empty list is not the same as none: {sent:?}"
        );
    }

    #[test]
    fn create_encodes_a_user_supplied_name() {
        // ⚠ The one command whose mailbox name never came from a LIST, which is
        // what makes the encoding load-bearing rather than merely correct.
        let (mut s, tee) = canned_tee("* OK ready\r\na0001 OK done\r\n");
        s.create_mailbox("Caf\u{e9}").expect("create");
        assert!(
            tee.sent().contains("CREATE \"Caf&AOk-\""),
            "sent: {:?}",
            tee.sent()
        );
    }

    #[test]
    fn select_sends_a_non_ascii_mailbox_as_modified_utf7_not_raw_utf8() {
        // ❗❗ THIS WAS A LIVE DEFECT UNTIL 2026-09-04, on the READ path, and it
        // predates the write slice that found it. `SELECT` quoted the name and
        // did nothing else, so a non-ASCII mailbox went out as raw UTF-8 inside
        // quotes — which no server not in `UTF8=ACCEPT` mode reads as that name.
        // ⚠ Invisible on `INBOX`: the two encodings agree on pure ASCII, so
        // every ASCII mailbox worked perfectly while the first folder with an
        // accent in it reported "no such mailbox" about a folder the user can
        // see in another client.
        let (mut s, tee) = canned_tee(SELECT_OK);
        s.select("Ren\u{e9}", None).expect("select");
        let sent = tee.sent();
        assert!(
            sent.contains("SELECT \"Ren&AOk-\""),
            "must be modified UTF-7 on the wire, sent: {sent:?}"
        );
        assert!(
            !sent.contains("Ren\u{e9}"),
            "the raw UTF-8 name must NOT reach the wire, sent: {sent:?}"
        );
    }

    #[test]
    fn a_mailbox_name_is_quoted_and_encoded_while_a_credential_is_only_quoted() {
        // ⚠ `LOGIN` shares `quote()` with the mailbox path and MUST NOT share
        // the mutf7 half: a username is not a mailbox name, and encoding one
        // would corrupt any non-ASCII password into something the server never
        // set. This is the distinction `encode_mailbox` exists to keep.
        assert_eq!(encode_mailbox("Ren\u{e9}", false), "\"Ren&AOk-\"");
        assert_eq!(quote("Ren\u{e9}"), "\"Ren\u{e9}\"");
        // ⚠ And with UTF8=ACCEPT the name goes as UTF-8, still quoted.
        assert_eq!(encode_mailbox("Ren\u{e9}", true), "\"Ren\u{e9}\"");
    }

    #[test]
    fn a_uidvalidity_change_is_a_reset_and_an_unchanged_one_is_not() {
        // ⚠⚠ THE ONLY SILENT FAILURE IN THIS CRATE. Every other fault is a
        // parse error or an I/O error. A missed UIDVALIDITY change is a
        // correct server, a well-formed response, and every stored UID quietly
        // naming a different message — 04 §2.3 step 2.
        let prior_same = MailboxState {
            uidvalidity: 1000,
            uidnext: 4,
            highest_modseq: Some(9),
            known: UidSet::parse("1:3"),
        };
        let prior_different = MailboxState {
            uidvalidity: 999,
            ..prior_same.clone()
        };

        let r = canned(SELECT_OK).select("INBOX", Some(&prior_same));
        assert!(!r.expect("select").reset, "same UIDVALIDITY is not a reset");

        let r = canned(SELECT_OK).select("INBOX", Some(&prior_different));
        assert!(r.expect("select").reset, "a changed UIDVALIDITY IS a reset");

        // No prior state is also a reset: nothing local means anything.
        let r = canned(SELECT_OK).select("INBOX", None);
        assert!(r.expect("select").reset, "a first select IS a reset");
    }

    fn prior() -> MailboxState {
        MailboxState {
            uidvalidity: 1000,
            uidnext: 4,
            highest_modseq: Some(9),
            known: UidSet::parse("1:3"),
        }
    }

    /// ⚠⚠ **`ENABLE`d, not advertised.** A server may list QRESYNC in its
    /// capabilities and decline to enable it, and `select` carries QRESYNC
    /// parameters only in the enabled case — so a tier chosen from the
    /// capability list claims a fast path the very next command does not take.
    /// The pass then succeeds, `vanished` is empty, and the mailbox drifts with
    /// nothing anywhere saying so.
    #[test]
    fn qresync_advertised_but_not_enabled_falls_to_the_condstore_tier() {
        let mut s = canned(SELECT_OK);
        s.caps = Capabilities::from_iter_str(["QRESYNC".to_string(), "CONDSTORE".to_string()]);
        let select = SelectResult {
            reset: false,
            ..Default::default()
        };

        let r = s.reconcile_for(&select, Some(&prior()));
        assert_eq!(r.flag_source, FlagSource::Condstore);
        assert_eq!(
            r.vanished_source,
            VanishedSource::UidScanDeferred,
            "only QRESYNC reports VANISHED"
        );

        s.enabled.push("QRESYNC".to_string());
        let r = s.reconcile_for(&select, Some(&prior()));
        assert_eq!(r.flag_source, FlagSource::Qresync);
        assert_eq!(r.vanished_source, VanishedSource::Qresync);
    }

    /// ⚠⚠ CONDSTORE gives flags and says NOTHING about deletions. Deriving one
    /// tier from the other would make a CONDSTORE-only server look as though it
    /// had reported "nothing was expunged" on every pass.
    #[test]
    fn a_server_with_neither_extension_says_so_rather_than_reporting_nothing() {
        let mut s = canned(SELECT_OK);
        s.caps = Capabilities::from_iter_str(["IMAP4REV1".to_string()]);
        let select = SelectResult {
            reset: false,
            ..Default::default()
        };

        let r = s.reconcile_for(&select, Some(&prior()));
        assert_eq!(r.flag_source, FlagSource::Unavailable);
        // ⚠ NOT `Unavailable`: a deletion can still be found here by 04 §2.3's
        // scan, so before the caller has been asked the honest report is
        // "nobody looked", not "nothing can look".
        assert_eq!(r.vanished_source, VanishedSource::UidScanDeferred);
    }

    /// CONDSTORE needs a modseq to change *since*. Without one there is no
    /// delta to ask for, and asking `CHANGEDSINCE 1` every pass would refetch
    /// every flag in the mailbox on every poll.
    #[test]
    fn condstore_without_a_stored_modseq_is_not_a_tier() {
        let mut s = canned(SELECT_OK);
        s.caps = Capabilities::from_iter_str(["CONDSTORE".to_string()]);
        let select = SelectResult {
            reset: false,
            ..Default::default()
        };
        let no_modseq = MailboxState {
            highest_modseq: None,
            ..prior()
        };

        assert_eq!(
            s.reconcile_for(&select, Some(&no_modseq)).flag_source,
            FlagSource::Unavailable
        );
    }

    /// ⚠ A first sync is not "no extensions". Every message in the pass is
    /// new, so its flags arrived with it — reporting `Unavailable` here would
    /// tell a caller the mailbox was drifting on the one pass where it cannot
    /// be.
    #[test]
    fn a_reset_reports_first_sync_rather_than_unavailable() {
        let mut s = canned(SELECT_OK);
        s.caps = Capabilities::from_iter_str(["IMAP4REV1".to_string()]);
        let select = SelectResult {
            reset: true,
            ..Default::default()
        };

        let r = s.reconcile_for(&select, None);
        assert_eq!(r.flag_source, FlagSource::FirstSync);
        assert_eq!(r.vanished_source, VanishedSource::FirstSync);
    }

    /// ⚠⚠ A `FETCH` carrying `FLAGS` with no `UID` names a SEQUENCE NUMBER,
    /// which is a different message the moment anything before it is expunged.
    /// Dropped on the wire side so no store-side caller can key on `seq`.
    #[test]
    fn a_flag_update_with_no_uid_is_dropped_before_a_caller_sees_it() {
        // SELECT volunteers two FETCHes; only one carries a UID.
        let script = concat!(
            "* OK ready\r\n",
            "* 3 EXISTS\r\n",
            "* 1 FETCH (FLAGS (\\Seen))\r\n",
            "* 2 FETCH (UID 2 FLAGS (\\Seen))\r\n",
            "* OK [UIDVALIDITY 1000] UIDs valid\r\n",
            "* OK [UIDNEXT 4] Predicted next UID\r\n",
            "* OK [HIGHESTMODSEQ 9] Highest\r\n",
            "a0001 OK [READ-WRITE] Select completed\r\n",
            // new_uids: nothing above uidnext.
            "a0002 OK SEARCH completed\r\n",
        );
        let mut s = canned(script);
        s.caps = Capabilities::from_iter_str(["QRESYNC".to_string()]);
        s.enabled.push("QRESYNC".to_string());

        let pass = s
            .sync_mailbox(
                "INBOX",
                Some(&prior()),
                crate::FetchLimits::default(),
                crate::DeletionCheck::Volunteered,
            )
            .expect("sync");
        assert_eq!(
            pass.select.flag_updates.len(),
            2,
            "the raw wire fact keeps both"
        );
        assert_eq!(pass.flag_changes.len(), 1, "the applicable one keeps one");
        assert_eq!(pass.flag_changes[0].uid, Some(2));
        assert_eq!(pass.reconcile.flag_source, FlagSource::Qresync);
    }

    /// ⚠⚠ THE CEILING THIS LIFTS, AS A TEST. A `* SEARCH` answer writes every
    /// UID out in full, so a large mailbox answers in one line over
    /// `max_line`. Measured 2026-08-31: seeding worked at 12,500 messages and
    /// failed at 12,800 — docs/spike/uid-search-line-limit-2026-08-31-s27.log.
    #[test]
    fn a_server_advertising_esearch_is_asked_for_a_range_set() {
        let script = concat!(
            "* OK ready\r\n",
            "* ESEARCH (TAG \"a0001\") UID ALL 1:4,9\r\n",
            "a0001 OK Search completed\r\n",
        );
        let (mut s, tee) = canned_tee(script);
        s.caps = Capabilities::from_iter_str(["ESEARCH".to_string()]);

        assert_eq!(s.all_uids().expect("search"), vec![1, 2, 3, 4, 9]);
        assert!(
            tee.sent().contains("UID SEARCH RETURN (ALL) ALL"),
            "the client did not ask for a range set: {}",
            tee.sent()
        );
    }

    /// ⚠⚠ THE RESIDUE, COVERED. A server without ESEARCH cannot summarise, so
    /// the ceiling is still there for it — unless the question is asked in
    /// windows. This drives a mailbox whose `UIDNEXT` is 9,000 with no
    /// extension advertised and requires the client to ask three times.
    ///
    /// ⚠ The bound comes from the server's own SELECT. Without one there is no
    /// bound, and the single unwindowed query is still what runs — which is
    /// what `a_server_without_esearch_still_gets_the_plain_search` above pins,
    /// and why that test does not select a mailbox.
    #[test]
    fn a_server_without_esearch_is_asked_in_windows_over_a_large_mailbox() {
        let script = concat!(
            "* OK ready\r\n",
            "* 8999 EXISTS\r\n",
            "* OK [UIDVALIDITY 1000] UIDs valid\r\n",
            "* OK [UIDNEXT 9000] Predicted next UID\r\n",
            "a0001 OK [READ-WRITE] Select completed\r\n",
            "* SEARCH 1 2 3\r\n",
            "a0002 OK Search completed\r\n",
            "* SEARCH 4001 4002\r\n",
            "a0003 OK Search completed\r\n",
            "* SEARCH 8500\r\n",
            "a0004 OK Search completed\r\n",
        );
        let (mut s, tee) = canned_tee(script);
        s.caps = Capabilities::from_iter_str(["IMAP4rev1".to_string()]);
        s.select("INBOX", None).expect("select");

        assert_eq!(
            s.all_uids().expect("search"),
            vec![1, 2, 3, 4001, 4002, 8500],
            "the windows' results must be unioned, not the last one kept"
        );
        let sent = tee.sent();
        for want in [
            "UID SEARCH UID 1:4000",
            "UID SEARCH UID 4001:8000",
            "UID SEARCH UID 8001:8999",
        ] {
            assert!(sent.contains(want), "missing window `{want}`:\n{sent}");
        }
        // ⚠ And it must not ALSO ask the unwindowed question, which is the
        // line the server could not answer in the first place.
        assert!(
            !sent.contains("UID SEARCH ALL"),
            "the unwindowed search was sent as well:\n{sent}"
        );
    }

    /// ⚠ A mailbox small enough to answer in one line is still asked once. The
    /// windowing is for the case that could not work, not a new default —
    /// 50 round trips where 1 would do is its own defect.
    #[test]
    fn a_small_mailbox_is_still_one_question() {
        let script = concat!(
            "* OK ready\r\n",
            "* 3 EXISTS\r\n",
            "* OK [UIDVALIDITY 1000] UIDs valid\r\n",
            "* OK [UIDNEXT 4] Predicted next UID\r\n",
            "a0001 OK [READ-WRITE] Select completed\r\n",
            "* SEARCH 1 2 3\r\n",
            "a0002 OK Search completed\r\n",
        );
        let (mut s, tee) = canned_tee(script);
        s.caps = Capabilities::from_iter_str(["IMAP4rev1".to_string()]);
        s.select("INBOX", None).expect("select");
        assert_eq!(s.all_uids().expect("search"), vec![1, 2, 3]);
        assert!(
            tee.sent().contains("UID SEARCH ALL"),
            "a small mailbox should still be one plain search: {}",
            tee.sent()
        );
    }

    /// ❗ And the gate is not politeness. `RETURN (ALL)` sent to a server that
    /// does not advertise ESEARCH is a SYNTAX ERROR, not a graceful
    /// degradation, so a client that always sent it would break every server
    /// without the extension.
    #[test]
    fn a_server_without_esearch_still_gets_the_plain_search() {
        let script = concat!(
            "* OK ready\r\n",
            "* SEARCH 1 2 3\r\n",
            "a0001 OK Search completed\r\n",
        );
        let (mut s, tee) = canned_tee(script);
        s.caps = Capabilities::from_iter_str(["IMAP4rev1".to_string()]);

        assert_eq!(s.all_uids().expect("search"), vec![1, 2, 3]);
        assert!(
            !tee.sent().contains("RETURN"),
            "RETURN (ALL) was sent to a server that never advertised it: {}",
            tee.sent()
        );
    }

    /// A server may advertise the extension and still answer in the old form.
    /// Reading that costs one match arm and turns a compliant-enough server
    /// into a working one.
    #[test]
    fn an_esearch_server_answering_in_the_old_form_is_still_understood() {
        let script = concat!(
            "* OK ready\r\n",
            "* SEARCH 7 8\r\n",
            "a0001 OK Search completed\r\n",
        );
        let (mut s, _tee) = canned_tee(script);
        s.caps = Capabilities::from_iter_str(["ESEARCH".to_string()]);
        assert_eq!(s.all_uids().expect("search"), vec![7, 8]);
    }

    /// The empty mailbox, through the extension: RFC 4731 omits ALL, and that
    /// must read as "no matches" rather than as a missing response.
    #[test]
    fn an_esearch_with_no_matches_is_an_empty_result_not_an_error() {
        let script = concat!(
            "* OK ready\r\n",
            "* ESEARCH (TAG \"a0001\") UID\r\n",
            "a0001 OK Search completed\r\n",
        );
        let (mut s, _tee) = canned_tee(script);
        s.caps = Capabilities::from_iter_str(["ESEARCH".to_string()]);
        assert!(s.all_uids().expect("search").is_empty());
    }

    /// A non-QRESYNC server: SELECT, the new-UID search, then the scan.
    fn scan_script(exists: u32, found: &str) -> String {
        format!(
            concat!(
                "* OK ready\r\n",
                "* {} EXISTS\r\n",
                "* OK [UIDVALIDITY 1000] UIDs valid\r\n",
                "* OK [UIDNEXT 4] Predicted next UID\r\n",
                "a0001 OK [READ-WRITE] Select completed\r\n",
                "a0002 OK SEARCH completed\r\n",
                "* SEARCH {}\r\n",
                "a0003 OK SEARCH completed\r\n",
            ),
            exists, found
        )
    }

    /// ⚠ 04 §2.3's fallback, end to end: the known set is 1:3, the server lists
    /// 1 and 3, so UID 2 is gone.
    #[test]
    fn a_uid_scan_finds_what_vanished_without_qresync() {
        let mut s = canned(&scan_script(2, "1 3"));
        s.caps = Capabilities::from_iter_str(["IMAP4REV1".to_string()]);

        let pass = s
            .sync_mailbox(
                "INBOX",
                Some(&prior()),
                crate::FetchLimits::default(),
                DeletionCheck::FullScan,
            )
            .expect("sync");

        assert_eq!(pass.reconcile.vanished_source, VanishedSource::UidScan);
        assert_eq!(
            pass.vanished.to_imap(),
            "2",
            "UID 2 is the one the server lost"
        );
        assert!(
            pass.select.vanished.is_empty(),
            "the raw wire fact stays empty — no VANISHED was ever sent"
        );
        // ⚠ And the known-set must drop it, or the store and this struct
        // disagree about the same mailbox.
        assert_eq!(
            pass.next_state.known.to_imap(),
            "1,3",
            "the known set must drop a scanned-away UID"
        );
    }

    /// ⚠⚠ **THE GUARD, WHICH IS THE WHOLE RISK OF THE SCAN.** The output is
    /// "every UID we have that the server did not list", so a SEARCH response
    /// that was truncated, misparsed or answered for the wrong mailbox turns
    /// directly into *unfile most of the mailbox* — no error, no exception, and
    /// nothing re-fetches afterwards because the UIDs are below `uidnext`.
    /// EXISTS is what makes that detectable.
    #[test]
    fn a_short_scan_result_is_refused_rather_than_treated_as_deletions() {
        // The server says two messages exist and then lists one.
        let mut s = canned(&scan_script(2, "1"));
        s.caps = Capabilities::from_iter_str(["IMAP4REV1".to_string()]);

        let pass = s
            .sync_mailbox(
                "INBOX",
                Some(&prior()),
                crate::FetchLimits::default(),
                DeletionCheck::FullScan,
            )
            .expect("sync");

        assert!(
            pass.vanished.is_empty(),
            "a short SEARCH must unfile nothing, got {}",
            pass.vanished.to_imap()
        );
        assert_eq!(
            pass.reconcile.vanished_source,
            VanishedSource::Unavailable,
            "and it must say it could not tell, not that nothing was expunged"
        );
        assert_eq!(
            pass.next_state.known.to_imap(),
            "1:3",
            "the known set must survive a refused scan intact"
        );
    }

    /// ⚠ Mail can arrive between SELECT and SEARCH, so MORE UIDs than EXISTS is
    /// ordinary and must not be refused. The guard is one-sided on purpose:
    /// only the short direction can destroy anything.
    #[test]
    fn a_scan_that_finds_more_than_exists_is_ordinary_not_a_refusal() {
        let mut s = canned(&scan_script(2, "1 2 3 4"));
        s.caps = Capabilities::from_iter_str(["IMAP4REV1".to_string()]);

        let pass = s
            .sync_mailbox(
                "INBOX",
                Some(&prior()),
                crate::FetchLimits::default(),
                DeletionCheck::FullScan,
            )
            .expect("sync");

        assert_eq!(
            pass.reconcile.vanished_source,
            VanishedSource::UidScan,
            "more UIDs than EXISTS is ordinary and must not be refused"
        );
        assert!(pass.vanished.is_empty(), "nothing we hold went missing");
    }

    /// ⚠⚠ The caller owns the rate limit, so declining must be REPORTABLE.
    /// `UidScanDeferred` says "nobody looked", which is recoverable by looking;
    /// `Unavailable` says "we looked and cannot trust the answer", which is
    /// not. A caller that stamped a 15-minute rate limit against the second
    /// would switch off the only thing that could notice a bad server.
    #[test]
    fn declining_the_scan_is_reported_as_deferred_not_as_unavailable() {
        let mut s = canned(&scan_script(2, "1 3"));
        s.caps = Capabilities::from_iter_str(["IMAP4REV1".to_string()]);

        let pass = s
            .sync_mailbox(
                "INBOX",
                Some(&prior()),
                crate::FetchLimits::default(),
                DeletionCheck::Volunteered,
            )
            .expect("sync");

        assert_eq!(
            pass.reconcile.vanished_source,
            VanishedSource::UidScanDeferred,
            "declining must read as nobody looked"
        );
        assert!(pass.vanished.is_empty());
    }

    #[test]
    fn a_uid_set_round_trips_through_imap_syntax() {
        for s in ["1", "1:3", "1:3,7", "1:3,7,9:11", "5,4,3"] {
            let set = UidSet::parse(s);
            assert!(!set.is_empty(), "{s} parsed to nothing");
            let again = UidSet::parse(&set.to_imap());
            assert_eq!(set, again, "{s} did not survive a round trip");
        }
        assert_eq!(UidSet::parse("1:3,7,9:11").to_imap(), "1:3,7,9:11");
        assert_eq!(UidSet::parse("5,4,3").to_imap(), "3:5");
    }

    #[test]
    fn a_wide_range_is_never_expanded() {
        // ⚠⚠ THE MEMORY-EXHAUSTION CASE, and it is four bytes on the wire.
        // `* VANISHED (EARLIER) 1:4294967295` is a legal response — a server
        // need not be malicious to send it, only to have had a large mailbox
        // emptied. Expanding on receipt is 16 GB of u32.
        let huge = UidSet::parse("1:4294967295");
        assert!(huge.contains(1));
        assert!(huge.contains(4_000_000_000));

        // ⚠ The refusal is asserted on a MODEST range and with `is_none()`,
        // and both of those are lessons rather than taste.
        //
        // Asserting it on `huge` means that when the bound is removed — which
        // is exactly what `perturb-imap.sh` P28 does — the test allocates
        // 16 GB and takes the machine with it. A control that has to wreck the
        // host to fire is not one anybody runs twice.
        //
        // ⚠⚠ And `assert_eq!(…, None)` PRINTS THE VALUE IT GOT. The first
        // version used a 1e8 range and `assert_eq!`, so the perturbed run
        // dumped a hundred million integers into the harness's output — the
        // control fired correctly and the harness then failed to find its own
        // expected message in 400 MB of numbers, scoring a working control as
        // RED, WRONG REASON.
        assert!(
            UidSet::parse("1:1000000").expand(100_000).is_none(),
            "expand must REFUSE rather than allocate"
        );
        // And a modest set still expands.
        assert_eq!(UidSet::parse("1:3").expand(100), Some(vec![1, 2, 3]));
    }

    #[test]
    fn a_star_range_is_open_ended_rather_than_zero() {
        // `9:*` means "9 to the end". Parsing `*` as 0 would make the range
        // 0:9 — which contains UIDs it must not.
        let s = UidSet::parse("9:*");
        assert!(s.contains(9));
        assert!(s.contains(u32::MAX));
        assert!(!s.contains(8), "9:* must not contain 8");
    }

    #[test]
    fn one_malformed_element_does_not_lose_the_rest() {
        // A long VANISHED set with one bad element should still deliver the
        // deletions it named correctly.
        let s = UidSet::parse("1:3,notanumber,7");
        assert!(s.contains(2) && s.contains(7));
    }

    #[test]
    fn adjacent_uids_collapse_into_one_range() {
        assert_eq!(UidSet::from_uids(&[1, 2, 3, 7]).to_imap(), "1:3,7");
        assert_eq!(UidSet::from_uids(&[3, 1, 2, 2]).to_imap(), "1:3");
        assert_eq!(UidSet::from_uids(&[]).to_imap(), "");
    }

    #[test]
    fn a_mailbox_name_cannot_break_out_of_its_quotes() {
        // ⚠ Not cosmetic. Mailbox names come from the SERVER, so a name
        // containing `"` would end the string early and turn the rest into
        // command syntax — command injection driven by a hostile server.
        assert_eq!(quote("INBOX"), "\"INBOX\"");
        assert_eq!(quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote(r"a\b"), r#""a\\b""#);
        let evil = quote(r#"x" DELETE "INBOX"#);
        assert_eq!(evil, r#""x\" DELETE \"INBOX""#);
        // Exactly two unescaped quotes: the ones this function added.
        let unescaped = evil
            .char_indices()
            .filter(|&(i, c)| c == '"' && (i == 0 || evil.as_bytes()[i - 1] != b'\\'))
            .count();
        assert_eq!(unescaped, 2, "quoting did not contain the name: {evil}");
    }
}
