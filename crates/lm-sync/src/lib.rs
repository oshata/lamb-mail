//! The writer path — [02 §7](../../../docs/02-architecture.md#7-data-flow-a-message-arrives)
//! steps 4 to 6.
//!
//! `lm-imap` fetched bytes. `lm-mime` can parse them. `lm-ingest` can store
//! them. **Nothing joined the three**, and that was the gap every session since
//! the store landed has ended by naming. This crate is the join.
//!
//! ```text
//!   SyncPass ──▶ parse_message ──▶ from_mime ──▶ ingest ──▶ thread_messages
//!   (lm-imap)      (lm-mime)      (lm-ingest)  (lm-ingest)   (lm-ingest)
//! ```
//!
//! # What this crate is, and is not yet
//!
//! 02 §3 gives `lm-sync` the scheduler, the offline write queue and conflict
//! resolution; 02 §8 specifies the priority queue, the token bucket and the
//! circuit breaker.
//!
//! ⚠ **This block said "None of that is here" until 2026-08-20, with
//! `pub mod schedule;` nine lines below it.** 02 §8's decisions — the
//! five-level queue with coalescing, the per-account token bucket and the
//! circuit breaker — landed in session 10 and are in [`schedule`]. The claim
//! was true when written and nobody re-read it when the module arrived, which
//! is the exact shape of every defect session 10 found.
//!
//! ⚠ **And it said the decisions had no loop until 2026-08-20**, which was
//! true for exactly as long as it took to write [`engine`]. The scheduler now
//! has one: [`engine::Engine`] polls on `sync_policy.interval_secs`, sleeps on
//! the breaker's backoff, coalesces, and owns cancellation and shutdown. It
//! runs on a plain OS thread and takes no runtime — see that module for the
//! three panics that rules out.
//!
//! ⚠ **And it said conflict resolution was absent until 2026-08-20**, which
//! was the third module header in this tree to outlive its own claim. FR-2.8's
//! flag half — *"server wins for flags on divergence"* — is in [`reconcile`],
//! together with 04 §2.3's `VANISHED` handling. The half that is still absent
//! is the one that needs a LOCAL change to conflict with, which is the offline
//! write queue below.
//!
//! **Still genuinely absent** — each verifiable by `grep` in this crate rather
//! than by trusting this sentence: 02 §8's offline write queue (nothing pushes
//! [`schedule::Priority::Outbound`]), an IDLE loop (nothing calls
//! [`driver::ImapConnection::idle`]), and `login1` sleep/wake (no
//! `PrepareForSleep` anywhere).
//!
//! # The two conversions nobody else can do
//!
//! Joining three crates that deliberately do not know about each other means
//! this one owns the translations between them, and both are places to be wrong
//! quietly.
//!
//! **`INTERNALDATE` to epoch seconds.** IMAP's date-time is its own format —
//! `"19-Aug-2026 18:16:10 +0000"` — and it is *not* an RFC 5322 date, so
//! `lm-mime`'s parser does not apply. ⚠ It matters more than a display detail:
//! `date_received` is what the message list sorts by, and 04 §2.3 makes it the
//! **server's** clock precisely so that a sender cannot choose where their mail
//! appears by lying in `Date:`.
//!
//! **IMAP flag names to 06 §3.2's bitfield.** ⚠ The bit order exists in exactly
//! one place — a comment in 06 §3.2 — and one bit is load-bearing beyond it:
//! `idx_msg_unread` is `WHERE (flags & 1) = 0`, so **bit 0 is `\Seen`** and
//! moving it silently breaks every unread count in the application. The
//! constants below are the first code to name any of them.

#![forbid(unsafe_code)]

use lm_imap::{FetchedBody, MessageSummary, SyncPass};
pub mod account;
pub mod driver;
pub mod engine;
pub mod mailbox;
/// 04 §2.1's per-account connection pool.
pub mod pool;
pub mod reconcile;
pub mod reset;
pub mod schedule;
pub mod setup;
pub mod watch;

pub use account::{Account, AccountError, AccountState, Loaded, Security, SyncPolicy};

use lm_ingest::{Delivery, IngestError, Ingestor, RemoteId};
use rusqlite::Connection;

pub mod flags {
    //! 06 §3.2's `flags` bitfield: *"seen, answered, flagged, draft, deleted,
    //! forwarded"*.
    //!
    //! ⚠ **Bit 0 is pinned by an index, not by taste.** 06 §3.2 defines
    //! `idx_msg_unread` as `WHERE (flags & 1) = 0`, so `SEEN` must be 1.
    //! The rest follow the order the schema comment lists them in — which is
    //! the only statement of that order anywhere, and is now also here.
    pub const SEEN: i64 = 1 << 0;
    pub const ANSWERED: i64 = 1 << 1;
    pub const FLAGGED: i64 = 1 << 2;
    pub const DRAFT: i64 = 1 << 3;
    pub const DELETED: i64 = 1 << 4;
    pub const FORWARDED: i64 = 1 << 5;

    /// Map IMAP flag names onto the bitfield.
    ///
    /// ⚠ Unknown flags — keywords like `$Junk`, or a server's own `\Recent` —
    /// are ignored rather than refused. A server may define any keyword it
    /// likes, and failing on one would make an ordinary mailbox unsyncable.
    /// ⚠ `\Recent` is deliberately NOT mapped: it is a per-session property,
    /// not a property of the message, and storing it would make it permanent.
    pub fn from_imap(names: &[String]) -> i64 {
        let mut out = 0;
        for n in names {
            out |= match n.to_ascii_lowercase().as_str() {
                "\\seen" => SEEN,
                "\\answered" => ANSWERED,
                "\\flagged" => FLAGGED,
                "\\draft" => DRAFT,
                "\\deleted" => DELETED,
                "$forwarded" | "\\forwarded" => FORWARDED,
                _ => 0,
            };
        }
        out
    }
}

/// What one applied pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Row ids of messages written, in the order they were fetched.
    pub message_ids: Vec<i64>,
    /// Messages the pass carried but could not store, with the reason.
    ///
    /// ⚠ Kept rather than counted. "3 of 5 stored" is not actionable; "UID 7
    /// had no body" is.
    pub skipped: Vec<Skipped>,
    /// Threads touched, from `thread_messages`.
    pub threads_written: usize,
    /// Messages re-filed onto a row that was already stored, rather than
    /// downloaded again — 04 §2.3 step 2. ⚠ Only ever non-empty after a reset.
    pub relinked: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub uid: Option<u32>,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// No UID in the FETCH, so nothing stable to key on.
    NoUid,
    /// The body pass returned nothing whole.
    ///
    /// ⚠ Expected for large messages today, not an error: 04 §2.4's selective
    /// fetch returns parts, and `lm_ingest::from_mime` parses a whole RFC822
    /// document. See the note on [`apply`].
    NoWholeBody,
    /// No `INTERNALDATE`, so `date_received` would have to be invented.
    NoInternalDate,
}

/// Errors from applying a pass.
#[derive(Debug)]
pub enum SyncError {
    Ingest(IngestError),
    Sqlite(rusqlite::Error),
    /// The store's own plumbing failed — the writer thread is gone, or a read
    /// was cancelled.
    ///
    /// ⚠ Distinct from [`SyncError::Sqlite`] on purpose: a dead writer is not a
    /// SQL error and is not the server's fault, so
    /// [`driver::DriverError::is_server_fault`] must keep answering `false` for
    /// it. Collapsing the two would let a shutting-down application trip an
    /// account into a fifteen-minute backoff on the way out.
    ///
    /// A `String` rather than `lm_store::StoreError` because this crate does
    /// not depend on `lm-store` — see [`driver::StoreAccess`].
    Store(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::Ingest(e) => write!(f, "ingest: {e}"),
            SyncError::Sqlite(e) => write!(f, "sqlite: {e}"),
            SyncError::Store(e) => write!(f, "store: {e}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<IngestError> for SyncError {
    fn from(e: IngestError) -> Self {
        SyncError::Ingest(e)
    }
}
impl From<rusqlite::Error> for SyncError {
    fn from(e: rusqlite::Error) -> Self {
        SyncError::Sqlite(e)
    }
}

/// Parse an IMAP `INTERNALDATE` into epoch seconds.
///
/// `"19-Aug-2026 18:16:10 +0000"`, with the day optionally space-padded.
///
/// ⚠ Not an RFC 5322 date, so `lm-mime`'s parser does not apply — the month is
/// in the same place but the day is `dd-Mon-yyyy` rather than `dd Mon yyyy` and
/// there is no weekday. Reusing the wrong parser here fails on every message,
/// which is at least loud; writing one that *almost* works is the quiet
/// version.
pub fn parse_internaldate(raw: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(raw).ok()?.trim().trim_matches('"');
    let (date, rest) = s.split_once(' ')?;
    let (time, zone) = rest.trim_start().split_once(' ')?;

    let mut dp = date.split('-');
    let day: i64 = dp.next()?.trim().parse().ok()?;
    let mon = dp.next()?;
    let year: i64 = dp.next()?.parse().ok()?;

    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let month = MONTHS
        .iter()
        .position(|m| m.eq_ignore_ascii_case(mon))
        .map(|i| i as i64 + 1)?;

    let mut tp = time.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let minute: i64 = tp.next()?.parse().ok()?;
    let second: i64 = tp.next().unwrap_or("0").parse().ok()?;

    // ±hhmm, applied as an offset FROM UTC, so it is subtracted.
    let zone = zone.trim();
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    let digits: String = zone.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return None;
    }
    let zh: i64 = digits[..2].parse().ok()?;
    let zm: i64 = digits[2..4].parse().ok()?;
    let offset = sign * (zh * 3600 + zm * 60);

    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Days since 1970-01-01 from a proleptic Gregorian date.
///
/// Howard Hinnant's algorithm. ⚠ Written out rather than approximated: the
/// obvious `(year - 1970) * 365 + leaps` formulations are wrong across century
/// boundaries, and a `date_received` that is wrong by a day sorts the message
/// into the wrong place in the list with nothing to indicate it.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Store everything a [`SyncPass`] fetched, then thread it.
///
/// ⚠⚠ **A reset is the caller's to act on, and this function does not do it.**
/// When [`lm_imap::SelectResult::reset`] is set, 04 §2.3 step 2 requires the
/// mailbox's local rows to be dropped *first*. Doing it here would need this
/// crate to decide what "drop" means for messages in several mailboxes, which
/// is a deletion policy rather than a sync step. Applying a reset pass without
/// clearing first inserts a second copy of every message.
///
/// ⚠ **No upsert.** Re-syncing the same UID inserts again. `lm-ingest` has no
/// upsert and says so; the semantics need `message_remote_ids` to mean
/// something across passes.
/// ⚠ This used to end "…which needs the scheduler that does not exist yet".
/// The scheduler exists ([`schedule`], and [`driver`] drives it), so that
/// excuse has expired.
/// ~~**the upsert is now simply missing**, and a second sync of the same
/// mailbox will duplicate every message it sees.~~
/// ✅❗ **CORRECTED 2026-08-29 BY MEASURING IT, AND THE SENTENCE WAS TOO BROAD.**
/// A second sync does not duplicate: an incremental pass only fetches UIDs at
/// or above the stored `uid_next`, so it never re-sees one. Two cases were run
/// rather than reasoned about:
/// - **First sync, interrupted:** the retry is a RESET pass, because
///   `uidvalidity` was never saved, and [`reset::Dedupe::AfterReset`] relinks.
///   Already safe. Measured: `status=ResetAndResynced relinked=[1,2,3,4]`.
/// - **Incremental, interrupted:** the messages were committed and `uid_next`
///   was not, so the engine's retry re-fetched them and stored them again.
///   Measured: `status=Incremental stored=[5,6,7,8] before=4 after=8`.
///
/// ❗ So the defect was **atomicity, not idempotence**, and it is fixed in
/// [`driver::apply_pass`], which now runs the whole pass in one transaction. An
/// upsert would have hidden a half-applied pass rather than preventing one.
/// ⚠ This function is still not idempotent, which is why the note stays: a
/// caller that applies the same pass twice ON PURPOSE gets two copies. Inside
/// the driver nothing can any more.
///
/// ⚠ `blobs` is **not** optional, deliberately. An `Option` here would give
/// every caller a way to store messages whose bodies were silently dropped —
/// rows that look complete, a `body_state` of `full`, and nothing on disk. The
/// only honest signature is one where writing a message means writing its body.
pub fn apply(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    account_id: i64,
    mailbox_id: i64,
    pass: &SyncPass,
    now: i64,
    dedupe: reset::Dedupe,
) -> Result<Applied, SyncError> {
    let ingestor = Ingestor::from_store(conn)?;
    let mut out = Applied::default();
    let mut batch = Vec::new();

    for (summary, body) in pass.summaries.iter().zip(pass.bodies.iter()) {
        // ⚠⚠ 04 §2.3 step 2's *"preserving message bodies keyed by Message-ID"*,
        // and it happens HERE — before the body is looked at — because that is
        // the only place where skipping it saves anything.
        // ⚠ RESET-ONLY. On an incremental pass every UID is new, so a matching
        // triple means a genuinely duplicated delivery the user is entitled to
        // see twice. See `reset::Dedupe`.
        if dedupe == reset::Dedupe::AfterReset {
            if let (Some(uid), Some(date)) = (
                summary.uid,
                summary
                    .internal_date
                    .as_deref()
                    .and_then(parse_internaldate),
            ) {
                // ⚠ `Envelope::message_id` is raw wire BYTES, and a
                // non-UTF-8 one simply does not match — which is the safe
                // direction: the message is stored fresh.
                // ⚠⚠ UNWRAPPED WITH `lm-ingest`'S OWN FUNCTION. The store holds
                // `message_id_hdr` without angle brackets and the envelope
                // carries the wire form WITH them, so a comparison of the two
                // raw values matches NOTHING — every message re-downloads and
                // the optimisation silently never happens. Caught by
                // `the_same_envelopes_after_a_reset_relink_instead_of_
                // duplicating`, which asserted the re-link count rather than
                // just the row count; a duplicate check alone would have passed.
                let mid_owned = summary
                    .envelope
                    .as_ref()
                    .and_then(|e| e.message_id.as_deref())
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .map(lm_ingest::unwrap_msgid);
                let mid = mid_owned.as_deref();
                let size = summary.size.unwrap_or(0) as i64;
                if let Some(existing) = reset::find_existing(conn, account_id, mid, date, size)? {
                    reset::relink(conn, existing, mailbox_id, uid, date)?;
                    out.relinked.push(existing);
                    continue;
                }
            }
        }
        match prepare(summary, body, account_id, mailbox_id) {
            Ok((raw, delivery)) => {
                let msg = lm_mime::parse_message(&raw, lm_mime::Limits::default());
                let mut m = lm_ingest::from_mime(&raw, &msg, delivery, 1 << 20);
                // ⚠ ORDER: blobs to disk BEFORE the rows that name them. A blob
                // with no row is garbage 06 §1's sweep collects 24 hours later;
                // a row with no blob is a body that cannot be rendered and no
                // error anywhere. Only one of those is recoverable.
                lm_ingest::store_bodies(
                    blobs,
                    &raw,
                    &msg,
                    &mut m,
                    // 06 §3.2's "if retained". Retained here because there is
                    // no transport to re-fetch from and because S/MIME and PGP
                    // verify over the exact original bytes — see RawRetention.
                    lm_ingest::RawRetention::Retain,
                    1 << 20,
                )?;
                batch.push(m);
            }
            Err(reason) => out.skipped.push(Skipped {
                uid: summary.uid,
                reason,
            }),
        }
    }

    out.message_ids = ingestor.ingest(conn, &batch, now)?;

    // 04 §5, and 02 §7 step 5. ⚠ Threading is run over the CLOSURE of what was
    // just written, not over the batch: a reply whose parent is already stored
    // has to be able to join that parent's thread, and a batch-only view cannot
    // see it.
    let closure = lm_ingest::threading_closure(conn, &out.message_ids)?;
    out.threads_written = lm_ingest::thread_messages(conn, &closure)?;

    Ok(out)
}

fn prepare(
    summary: &MessageSummary,
    body: &FetchedBody,
    account_id: i64,
    mailbox_id: i64,
) -> Result<(Vec<u8>, Delivery), SkipReason> {
    let uid = summary.uid.ok_or(SkipReason::NoUid)?;
    let raw = body.whole.clone().ok_or(SkipReason::NoWholeBody)?;
    let date_received = summary
        .internal_date
        .as_deref()
        .and_then(parse_internaldate)
        .ok_or(SkipReason::NoInternalDate)?;

    Ok((
        raw,
        Delivery {
            account_id,
            mailbox_ids: vec![mailbox_id],
            date_received,
            remote_ids: vec![RemoteId {
                mailbox_id,
                uid: Some(uid as i64),
                remote_id: None,
            }],
            // 04 §5 rule 4: only when the server is authoritative, which needs
            // X-GM-THRID or a JMAP threadId. Neither is fetched yet, so local
            // threading decides.
            thread_id: None,
            flags: flags::from_imap(&summary.flags),
            flag_colours: 0,
        },
    ))
}
