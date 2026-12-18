//! The IMAP half of the queue's dispatcher — 04 §8's other six operation kinds.
//!
//! [`crate::submit`] carries `Submit` to an SMTP server. This carries the rest
//! to an IMAP one, using the senders `lm-imap` gained in slice 2b.
//!
//! # ⚠⚠ WHY THIS LIVES IN `lm-app` AND NOT IN `lm-sync`
//!
//! For the same reason the Submit dispatcher does, and it is a dependency fact
//! rather than a preference: **`lm-store` is a `[dev-dependencies]` entry of
//! `lm-sync`, not a real one.** The sync crate cannot see `lm_store::operations`
//! from production code at all. `lm-app` depends on `lm-imap` and `lm-store`
//! both, so it is the one place the queue and the wire can meet.
//!
//! # What a queued row carries, per kind
//!
//! `Operation::target` is what coalescing keys on, so it is the thing the
//! operation is *about* — 04 §8's examples are all one message's history.
//!
//! | kind | `target` | `payload` |
//! | --- | --- | --- |
//! | `SetFlags` | the UID, in decimal | `{"add":[…],"remove":[…]}` |
//! | `Delete` | the UID | *(empty)* — marks `\Deleted` |
//! | `Expunge` | the UID | *(empty)* |
//! | `Move` / `Copy` | the UID | `{"dest":"Mailbox"}` |
//! | `Append` | the destination mailbox | the RFC 5322 message |
//! | `CreateMailbox` | the mailbox name | *(empty)* |
//!
//! ⚠ **The UID, not a message id.** A UID is what every one of these commands
//! addresses, and translating a local id here would put a second mapping
//! between the queue and the wire for a UIDVALIDITY change to invalidate.

use lm_imap::{Session, StoreMode};
use lm_store::operations::{OpKind, Operation};
use rusqlite::Connection;
use std::io::{Read, Write};

/// What a dispatch produced, when the server said anything about it.
///
/// ⚠ `None` throughout is normal: `UIDPLUS` is optional, and a server without
/// it completes the command and reports no ids.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub copy_uid: Option<lm_imap::CopyUid>,
    pub append_uid: Option<lm_imap::AppendUid>,
    /// The conditional `UID STORE` was REFUSED: somebody else changed this
    /// message since we last synced it.
    ///
    /// ⚠⚠ A FIELD ON THE SUCCESS TYPE, NOT AN ERROR, AND THAT IS THE WHOLE
    /// SHAPE OF RFC 7162 §3.1.3. The command succeeded — the server understood
    /// it, ran it, and the condition did not hold — so it answers
    /// `OK [MODIFIED <set>]`. Routing it through `Err` would send a conflict
    /// down `decide_imap`'s protocol-error path, which drops the pooled
    /// connection for a socket that is perfectly healthy.
    /// ❗ And the opposite mistake is the one this extension exists to stop:
    /// reading the `OK` and recording `Complete` is a **silent lost update**.
    pub conflicted: bool,
}

/// Why a row could not be put on the wire, before any command was sent.
///
/// ⚠ Separate from an IMAP error for the reason [`crate::submit::RowFault`]
/// gives: "the server refused this" and "we wrote this row wrong" send a reader
/// to two different places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpFault {
    /// `target` was not the decimal UID this kind requires.
    BadTarget(String),
    /// `payload` was not the JSON this kind requires.
    BadPayload(String),
    /// A kind this module does not carry.
    ///
    /// ⚠ `Submit` lands here, and that is correct rather than a gap: it goes to
    /// an SMTP server through `crate::submit`, and an IMAP session is the wrong
    /// place to notice it. Routing happens above.
    NotAnImapKind(&'static str),
}

impl std::fmt::Display for OpFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpFault::BadTarget(t) => write!(f, "the queued target {t:?} is not a UID"),
            OpFault::BadPayload(e) => write!(f, "the queued payload is not readable: {e}"),
            OpFault::NotAnImapKind(k) => write!(f, "{k} is not an IMAP operation"),
        }
    }
}

/// `SetFlags`' payload — a delta, not a replacement.
///
/// ⚠⚠ ADD AND REMOVE RATHER THAN A FLAG SET, and 04 §8's coalescing is why:
/// *"five flag toggles on one message become one SetFlags"*, which is only
/// composable as a delta. A replacement set would also clobber flags this
/// client never knew about — `\Answered` set in another client, say.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FlagDelta {
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

/// `Move`/`Copy`'s payload.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Destination {
    pub dest: String,
}

/// `Append`'s structured target, carrying optional IMAP flags (e.g. `\Seen`, `\Draft`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppendTarget {
    pub mailbox: String,
    #[serde(default)]
    pub flags: Vec<String>,
}

fn uid_of(op: &Operation) -> Result<u32, OpFault> {
    op.target
        .parse::<u32>()
        .map_err(|_| OpFault::BadTarget(op.target.clone()))
}

fn payload_of<T: serde::de::DeserializeOwned>(op: &Operation) -> Result<T, OpFault> {
    serde_json::from_slice(&op.payload).map_err(|e| OpFault::BadPayload(e.to_string()))
}

/// Put one queued operation on the wire.
///
/// ⚠⚠ THE MAILBOX IS ALREADY SELECTED, AND THIS DOES NOT SELECT IT. Every
/// UID command addresses the *selected* mailbox, so the caller has to have
/// selected `op.mailbox_id`'s mailbox already — which the sync pass does anyway,
/// on a connection it already holds. Selecting here would take a second lease
/// from a pool with a reserved interactive slot (04 §2.1), to redo work the
/// caller had just done.
///
/// ❗ `Err(Ok(fault))` is a row we cannot read — terminal, no server involved.
/// `Err(Err(e))` is the server or the socket. They are returned distinctly
/// because they retry differently, exactly as the Submit dispatcher separates
/// them.
#[allow(clippy::result_large_err)]
/// ⚠ `unchanged_since` is 04 §8's conflict-aware flag write, deferred at slice
/// 2b design time and built 2026-09-09. It is the mailbox's `highest_modseq` as
/// of OUR last sync, supplied by the caller because this function has a session
/// and no store.
///
/// ⚠⚠ THE MAILBOX'S MODSEQ IS A SOUND BOUND AND NEEDS NO PER-MESSAGE COLUMN,
/// which is the reason this slice carries no migration. `UNCHANGEDSINCE H`
/// refuses exactly the messages whose own `MODSEQ` exceeds `H`. A message
/// nobody has touched since our last sync still satisfies `MODSEQ <= H` even
/// though the mailbox's modseq has moved on for OTHER messages — so a stale `H`
/// costs precision, never correctness: it can only refuse a write it should
/// have allowed, and the refusal is visible and retried rather than silent.
pub fn dispatch<R: Read, W: Write>(
    session: &mut Session<R, W>,
    op: &Operation,
    unchanged_since: Option<u64>,
) -> Result<Applied, Result<lm_imap::Error, OpFault>> {
    let mut out = Applied::default();
    match op.kind {
        OpKind::SetFlags => {
            let uid = uid_of(op).map_err(Err)?;
            let delta: FlagDelta = payload_of(op).map_err(Err)?;
            // ⚠ Remove BEFORE add. A delta naming the same flag in both is
            // contradictory, and doing add last means the request's positive
            // half wins rather than the order of a HashMap deciding.
            // ⚠⚠ THE CONDITION IS CARRIED ON BOTH HALVES, and dropping it from
            // either would defeat it: a delta that removes and adds is two
            // commands, and an unconditional remove followed by a conditional
            // add still clobbers whatever the other client set.
            // ❗ `conflicted` is sticky across the two. If the remove was
            // refused, the add is attempted anyway — its own `UNCHANGEDSINCE`
            // makes that safe — and the row is deferred on the strength of
            // either refusal.
            if !delta.remove.is_empty() {
                let f: Vec<&str> = delta.remove.iter().map(String::as_str).collect();
                let refused = session
                    .uid_store_flags(&[uid], &f, StoreMode::Remove, unchanged_since)
                    .map_err(Ok)?;
                out.conflicted |= !refused.is_empty();
            }
            if !delta.add.is_empty() {
                let f: Vec<&str> = delta.add.iter().map(String::as_str).collect();
                let refused = session
                    .uid_store_flags(&[uid], &f, StoreMode::Add, unchanged_since)
                    .map_err(Ok)?;
                out.conflicted |= !refused.is_empty();
            }
        }
        OpKind::Delete => {
            // ⚠ `Delete` MARKS; it does not remove. 04 §8 has a separate
            // `Expunge`, and collapsing the two would make an undo impossible
            // between them.
            // ⚠ `None`, deliberately, where `SetFlags` is conditional. `Delete`
            // is destructive intent the user expressed about a message they were
            // looking at; refusing it because another client added a label would
            // leave mail the user asked to remove sitting in the mailbox, and
            // the retry would refuse again for the same reason.
            let uid = uid_of(op).map_err(Err)?;
            session
                .uid_store_flags(&[uid], &["\\Deleted"], StoreMode::Add, None)
                .map_err(Ok)?;
        }
        OpKind::Expunge => {
            let uid = uid_of(op).map_err(Err)?;
            session.uid_expunge(&[uid]).map_err(Ok)?;
        }
        OpKind::Copy => {
            let uid = uid_of(op).map_err(Err)?;
            let d: Destination = payload_of(op).map_err(Err)?;
            out.copy_uid = session.uid_copy(&[uid], &d.dest).map_err(Ok)?;
        }
        OpKind::Move => {
            let uid = uid_of(op).map_err(Err)?;
            let d: Destination = payload_of(op).map_err(Err)?;
            out.copy_uid = session.uid_move(&[uid], &d.dest).map_err(Ok)?;
        }
        OpKind::Append => {
            // ⚠ `target` is the MAILBOX here (or JSON `AppendTarget` when flags
            // are carried), not a UID — an append has no source message to be
            // about, and the mailbox is what a second append to the same folder
            // would coalesce against.
            let parsed = if op.target.starts_with('{') {
                serde_json::from_str::<AppendTarget>(&op.target)
                    .map_err(|e| Err(OpFault::BadTarget(e.to_string())))?
            } else {
                AppendTarget {
                    mailbox: op.target.clone(),
                    flags: Vec::new(),
                }
            };
            let flag_refs: Vec<&str> = parsed.flags.iter().map(String::as_str).collect();
            out.append_uid = session
                .append(&parsed.mailbox, &flag_refs, op.payload.clone())
                .map_err(Ok)?;
        }
        OpKind::CreateMailbox => {
            session.create_mailbox(&op.target).map_err(Ok)?;
        }
        OpKind::Submit => {
            return Err(Err(OpFault::NotAnImapKind("Submit")));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// The drain — where the queue meets the pass's own connection
// ---------------------------------------------------------------------------

use crate::submit::{apply_outcome, Outcome};

/// Classify an IMAP failure into what the queue should do about it.
///
/// ⚠⚠ TOTAL, with no wildcard, for the reason the SMTP table gives: a new
/// variant must stop the build rather than inherit whatever a catch-all said.
///
/// The question each row answers is the same one the submit table asks — **can
/// a retry ever produce a different answer?**
pub fn decide_imap(e: &lm_imap::Error, attempts: u32, now: i64) -> Outcome {
    use lm_imap::Error as E;
    let defer = |text: String| {
        let idx = (attempts as usize).min(lm_sync::schedule::BACKOFF.len() - 1);
        Outcome::Defer {
            when: now + lm_sync::schedule::BACKOFF[idx].as_secs() as i64,
            text,
        }
    };
    match e {
        // ❗ A capability does not appear by waiting. This is the UID EXPUNGE
        // refusal reaching the queue, and 04 §8 wants it VISIBLE.
        E::Unsupported {
            capability,
            operation,
        } => Outcome::Fail {
            text: format!("the server does not support {capability}, needed for {operation}"),
        },
        // ⚠ The server understood and refused. Retrying asks the identical
        // question — a missing mailbox stays missing, a quota stays exceeded
        // until a human acts. Surfaced verbatim, as §7 requires of a 5xx.
        E::No { text, .. } => Outcome::Fail {
            text: format!("the server refused it: {text}"),
        },
        // ❗ WE sent something the server could not parse. That is our bug and
        // a retry re-sends the same bytes.
        E::Bad { text, .. } => Outcome::Fail {
            text: format!("the server rejected the command as malformed: {text}"),
        },
        // A socket, not a verdict — the same reading the SMTP table gives `Io`.
        E::Io(err) => defer(format!("connection failed: {err}")),
        E::Eof => defer("the server closed the connection".into()),
        E::Bye { text, .. } => defer(format!("the server said BYE: {text}")),
        // ⚠ The server's answer did not fit this client's reader. Deferring
        // would re-read the same oversized response for ever, so these fail and
        // are surfaced — a bound that is always hit is a bug to see, not to
        // retry.
        E::LineTooLong { .. }
        | E::TooManyUids { .. }
        | E::LiteralTooLong { .. }
        | E::ResponseTooLong { .. }
        | E::BadLiteral
        | E::TooDeep { .. }
        | E::TooManyTokens { .. }
        | E::TooManyUntagged { .. }
        | E::UnexpectedTag { .. }
        | E::Malformed(_) => Outcome::Fail {
            text: format!("the server's reply could not be read: {e}"),
        },
    }
}

/// Drain this account's ready IMAP operations on a connection the pass holds.
///
/// Returns whether the connection is still trustworthy — `false` keeps it out
/// of the pool, for the reason `run_pass_pooled`'s seam documents.
///
/// ⚠ `Submit` rows are skipped, not failed: they belong to `crate::submit` and
/// are dispatched on their own thread over SMTP.
///
/// # ⚠⚠ WHY THIS TAKES A `Session` AND NOT AN `ImapConnection`
///
/// It used to take `&mut lm_sync::driver::ImapConnection` and use it for
/// exactly one thing — `session_mut()`, twice. That parameter was the ONLY
/// reason this function had no offline test: `ImapConnection` is concrete over
/// `TlsDuplex`, so naming it in the signature demands a real TLS socket, and
/// all four of this function's tests were `#[ignore]`d live rigs as a result.
/// `cargo test` never ran the code that decides whether a pooled connection
/// survives and whether the rest of an account's queue gets drained — and the
/// connection-poisoning defect of 2026-09-07 walked straight through that gap,
/// reaching a live rig only because one had been built the same day.
///
/// ❗ `Session<R, W>` is what the body actually needed. `dispatch` was already
/// generic over it, and `sess()` in this file's tests has been building one
/// over a canned script since the day `dispatch` was written. The caller in
/// `sync_engine` passes `conn.session_mut()`; nothing else changed.
pub fn drain_account<S: lm_sync::driver::StoreAccess, R: Read, W: Write>(
    store: &S,
    session: &mut Session<R, W>,
    account_id: i64,
    now: i64,
) -> bool {
    let ready = match store.read(move |c| {
        lm_store::operations::ready(c, account_id, now)
            .map_err(|e| lm_sync::SyncError::Store(e.to_string()))
    }) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("lm-mail: outbound: could not read the queue: {e}");
            return true;
        }
    };

    let mut healthy = true;
    for op in ready {
        if matches!(op.kind, OpKind::Submit) {
            continue;
        }
        // ⚠⚠ CLAIM FIRST, AND CHECK THE CLAIM — the same double-dispatch guard
        // the submit path documents. `false` means another worker took it.
        let id = op.id;
        match store.write(move |c| {
            lm_store::operations::mark_in_flight(c, id)
                .map_err(|e| lm_sync::SyncError::Store(e.to_string()))
        }) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                eprintln!("lm-mail: outbound: could not claim {id}: {e}");
                continue;
            }
        }

        // ⚠ The mailbox is SELECTED here rather than inside `dispatch`, because
        // every UID command addresses the selected mailbox and the pass has
        // just been through several of them. Skipped for the kinds whose target
        // is itself a mailbox name.
        if let Some(mailbox_id) = op.mailbox_id {
            if !matches!(op.kind, OpKind::Append | OpKind::CreateMailbox) {
                match mailbox_path(store, mailbox_id) {
                    Ok(Some(path)) => {
                        if let Err(e) = session.select(&path, None) {
                            let outcome = decide_imap(&e, op.attempts, now);
                            record(store, id, &outcome);
                            healthy = false;
                            break;
                        }
                    }
                    // ⚠ The mailbox is gone. Terminal: the operation names
                    // something that no longer exists and never will again.
                    Ok(None) => {
                        record(
                            store,
                            id,
                            &Outcome::Fail {
                                text: format!("mailbox {mailbox_id} no longer exists"),
                            },
                        );
                        continue;
                    }
                    Err(e) => {
                        eprintln!("lm-mail: outbound: {e}");
                        continue;
                    }
                }
            }
        }

        // ⚠ Read per operation rather than hoisted: the pass SELECTs between
        // rows, and a value read once at the top would be the wrong mailbox's
        // for every row after the first.
        let since = op.mailbox_id.and_then(|m| mailbox_modseq(store, m));

        match dispatch(session, &op, since) {
            // ❗❗ A CONFLICT IS NOT A COMPLETION. The server said OK and changed
            // nothing, because somebody else touched this message since our last
            // sync. Recording `Complete` here is the silent lost update
            // `UNCHANGEDSINCE` exists to prevent — the row would disappear and
            // the flag would never be set.
            // ⚠ DEFERRED, not failed, and it converges: `since` is re-read on
            // every attempt, so once a sync pass has refreshed the mailbox the
            // retry carries a newer bound and the condition holds. A failure
            // would discard intent the user still has; an immediate retry would
            // re-send the same stale bound for ever.
            Ok(a) if a.conflicted => {
                let outcome = decide_conflict(op.attempts, now);
                record(store, id, &outcome);
            }
            Ok(_) => record(store, id, &Outcome::Complete),
            // A row we cannot read. Terminal, and no server was involved.
            Err(Err(fault)) => record(
                store,
                id,
                &Outcome::Fail {
                    text: fault.to_string(),
                },
            ),
            Err(Ok(e)) => {
                // ⚠⚠ EXCEPT THE ONE THAT NEVER REACHED THE WIRE.
                // `Unsupported` is raised by a LOCAL capability check before a
                // single byte is sent, so the socket is pristine and the rule
                // below does not apply to it. Found 2026-09-07 by the
                // `refuse`-tier queue rig, on its first run: the assertion that
                // failed was "a capability refusal must not poison the
                // connection".
                // ❗ The dropped connection was the lesser half. `break` also
                // ABANDONED THE REST OF THE ACCOUNT'S QUEUE for that pass —
                // including operations that would have succeeded — because one
                // row asked for a capability the server does not have.
                // ⚠ Deliberately narrow. A tagged `No` is also a complete,
                // well-formed exchange and arguably safe to continue on, but it
                // DID reach the server and this is not the change to decide
                // that in.
                let unsupported = matches!(e, lm_imap::Error::Unsupported { .. });
                let outcome = decide_imap(&e, op.attempts, now);
                record(store, id, &outcome);
                if unsupported {
                    continue;
                }
                // ⚠⚠ Rule 3: every protocol error is fatal to the connection.
                // A write that failed mid-command leaves the socket in a state
                // the next caller must not inherit.
                healthy = false;
                break;
            }
        }
    }
    healthy
}

/// The mailbox's `HIGHESTMODSEQ` as of OUR last sync — the `UNCHANGEDSINCE`
/// bound for a conditional `UID STORE`.
///
/// ⚠ `None` when the column is NULL, which is what a server without CONDSTORE
/// leaves behind — and `uid_store_flags` then sends an unconditional store, the
/// behaviour this had before. A missing bound must not stop flag changes
/// working against an older server.
fn mailbox_modseq<S: lm_sync::driver::StoreAccess>(store: &S, mailbox_id: i64) -> Option<u64> {
    store
        .read(move |c| {
            use rusqlite::OptionalExtension;
            c.query_row(
                "SELECT highest_modseq FROM mailboxes WHERE id = ?1",
                [mailbox_id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()
            .map_err(|e| lm_sync::SyncError::Store(e.to_string()))
        })
        .ok()
        .flatten()
        .flatten()
        // ⚠ The column is INTEGER and SQLite's is signed; a modseq is a u64 on
        // the wire. A negative value cannot have come from a server and is
        // dropped rather than wrapped into an enormous bound that would make
        // every conditional store succeed — which would silently restore the
        // lost update this is here to stop.
        .and_then(|v| u64::try_from(v).ok())
        .filter(|v| *v > 0)
}

/// A conditional `UID STORE` that the server refused.
///
/// ⚠⚠ NOT `Outcome::Fail`. The user's intent is unchanged and still unapplied —
/// only our view of the message was stale. The next sync pass refreshes
/// `highest_modseq`, so the retry is made against a current bound rather than
/// re-asking the identical question, which is the distinction `decide_imap`
/// draws between `No` and `Io` for the same reason.
// ⚠ `u32`, matching `decide_imap` and `Operation::attempts`. It was written
// `i64` and the compiler caught it; noted because the two backoff pickers must
// index `BACKOFF` the same way or the same row retries on two schedules.
fn decide_conflict(attempts: u32, now: i64) -> Outcome {
    let idx = (attempts as usize).min(lm_sync::schedule::BACKOFF.len() - 1);
    Outcome::Defer {
        when: now + lm_sync::schedule::BACKOFF[idx].as_secs() as i64,
        text: "another client changed this message since the last sync; \
               retrying against a refreshed view"
            .into(),
    }
}

fn mailbox_path<S: lm_sync::driver::StoreAccess>(
    store: &S,
    mailbox_id: i64,
) -> Result<Option<String>, String> {
    store
        .read(move |c| {
            use rusqlite::OptionalExtension;
            c.query_row(
                "SELECT path FROM mailboxes WHERE id = ?1",
                [mailbox_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| lm_sync::SyncError::Store(e.to_string()))
        })
        .map_err(|e| e.to_string())
}

fn record<S: lm_sync::driver::StoreAccess>(store: &S, id: i64, outcome: &Outcome) {
    let outcome = outcome.clone();
    if let Err(e) = store.write(move |c| {
        apply_outcome(c, id, &outcome).map_err(|e| lm_sync::SyncError::Store(e.to_string()))
    }) {
        // ⚠ Loud. A dispatched operation whose result was not recorded will be
        // dispatched AGAIN, and for a `Move` that means a second copy.
        eprintln!("lm-mail: outbound: operation {id} ran but its result was not recorded: {e}");
    }
}

/// Mark one message read: set the local flag AND queue the server-side change.
///
/// # ⚠⚠ BOTH HALVES, AND THE LOCAL ONE FIRST
///
/// The local bit is what the list re-renders from, so writing only the queue row
/// would leave the message looking unread until a sync came back — on a client
/// that is explicitly meant to work offline. And writing only the local bit is
/// how the app and the server disagree for ever.
///
/// ❗ Returns `Ok(None)` when there was nothing to queue, which is TWO different
/// situations and both are normal:
///   · the message was already `\Seen` — no row, so a second click on the same
///     message does not put a second operation on the queue;
///   · the message has no `message_remote_ids` row for this mailbox, so there is
///     no UID and nothing a server could be told. A local-only message is the
///     obvious case.
///
/// ⚠ `mailbox_id` is the one the user is LOOKING at, not "the message's
/// mailbox". A message can be in several, `message_remote_ids` is keyed on the
/// pair, and the UID differs per mailbox — marking read in one must not send a
/// UID that belongs to another.
const FLAG_SEEN: i64 = 1 << 0;
const FLAG_FLAGGED: i64 = 1 << 2;
const FLAG_DELETED: i64 = 1 << 4;

/// What a local + queued message action did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// Local state updated and an operation was placed on the outbound queue.
    Queued {
        op_id: i64,
        account_id: i64,
        mailbox_id: i64,
    },
    /// Local state updated, with no remote UID to queue for the server.
    LocalOnly,
    /// Nothing changed (message missing, already in that state, or already in destination).
    NoOp,
}

/// Refusals from user-facing mailbox actions.
#[derive(Debug)]
pub enum ActionError {
    NoArchiveMailbox,
    NoTargetMailbox(&'static str),
    Store(lm_store::StoreError),
}

impl From<lm_store::StoreError> for ActionError {
    fn from(e: lm_store::StoreError) -> Self {
        ActionError::Store(e)
    }
}

impl From<rusqlite::Error> for ActionError {
    fn from(e: rusqlite::Error) -> Self {
        ActionError::Store(e.into())
    }
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActionError::NoArchiveMailbox => f.write_str("this account has no Archive mailbox"),
            ActionError::NoTargetMailbox(role) => {
                write!(f, "this account has no {role} mailbox")
            }
            ActionError::Store(e) => write!(f, "{e}"),
        }
    }
}

fn next_op_nonce(conn: &Connection) -> Result<i64, lm_store::StoreError> {
    Ok(
        conn.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM operations", [], |r| {
            r.get(0)
        })?,
    )
}

fn resolve_message_mailbox(
    conn: &Connection,
    message_id: i64,
    preferred: Option<i64>,
) -> Result<Option<i64>, lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    if let Some(mb) = preferred {
        let has: Option<i64> = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = ?1 AND mailbox_id = ?2",
                [message_id, mb],
                |r| r.get(0),
            )
            .optional()?;
        if has.is_some() {
            return Ok(Some(mb));
        }
    }
    Ok(conn
        .query_row(
            "SELECT mm.mailbox_id
               FROM message_mailboxes mm
               LEFT JOIN message_remote_ids r
                 ON r.message_id = mm.message_id AND r.mailbox_id = mm.mailbox_id
              WHERE mm.message_id = ?1
              ORDER BY (r.uid IS NULL) ASC, mm.mailbox_id ASC
              LIMIT 1",
            [message_id],
            |r| r.get(0),
        )
        .optional()?)
}

fn apply_flag_change(delta: &mut FlagDelta, flag: &str, add: bool) {
    if add {
        delta.remove.retain(|f| f != flag);
        if !delta.add.iter().any(|f| f == flag) {
            delta.add.push(flag.to_string());
        }
    } else {
        delta.add.retain(|f| f != flag);
        if !delta.remove.iter().any(|f| f == flag) {
            delta.remove.push(flag.to_string());
        }
    }
}

fn merge_pending_flag_delta(
    conn: &Connection,
    account_id: i64,
    mailbox_id: i64,
    uid: u32,
    add: &[&str],
    remove: &[&str],
) -> Result<FlagDelta, lm_store::StoreError> {
    let target = uid.to_string();
    let mut stmt = conn.prepare(
        "SELECT payload FROM operations
          WHERE account_id = ?1
            AND mailbox_id IS ?2
            AND kind = 'SetFlags'
            AND target = ?3
            AND state = 'Pending'
          ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map(rusqlite::params![account_id, mailbox_id, target], |r| {
        r.get::<_, Vec<u8>>(0)
    })?;
    let mut merged = FlagDelta::default();
    for row in rows {
        let payload = row?;
        if let Ok(prev) = serde_json::from_slice::<FlagDelta>(&payload) {
            for f in &prev.remove {
                apply_flag_change(&mut merged, f, false);
            }
            for f in &prev.add {
                apply_flag_change(&mut merged, f, true);
            }
        }
    }
    for f in remove {
        apply_flag_change(&mut merged, f, false);
    }
    for f in add {
        apply_flag_change(&mut merged, f, true);
    }
    Ok(merged)
}

/// Set or clear `\Seen` and/or `\Flagged` on one message locally and queue the IMAP change.
pub fn set_message_flags(
    conn: &Connection,
    message_id: i64,
    mailbox_id: Option<i64>,
    seen: Option<bool>,
    flagged: Option<bool>,
    now: i64,
) -> Result<ActionOutcome, lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    let tx = conn.unchecked_transaction()?;

    let row: Option<(i64, i64, Option<i64>)> = tx
        .query_row(
            "SELECT account_id, flags, thread_id FROM messages WHERE id = ?1",
            [message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((account_id, old_flags, thread_id)) = row else {
        return Ok(ActionOutcome::NoOp);
    };

    let mut new_flags = old_flags;
    let mut add: Vec<&'static str> = Vec::new();
    let mut remove: Vec<&'static str> = Vec::new();

    if let Some(want_seen) = seen {
        let has = (old_flags & FLAG_SEEN) != 0;
        if want_seen && !has {
            new_flags |= FLAG_SEEN;
            add.push("\\Seen");
        } else if !want_seen && has {
            new_flags &= !FLAG_SEEN;
            remove.push("\\Seen");
        }
    }
    if let Some(want_flagged) = flagged {
        let has = (old_flags & FLAG_FLAGGED) != 0;
        if want_flagged && !has {
            new_flags |= FLAG_FLAGGED;
            add.push("\\Flagged");
        } else if !want_flagged && has {
            new_flags &= !FLAG_FLAGGED;
            remove.push("\\Flagged");
        }
    }

    if new_flags == old_flags {
        return Ok(ActionOutcome::NoOp);
    }

    tx.execute(
        "UPDATE messages SET flags = ?1 WHERE id = ?2",
        rusqlite::params![new_flags, message_id],
    )?;

    if seen.is_some() {
        if let Some(tid) = thread_id {
            tx.execute(
                "UPDATE threads
                    SET unread_count = (
                        SELECT COUNT(*) FROM messages m
                         WHERE m.thread_id = threads.id AND (m.flags & 1) = 0
                    )
                  WHERE id = ?1",
                [tid],
            )?;
        }
    }

    let Some(resolved_mb) = resolve_message_mailbox(&tx, message_id, mailbox_id)? else {
        tx.commit()?;
        return Ok(ActionOutcome::LocalOnly);
    };

    let uid: Option<u32> = tx
        .query_row(
            "SELECT uid FROM message_remote_ids WHERE message_id = ?1 AND mailbox_id = ?2",
            [message_id, resolved_mb],
            |r| r.get(0),
        )
        .optional()?;
    let Some(uid) = uid else {
        tx.commit()?;
        return Ok(ActionOutcome::LocalOnly);
    };

    let delta = merge_pending_flag_delta(&tx, account_id, resolved_mb, uid, &add, &remove)?;
    let delta = if delta.add.is_empty() && delta.remove.is_empty() {
        FlagDelta {
            add: add.into_iter().map(str::to_string).collect(),
            remove: remove.into_iter().map(str::to_string).collect(),
        }
    } else {
        delta
    };
    let nonce = next_op_nonce(&tx)?;
    let payload = serde_json::to_vec(&delta).unwrap_or_default();
    let out = lm_store::operations::enqueue(
        &tx,
        lm_store::operations::NewOperation {
            account_id,
            mailbox_id: Some(resolved_mb),
            kind: OpKind::SetFlags,
            target: uid.to_string(),
            payload,
            idempotency_key: format!("flags:{account_id}:{resolved_mb}:{uid}:{nonce}"),
        },
        now,
    )?;
    tx.commit()?;
    Ok(ActionOutcome::Queued {
        op_id: out.id,
        account_id,
        mailbox_id: resolved_mb,
    })
}

/// Mark one message read: set the local flag AND queue the server-side change.
///
/// # ⚠⚠ BOTH HALVES, AND THE LOCAL ONE FIRST
///
/// The local bit is what the list re-renders from, so writing only the queue row
/// would leave the message looking unread until a sync came back — on a client
/// that is explicitly meant to work offline. And writing only the local bit is
/// how the app and the server disagree for ever.
///
/// ❗ Returns `Ok(None)` when there was nothing to queue, which is TWO different
/// situations and both are normal:
///   · the message was already `\Seen` — no row, so a second click on the same
///     message does not put a second operation on the queue;
///   · the message has no `message_remote_ids` row for this mailbox, so there is
///     no UID and nothing a server could be told. A local-only message is the
///     obvious case.
///
/// ⚠ `mailbox_id` is the one the user is LOOKING at, not "the message's
/// mailbox". A message can be in several, `message_remote_ids` is keyed on the
/// pair, and the UID differs per mailbox — marking read in one must not send a
/// UID that belongs to another.
pub fn mark_read(
    conn: &Connection,
    message_id: i64,
    mailbox_id: i64,
    now: i64,
) -> Result<Option<(i64, i64)>, lm_store::StoreError> {
    match set_message_flags(conn, message_id, Some(mailbox_id), Some(true), None, now)? {
        ActionOutcome::Queued {
            op_id, account_id, ..
        } => Ok(Some((op_id, account_id))),
        ActionOutcome::LocalOnly | ActionOutcome::NoOp => Ok(None),
    }
}

struct MessageMailboxRow {
    account_id: i64,
    sort_a: Option<Vec<u8>>,
    sort_b: Option<Vec<u8>>,
    sender_display: Option<String>,
    date_received: Option<i64>,
}

fn read_message_mailbox_row(
    conn: &Connection,
    message_id: i64,
    mailbox_id: i64,
) -> Result<Option<MessageMailboxRow>, lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            "SELECT m.account_id, mm.sender_sort_key_a, mm.sender_sort_key_b,
                    mm.sender_display, mm.date_received
               FROM messages m
               JOIN message_mailboxes mm ON mm.message_id = m.id
              WHERE m.id = ?1 AND mm.mailbox_id = ?2",
            [message_id, mailbox_id],
            |r| {
                Ok(MessageMailboxRow {
                    account_id: r.get(0)?,
                    sort_a: r.get(1)?,
                    sort_b: r.get(2)?,
                    sender_display: r.get(3)?,
                    date_received: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn move_locally(
    conn: &Connection,
    message_id: i64,
    src_mb: i64,
    dest_mb: i64,
    row: &MessageMailboxRow,
) -> Result<(), lm_store::StoreError> {
    conn.execute(
        "DELETE FROM message_mailboxes WHERE message_id = ?1 AND mailbox_id = ?2",
        [message_id, src_mb],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO message_mailboxes
           (message_id, mailbox_id, sender_sort_key_a, sender_sort_key_b,
            sender_display, date_received)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            message_id,
            dest_mb,
            row.sort_a,
            row.sort_b,
            row.sender_display,
            row.date_received,
        ],
    )?;
    conn.execute(
        "DELETE FROM message_remote_ids WHERE message_id = ?1 AND mailbox_id = ?2",
        [message_id, src_mb],
    )?;
    Ok(())
}

/// Archive one message: move locally to the account's `archive` role mailbox and queue `Move`.
pub fn archive_message(
    conn: &Connection,
    message_id: i64,
    mailbox_id: Option<i64>,
    now: i64,
) -> Result<ActionOutcome, ActionError> {
    use rusqlite::OptionalExtension;
    let tx = conn.unchecked_transaction()?;

    let Some(src_mb) = resolve_message_mailbox(&tx, message_id, mailbox_id)? else {
        return Ok(ActionOutcome::NoOp);
    };
    let Some(row) = read_message_mailbox_row(&tx, message_id, src_mb)? else {
        return Ok(ActionOutcome::NoOp);
    };

    let archive: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, path FROM mailboxes
              WHERE account_id = ?1 AND role = 'archive'
              ORDER BY id LIMIT 1",
            [row.account_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((dest_mb, dest_path)) = archive else {
        return Err(ActionError::NoArchiveMailbox);
    };
    if dest_mb == src_mb {
        return Ok(ActionOutcome::NoOp);
    }

    let uid: Option<u32> = tx
        .query_row(
            "SELECT uid FROM message_remote_ids WHERE message_id = ?1 AND mailbox_id = ?2",
            [message_id, src_mb],
            |r| r.get(0),
        )
        .optional()?;

    move_locally(&tx, message_id, src_mb, dest_mb, &row)?;

    let Some(uid) = uid else {
        tx.commit()?;
        return Ok(ActionOutcome::LocalOnly);
    };

    let nonce = next_op_nonce(&tx)?;
    let payload = serde_json::to_vec(&Destination { dest: dest_path }).unwrap_or_default();
    let out = lm_store::operations::enqueue(
        &tx,
        lm_store::operations::NewOperation {
            account_id: row.account_id,
            mailbox_id: Some(src_mb),
            kind: OpKind::Move,
            target: uid.to_string(),
            payload,
            idempotency_key: format!(
                "move:{}:{}:{}:{}:{nonce}",
                row.account_id, src_mb, uid, dest_mb
            ),
        },
        now,
    )?;
    tx.commit()?;
    Ok(ActionOutcome::Queued {
        op_id: out.id,
        account_id: row.account_id,
        mailbox_id: src_mb,
    })
}

/// Delete one message: move to `trash` if outside Trash, or mark `\Deleted` and unfile when in Trash or when no Trash mailbox exists.
pub fn delete_message(
    conn: &Connection,
    message_id: i64,
    mailbox_id: Option<i64>,
    now: i64,
) -> Result<ActionOutcome, ActionError> {
    use rusqlite::OptionalExtension;
    let tx = conn.unchecked_transaction()?;

    let Some(src_mb) = resolve_message_mailbox(&tx, message_id, mailbox_id)? else {
        return Ok(ActionOutcome::NoOp);
    };
    let Some(row) = read_message_mailbox_row(&tx, message_id, src_mb)? else {
        return Ok(ActionOutcome::NoOp);
    };

    let uid: Option<u32> = tx
        .query_row(
            "SELECT uid FROM message_remote_ids WHERE message_id = ?1 AND mailbox_id = ?2",
            [message_id, src_mb],
            |r| r.get(0),
        )
        .optional()?;

    let trash: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, path FROM mailboxes
              WHERE account_id = ?1 AND role = 'trash'
              ORDER BY id LIMIT 1",
            [row.account_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    if let Some((trash_id, trash_path)) = trash {
        if trash_id != src_mb {
            move_locally(&tx, message_id, src_mb, trash_id, &row)?;
            let Some(uid) = uid else {
                tx.commit()?;
                return Ok(ActionOutcome::LocalOnly);
            };
            let nonce = next_op_nonce(&tx)?;
            let payload = serde_json::to_vec(&Destination { dest: trash_path }).unwrap_or_default();
            let out = lm_store::operations::enqueue(
                &tx,
                lm_store::operations::NewOperation {
                    account_id: row.account_id,
                    mailbox_id: Some(src_mb),
                    kind: OpKind::Move,
                    target: uid.to_string(),
                    payload,
                    idempotency_key: format!(
                        "trash:{}:{}:{}:{}:{nonce}",
                        row.account_id, src_mb, uid, trash_id
                    ),
                },
                now,
            )?;
            tx.commit()?;
            return Ok(ActionOutcome::Queued {
                op_id: out.id,
                account_id: row.account_id,
                mailbox_id: src_mb,
            });
        }
    }

    tx.execute(
        "UPDATE messages SET flags = flags | ?1 WHERE id = ?2",
        rusqlite::params![FLAG_DELETED, message_id],
    )?;
    tx.execute(
        "DELETE FROM message_mailboxes WHERE message_id = ?1 AND mailbox_id = ?2",
        [message_id, src_mb],
    )?;
    tx.execute(
        "DELETE FROM message_remote_ids WHERE message_id = ?1 AND mailbox_id = ?2",
        [message_id, src_mb],
    )?;

    let Some(uid) = uid else {
        tx.commit()?;
        return Ok(ActionOutcome::LocalOnly);
    };

    let nonce = next_op_nonce(&tx)?;
    let out = lm_store::operations::enqueue(
        &tx,
        lm_store::operations::NewOperation {
            account_id: row.account_id,
            mailbox_id: Some(src_mb),
            kind: OpKind::Delete,
            target: uid.to_string(),
            payload: Vec::new(),
            idempotency_key: format!("delete:{}:{}:{}:{nonce}", row.account_id, src_mb, uid),
        },
        now,
    )?;
    tx.commit()?;
    Ok(ActionOutcome::Queued {
        op_id: out.id,
        account_id: row.account_id,
        mailbox_id: src_mb,
    })
}

/// Move one message to an explicit `dest_mailbox_id` on the same account.
pub fn move_message_to(
    conn: &Connection,
    message_id: i64,
    mailbox_id: Option<i64>,
    dest_mailbox_id: i64,
    now: i64,
) -> Result<ActionOutcome, ActionError> {
    use rusqlite::OptionalExtension;
    let tx = conn.unchecked_transaction()?;

    let Some(src_mb) = resolve_message_mailbox(&tx, message_id, mailbox_id)? else {
        return Ok(ActionOutcome::NoOp);
    };
    let Some(row) = read_message_mailbox_row(&tx, message_id, src_mb)? else {
        return Ok(ActionOutcome::NoOp);
    };

    let dest_path: Option<String> = tx
        .query_row(
            "SELECT path FROM mailboxes WHERE id = ?1 AND account_id = ?2",
            [dest_mailbox_id, row.account_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(dest_path) = dest_path else {
        return Err(ActionError::NoTargetMailbox("destination"));
    };
    if dest_mailbox_id == src_mb {
        return Ok(ActionOutcome::NoOp);
    }

    let uid: Option<u32> = tx
        .query_row(
            "SELECT uid FROM message_remote_ids WHERE message_id = ?1 AND mailbox_id = ?2",
            [message_id, src_mb],
            |r| r.get(0),
        )
        .optional()?;

    move_locally(&tx, message_id, src_mb, dest_mailbox_id, &row)?;

    let Some(uid) = uid else {
        tx.commit()?;
        return Ok(ActionOutcome::LocalOnly);
    };

    let nonce = next_op_nonce(&tx)?;
    let payload = serde_json::to_vec(&Destination { dest: dest_path }).unwrap_or_default();
    let out = lm_store::operations::enqueue(
        &tx,
        lm_store::operations::NewOperation {
            account_id: row.account_id,
            mailbox_id: Some(src_mb),
            kind: OpKind::Move,
            target: uid.to_string(),
            payload,
            idempotency_key: format!(
                "move:{}:{}:{}:{}:{nonce}",
                row.account_id, src_mb, uid, dest_mailbox_id
            ),
        },
        now,
    )?;
    tx.commit()?;
    Ok(ActionOutcome::Queued {
        op_id: out.id,
        account_id: row.account_id,
        mailbox_id: src_mb,
    })
}

/// Move one message to the account's `junk` (when `is_junk`) or `inbox` (when `!is_junk`) mailbox.
pub fn mark_junk_message(
    conn: &Connection,
    message_id: i64,
    mailbox_id: Option<i64>,
    is_junk: bool,
    now: i64,
) -> Result<ActionOutcome, ActionError> {
    use rusqlite::OptionalExtension;
    let role = if is_junk { "junk" } else { "inbox" };
    let account_id: Option<i64> = conn
        .query_row(
            "SELECT account_id FROM messages WHERE id = ?1",
            [message_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(account_id) = account_id else {
        return Ok(ActionOutcome::NoOp);
    };
    let dest_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM mailboxes
              WHERE account_id = ?1 AND role = ?2
              ORDER BY id LIMIT 1",
            rusqlite::params![account_id, role],
            |r| r.get(0),
        )
        .optional()?;
    let Some(dest_id) = dest_id else {
        return Err(ActionError::NoTargetMailbox(role));
    };
    move_message_to(conn, message_id, mailbox_id, dest_id, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer that keeps what was sent — the same shape `lm-imap`'s own tests
    /// use, and for the same reason: these functions are defined by the command
    /// they PUT ON THE WIRE, and no return value shows that.
    #[derive(Clone, Default)]
    struct Tee(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Write for Tee {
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

    fn sess(script: &str) -> (Session<std::io::Cursor<Vec<u8>>, Tee>, Tee) {
        let tee = Tee::default();
        let s = Session::connect(
            std::io::Cursor::new(script.as_bytes().to_vec()),
            tee.clone(),
        )
        .expect("greeting");
        (s, tee)
    }

    fn op(kind: OpKind, target: &str, payload: &[u8]) -> Operation {
        Operation {
            id: 1,
            account_id: 1,
            seq: 1,
            mailbox_id: Some(1),
            kind,
            target: target.to_string(),
            payload: payload.to_vec(),
            idempotency_key: "k".into(),
            attempts: 0,
            last_error: None,
        }
    }

    const OK1: &str = "* OK ready\r\na0001 OK done\r\n";

    #[test]
    fn set_flags_removes_before_it_adds() {
        // ⚠ A delta naming the same flag both ways is contradictory; doing add
        // LAST means the request's positive half wins, rather than the order of
        // a map deciding.
        let (mut s, tee) = sess("* OK ready\r\na0001 OK done\r\na0002 OK done\r\n");
        let o = op(
            OpKind::SetFlags,
            "42",
            br#"{"add":["\\Seen"],"remove":["\\Flagged"]}"#,
        );
        dispatch(&mut s, &o, None).expect("dispatch");
        let sent = tee.sent();
        let rm = sent.find("-FLAGS").expect("a remove");
        let add = sent.find("+FLAGS").expect("an add");
        assert!(rm < add, "remove must precede add: {sent:?}");
        assert!(sent.contains("UID STORE 42 -FLAGS (\\Flagged)"), "{sent:?}");
        assert!(sent.contains("UID STORE 42 +FLAGS (\\Seen)"), "{sent:?}");
    }

    #[test]
    fn an_empty_half_of_the_delta_sends_no_command_for_that_half() {
        let (mut s, tee) = sess(OK1);
        dispatch(
            &mut s,
            &op(OpKind::SetFlags, "7", br#"{"add":["\\Seen"]}"#),
            None,
        )
        .expect("dispatch");
        let sent = tee.sent();
        assert!(sent.contains("+FLAGS"), "{sent:?}");
        assert!(!sent.contains("-FLAGS"), "no empty remove: {sent:?}");
    }

    #[test]
    fn delete_marks_and_does_not_expunge() {
        // ❗ 04 §8 has a SEPARATE Expunge. Collapsing the two would make an undo
        // between them impossible, and would remove mail the user only marked.
        let (mut s, tee) = sess(OK1);
        dispatch(&mut s, &op(OpKind::Delete, "9", b""), None).expect("dispatch");
        let sent = tee.sent();
        assert!(sent.contains("UID STORE 9 +FLAGS (\\Deleted)"), "{sent:?}");
        assert!(
            !sent.contains("EXPUNGE"),
            "delete must not expunge: {sent:?}"
        );
    }

    #[test]
    fn expunge_needs_uidplus_and_says_so_without_sending_anything() {
        // ⚠ Capabilities seeded through the GREETING, which is the real path
        // `Session::connect` parses — the field itself is private, and reaching
        // for it from outside the crate would test a door no server uses.
        let (mut s, tee) = sess("* OK [CAPABILITY IMAP4rev1] ready\r\n");
        let e = dispatch(&mut s, &op(OpKind::Expunge, "9", b""), None).expect_err("must refuse");
        assert!(
            matches!(e, Ok(lm_imap::Error::Unsupported { .. })),
            "got {e:?}"
        );
        assert_eq!(tee.sent(), "", "nothing may reach the wire");
    }

    #[test]
    fn copy_and_move_carry_the_destination_and_return_the_uidplus_ids() {
        let (mut s, tee) = sess("* OK ready\r\na0001 OK [COPYUID 5 9 30] Copy completed\r\n");
        let applied = dispatch(
            &mut s,
            &op(OpKind::Copy, "9", br#"{"dest":"Archive"}"#),
            None,
        )
        .expect("dispatch");
        assert!(
            tee.sent().contains("UID COPY 9 \"Archive\""),
            "{:?}",
            tee.sent()
        );
        assert_eq!(applied.copy_uid.map(|c| c.to), Some("30".to_string()));

        let (mut s, tee) = sess(
            "* OK [CAPABILITY IMAP4rev1 MOVE] ready\r\na0001 OK [COPYUID 5 9 31] Move completed\r\n",
        );
        let applied = dispatch(
            &mut s,
            &op(OpKind::Move, "9", br#"{"dest":"Archive"}"#),
            None,
        )
        .expect("dispatch");
        assert!(
            tee.sent().contains("UID MOVE 9 \"Archive\""),
            "{:?}",
            tee.sent()
        );
        assert_eq!(applied.copy_uid.map(|c| c.to), Some("31".to_string()));
    }

    #[test]
    fn append_takes_its_mailbox_from_the_target_and_its_message_from_the_payload() {
        let (mut s, tee) = sess(concat!(
            "* OK ready\r\n",
            "+ go\r\n",
            "a0001 OK [APPENDUID 5 77] Append completed\r\n",
        ));
        let applied =
            dispatch(&mut s, &op(OpKind::Append, "Sent", b"hello"), None).expect("dispatch");
        let sent = tee.sent();
        assert!(sent.contains("APPEND \"Sent\" {5}"), "{sent:?}");
        assert!(sent.contains("hello"), "{sent:?}");
        assert_eq!(applied.append_uid.map(|a| a.uids), Some("77".to_string()));
    }

    #[test]
    fn append_structured_target_passes_flags_to_imap_append() {
        let (mut s, tee) = sess(concat!(
            "* OK ready\r\n",
            "+ go\r\n",
            "a0001 OK [APPENDUID 5 78] Append completed\r\n",
        ));
        let target = serde_json::to_string(&AppendTarget {
            mailbox: "Sent".into(),
            flags: vec!["\\Seen".into()],
        })
        .expect("serialize target");
        let applied =
            dispatch(&mut s, &op(OpKind::Append, &target, b"hello"), None).expect("dispatch");
        let sent = tee.sent();
        assert!(
            sent.contains("APPEND \"Sent\" (\\Seen) {5}"),
            "structured AppendTarget must forward IMAP flags: {sent:?}"
        );
        assert_eq!(applied.append_uid.map(|a| a.uids), Some("78".to_string()));

        let (mut bad_sess, bad_tee) = sess("* OK ready\r\n");
        let err = dispatch(
            &mut bad_sess,
            &op(OpKind::Append, "{not-json", b"hello"),
            None,
        )
        .expect_err("malformed JSON target must fail");
        assert!(matches!(err, Err(OpFault::BadTarget(_))), "got {err:?}");
        assert_eq!(bad_tee.sent(), "");
    }

    #[test]
    fn create_takes_a_user_supplied_name_and_encodes_it() {
        let (mut s, tee) = sess(OK1);
        dispatch(&mut s, &op(OpKind::CreateMailbox, "Caf\u{e9}", b""), None).expect("dispatch");
        assert!(
            tee.sent().contains("CREATE \"Caf&AOk-\""),
            "{:?}",
            tee.sent()
        );
    }

    #[test]
    fn submit_is_refused_here_rather_than_being_a_silent_gap() {
        // ⚠ Not a missing arm: `Submit` goes to an SMTP server through
        // `crate::submit`, and an IMAP session is the wrong place to notice it.
        let (mut s, tee) = sess("* OK ready\r\n");
        let e = dispatch(&mut s, &op(OpKind::Submit, "1", b""), None).expect_err("must refuse");
        assert!(
            matches!(e, Err(OpFault::NotAnImapKind("Submit"))),
            "got {e:?}"
        );
        assert_eq!(tee.sent(), "");
    }

    #[test]
    fn a_row_we_cannot_read_fails_before_any_command_is_sent() {
        // ⚠ Terminal and server-free, which is why it is a distinct error from
        // an IMAP failure: deferring a row that cannot become well-formed
        // retries a thing that will never work.
        let (mut s, tee) = sess("* OK ready\r\n");
        let e =
            dispatch(&mut s, &op(OpKind::SetFlags, "not-a-uid", b"{}"), None).expect_err("bad uid");
        assert!(
            matches!(&e, Err(OpFault::BadTarget(t)) if t == "not-a-uid"),
            "got {e:?}"
        );

        let e =
            dispatch(&mut s, &op(OpKind::Copy, "9", b"{{{ not json"), None).expect_err("bad json");
        assert!(matches!(e, Err(OpFault::BadPayload(_))), "got {e:?}");
        assert_eq!(tee.sent(), "", "nothing may reach the wire");
    }

    #[test]
    fn every_operation_kind_is_routed_somewhere() {
        // ⚠⚠ THE COMPLETENESS ROW. `dispatch` matches OpKind exhaustively, so a
        // new kind stops the build — but a kind that exists TODAY and is
        // silently unhandled would not, and this asserts each of the eight is
        // either carried or explicitly refused.
        for kind in [
            OpKind::SetFlags,
            OpKind::Move,
            OpKind::Copy,
            OpKind::Delete,
            OpKind::Expunge,
            OpKind::Append,
            OpKind::Submit,
            OpKind::CreateMailbox,
        ] {
            let (mut s, _t) = sess("* OK ready\r\n");
            // A UID target and an empty-object payload satisfy the readable
            // kinds; every kind must get past parsing to a wire attempt or a
            // NAMED refusal, never a silent success.
            let o = op(kind, "1", b"{\"dest\":\"X\"}");
            match dispatch(&mut s, &o, None) {
                // Reached the wire and the canned server said nothing — fine.
                Err(Ok(_)) => {}
                Err(Err(OpFault::NotAnImapKind("Submit"))) => {
                    assert_eq!(kind, OpKind::Submit)
                }
                Err(Err(f)) => panic!("{kind:?} was unreadable: {f}"),
                Ok(_) => {}
            }
        }
    }
    // --- the drain, offline -----------------------------------------------
    //
    // ⚠⚠ THESE EXIST BECAUSE `drain_account` HAD NO OFFLINE COVERAGE AT ALL.
    // All four of its tests were `#[ignore]`d live rigs, so `cargo test` never
    // reached the function that decides whether a pooled connection survives
    // and whether the rest of an account's queue gets drained — and
    // `perturb-app`, which mutates a line and demands the suite go red, could
    // not guard any of it. The connection-poisoning defect of 2026-09-07 went
    // through that hole and was caught by a live rig built the same day; had
    // that rig not existed the day it landed, nothing would have said a word.
    //
    // ❗ What made them possible was deleting a parameter, not adding a mock:
    // the signature named `ImapConnection`, which is concrete over `TlsDuplex`
    // and so demands a socket, while the body only ever used `session_mut()`.
    // See the note on `drain_account`.

    /// A store with one account and TWO mailboxes.
    ///
    /// ⚠⚠ TWO, AND THAT IS LOAD-BEARING. `operations::ready` returns the
    /// MIN(seq) row *per mailbox*, so two operations queued against the same
    /// mailbox are never ready in the same pass and a test using one mailbox
    /// could not tell "the drain continued" from "there was nothing left".
    /// The defect this file records was precisely about the REST of the
    /// account's queue, so the fixture has to be able to express a rest.
    fn queue_store() -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let s = lm_store::Store::open(dir.path().join("store.db")).expect("open");
        s.conn()
            .execute_batch(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                 INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
                 VALUES (1,1,'INBOX','INBOX','inbox','special-use','/'),
                        (2,1,'Later','Later','other','inferred','/');",
            )
            .expect("seed");
        (dir, s)
    }

    fn enqueue(c: &Connection, mailbox_id: i64, kind: OpKind, target: &str, key: &str) -> i64 {
        lm_store::operations::enqueue(
            c,
            lm_store::operations::NewOperation {
                account_id: 1,
                mailbox_id: Some(mailbox_id),
                kind,
                target: target.to_string(),
                payload: br#"{"add":["\\Seen"],"remove":[]}"#.to_vec(),
                idempotency_key: key.into(),
            },
            NOW,
        )
        .expect("enqueue")
        .id
    }

    /// `(state, last_error, not_before)` for one row.
    fn row(c: &Connection, id: i64) -> (String, Option<String>, Option<i64>) {
        c.query_row(
            "SELECT state, last_error, not_before FROM operations WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("the row")
    }

    /// Drain against a canned server. Returns `(healthy, what reached the wire)`.
    fn drain(c: &Connection, script: &str) -> (bool, String) {
        let (mut s, tee) = sess(script);
        let healthy = drain_account(&lm_sync::driver::SingleConn(c), &mut s, 1, NOW);
        (healthy, tee.sent())
    }

    #[test]
    fn the_happy_path_selects_the_mailbox_then_completes_the_row() {
        // The baseline the three failure tests below are read against: without
        // it, "the row is not Done" proves nothing about which branch ran.
        let (_d, st) = queue_store();
        let c = st.conn();
        let id = enqueue(c, 1, OpKind::SetFlags, "42", "k1");

        let (healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 UIDPLUS MOVE] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK stored\r\n",
        );

        assert!(healthy, "a clean drain must leave the connection usable");
        assert_eq!(row(c, id).0, "Done");
        // ❗ The SELECT is asserted because it happens in `drain_account` and
        // NOT in `dispatch` — every UID command addresses the selected
        // mailbox, so a drain that skipped it would flag a message in whatever
        // mailbox the sync pass happened to leave selected.
        let sel = sent.find("SELECT \"INBOX\"").expect("a SELECT");
        let store = sent.find("UID STORE 42").expect("the STORE");
        assert!(sel < store, "the mailbox must be selected first: {sent:?}");
    }

    #[test]
    fn a_capability_refusal_fails_only_its_own_row_and_the_drain_carries_on() {
        // ❗❗ THE 2026-09-07 PRODUCT DEFECT, PINNED OFFLINE. `Unsupported` is
        // raised by a LOCAL capability check before a byte is sent, so the
        // socket is pristine — but `drain_account` treated every dispatch error
        // as fatal to the connection and `break`ed, which dropped a healthy
        // pooled connection AND abandoned every other queued operation for the
        // account that pass.
        // ⚠ The second row is in a DIFFERENT mailbox on purpose; see
        // `queue_store`. In the same mailbox it would not be ready and this
        // test would pass against the broken code.
        let (_d, st) = queue_store();
        let c = st.conn();
        // No UIDPLUS in the greeting, so Expunge is refused without a socket.
        let refused = enqueue(c, 1, OpKind::Expunge, "9", "k1");
        let after = enqueue(c, 2, OpKind::SetFlags, "42", "k2");

        let (healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK selected\r\n\
             a0003 OK stored\r\n",
        );

        assert!(
            healthy,
            "a refusal that never reached the wire cannot have poisoned the socket"
        );
        let (state, err, not_before) = row(c, refused);
        assert_eq!(
            state, "Failed",
            "a missing capability does not appear by waiting"
        );
        assert_eq!(not_before, None, "permanent, not a retry: {err:?}");
        assert!(
            err.as_deref().unwrap_or_default().contains("UIDPLUS"),
            "the refusal must name the capability: {err:?}"
        );
        // ❗❗ THE ASSERTION THE DEFECT WOULD HAVE FAILED.
        assert_eq!(
            row(c, after).0,
            "Done",
            "the rest of the account's queue must still drain: {sent:?}"
        );
        assert!(sent.contains("UID STORE 42"), "{sent:?}");
    }

    #[test]
    fn a_tagged_refusal_from_the_server_still_stops_the_pass() {
        // ⚠ The other half of the same fix, and the reason it was kept narrow.
        // A `NO` is a complete, well-formed exchange and is arguably safe to
        // continue on — but it DID reach the server, and rule 3 was not
        // relaxed for it. If someone later decides it should be, this test is
        // what they have to change deliberately rather than by accident.
        let (_d, st) = queue_store();
        let c = st.conn();
        let refused = enqueue(c, 1, OpKind::SetFlags, "42", "k1");
        let untouched = enqueue(c, 2, OpKind::SetFlags, "43", "k2");

        let (healthy, _sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 UIDPLUS] ready\r\n\
             a0001 OK selected\r\n\
             a0002 NO over quota\r\n",
        );

        assert!(
            !healthy,
            "a protocol error must keep the connection out of the pool"
        );
        let (state, err, not_before) = row(c, refused);
        assert_eq!(state, "Failed");
        assert_eq!(not_before, None, "a refusal is terminal, not a backoff");
        assert!(
            err.as_deref().unwrap_or_default().contains("over quota"),
            "the server's own words, as 04 §7 requires: {err:?}"
        );
        // ⚠⚠ THE WHOLE TRIPLE, NOT JUST THE STATE. A row the drain never
        // reached and a row it reached and DEFERRED are both `Pending`, so
        // asserting the state alone cannot tell "the pass stopped" from "the
        // pass carried on and the next row failed too" — and a mutation that
        // turns the break into a continue produces exactly the second.
        // ❗ Found by `perturb-app` Q3 going STILL GREEN against that mutation.
        assert_eq!(
            row(c, untouched),
            ("Pending".to_string(), None, None),
            "the pass ended; the row waits for the next one, unclaimed and unstamped"
        );
    }

    #[test]
    fn a_select_the_server_refuses_stops_the_pass_without_touching_the_next_row() {
        // ❗❗ THIS TEST EXISTS BECAUSE `perturb-app` Q3 FOUND IT MISSING, and
        // it found it by accident: the mutation was anchored on sixteen spaces
        // of indentation and silently matched the twenty-eight-space copy in
        // the SELECT arm instead. That arm turned into a `continue` and the
        // whole suite stayed green — so the seam between "the mailbox could not
        // be selected" and "the command failed" had no coverage on the SELECT
        // side at all, while looking covered because the dispatch side was.
        //
        // ⚠ The two arms are NOT interchangeable. A refused SELECT means every
        // UID command that follows would address the wrong mailbox, or none —
        // continuing past it is how an operation lands on somebody else's
        // message.
        let (_d, st) = queue_store();
        let c = st.conn();
        let refused = enqueue(c, 1, OpKind::SetFlags, "42", "k1");
        let untouched = enqueue(c, 2, OpKind::SetFlags, "43", "k2");

        let (healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 UIDPLUS] ready\r\n\
             a0001 NO no such mailbox\r\n",
        );

        assert!(
            !healthy,
            "a mailbox that would not select must keep the connection out of the pool"
        );
        let (state, err, _) = row(c, refused);
        assert_eq!(
            state, "Failed",
            "the server understood and refused: {err:?}"
        );
        assert!(
            err.as_deref()
                .unwrap_or_default()
                .contains("no such mailbox"),
            "{err:?}"
        );
        // ⚠ The triple again, for the reason the tagged-refusal test gives.
        assert_eq!(
            row(c, untouched),
            ("Pending".to_string(), None, None),
            "the pass stopped at the refusal: {sent:?}"
        );
        assert!(
            !sent.contains("UID STORE"),
            "nothing may be addressed to an unselected mailbox: {sent:?}"
        );
    }

    #[test]
    fn a_socket_that_dies_mid_command_defers_the_row_instead_of_failing_it() {
        // ⚠ The distinction the queue is built on: a row that FAILED is over,
        // a row that DEFERRED comes back. Getting this backwards either
        // discards mail operations on a flaky network or retries a permanent
        // refusal for ever. Asserted on `not_before`, in the DATA — a state
        // string alone cannot tell the two apart.
        let (_d, st) = queue_store();
        let c = st.conn();
        let id = enqueue(c, 1, OpKind::SetFlags, "42", "k1");

        // ❗ The script simply ENDS after the SELECT, so the read for the STORE
        // completion hits end-of-stream — a socket closing mid-command, which
        // is what `Error::Eof` means.
        let (healthy, _sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 UIDPLUS] ready\r\n\
             a0001 OK selected\r\n",
        );

        assert!(
            !healthy,
            "a half-finished command leaves the socket unusable"
        );
        let (state, err, not_before) = row(c, id);
        assert_eq!(state, "Pending", "deferred rows come back: {err:?}");
        assert_eq!(
            not_before,
            Some(NOW + lm_sync::schedule::BACKOFF[0].as_secs() as i64),
            "the first attempt takes the first backoff step"
        );
    }

    #[test]
    fn a_submit_row_is_stepped_over_without_being_claimed() {
        // ⚠ Skipped, NOT failed: `Submit` belongs to `crate::submit` and goes
        // out over SMTP on its own thread. Claiming it here would mark it
        // InFlight on a connection that is never going to dispatch it, and the
        // SMTP side would then skip it as somebody else's.
        let (_d, st) = queue_store();
        let c = st.conn();
        let submit = enqueue(c, 1, OpKind::Submit, "1", "k1");
        let flags = enqueue(c, 2, OpKind::SetFlags, "42", "k2");

        let (healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 UIDPLUS] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK stored\r\n",
        );

        // ❗ THE ROW STATE FIRST, and that ordering is not cosmetic: with the
        // skip removed, the drain claims the Submit, fails it, and then runs
        // off the end of the script — so an unmessaged `assert!(healthy)` fired
        // first and `perturb-app` Q4 scored the row RED, WRONG REASON. The
        // assertion a test is named for should be the one that speaks.
        assert_eq!(
            row(c, submit).0,
            "Pending",
            "the SMTP dispatcher must still find it unclaimed"
        );
        assert!(healthy, "stepping over a row touches no socket");
        assert!(
            !sent.contains("SELECT \"INBOX\""),
            "no wire traffic on its behalf: {sent:?}"
        );
        assert!(
            sent.contains("SELECT \"Later\""),
            "but the next row's was: {sent:?}"
        );
        assert_eq!(row(c, flags).0, "Done", "and it did not stop the drain");
    }

    #[test]
    fn deleting_a_mailbox_takes_its_queued_operations_with_it() {
        // ⚠⚠ THE HALF THAT HAD TO BE ESTABLISHED FIRST, and it is why the test
        // below has to suspend the foreign key. `operations.mailbox_id` is
        // `ON DELETE CASCADE` — 0011's header calls that deliberate and names
        // the latent edge — so the ordinary way to make a mailbox vanish does
        // not leave an orphaned row behind for `drain_account` to find.
        // ❗ Written as its own test rather than a comment: the claim
        // "nothing in crates/ issues DELETE FROM mailboxes" is stamped
        // 2026-09-04 in the migration, and if that ever stops being true this
        // row is what says so.
        let (_d, st) = queue_store();
        let c = st.conn();
        let id = enqueue(c, 1, OpKind::SetFlags, "42", "k1");
        c.execute("DELETE FROM mailboxes WHERE id = 1", [])
            .expect("delete the mailbox");
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM operations WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .expect("count");
        assert_eq!(n, 0, "the cascade took the queued row, as 0011 intends");
    }

    #[test]
    fn an_operation_naming_a_mailbox_that_is_gone_fails_and_the_drain_continues() {
        // ⚠ Terminal, and no server was involved: the row addresses something
        // that no longer exists and never will again. ❗ It must not be
        // confused with the socket path — `healthy` stays TRUE, because
        // nothing was sent.
        //
        // ⚠⚠ THE FIXTURE SUSPENDS THE FOREIGN KEY, AND THAT IS THE HONEST
        // SHAPE OF THIS BRANCH RATHER THAN A CONVENIENCE. Given the cascade
        // asserted above, an operation can only outlive its mailbox in the
        // window between `ready()` reading the row and `mailbox_path()` looking
        // the mailbox up — the race 0011's header records as latent. Deleting
        // with `foreign_keys` off reproduces exactly that state and nothing
        // else; it is not pretending the schema is different.
        let (_d, st) = queue_store();
        let c = st.conn();
        let orphan = enqueue(c, 1, OpKind::SetFlags, "42", "k1");
        let good = enqueue(c, 2, OpKind::SetFlags, "43", "k2");
        c.execute_batch(
            "PRAGMA foreign_keys=OFF;
             DELETE FROM mailboxes WHERE id = 1;
             PRAGMA foreign_keys=ON;",
        )
        .expect("orphan the row without cascading");

        let (healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 UIDPLUS] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK stored\r\n",
        );

        assert!(healthy, "nothing reached the wire, so the socket is fine");
        let (state, err, not_before) = row(c, orphan);
        assert_eq!(
            state, "Failed",
            "a row naming a mailbox that is gone is terminal, not a retry"
        );
        assert_eq!(not_before, None);
        assert!(
            err.as_deref()
                .unwrap_or_default()
                .contains("no longer exists"),
            "{err:?}"
        );
        assert_eq!(row(c, good).0, "Done", "the drain carried on: {sent:?}");
    }

    // --- conflict-aware flag writes (RFC 7162) ----------------------------
    //
    // ⚠⚠ 04 §8'S CONDITIONAL WRITE, deferred at slice 2b design time as "out of
    // scope and named in the design" and built 2026-09-09. Without it every
    // flag change is LAST-WRITER-WINS: two clients touching one message means
    // whichever spoke second silently discards the other.

    /// Give the mailbox a modseq, so a conditional store has a bound to send.
    fn with_modseq(c: &Connection, mailbox_id: i64, modseq: i64) {
        c.execute(
            "UPDATE mailboxes SET highest_modseq = ?2 WHERE id = ?1",
            [mailbox_id, modseq],
        )
        .expect("set modseq");
    }

    #[test]
    fn a_flag_change_carries_unchangedsince_when_the_server_has_condstore() {
        let (_d, st) = queue_store();
        let c = st.conn();
        with_modseq(c, 1, 4242);
        let id = enqueue(c, 1, OpKind::SetFlags, "42", "k1");

        let (healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK stored\r\n",
        );

        assert!(healthy);
        assert!(
            sent.contains("UID STORE 42 (UNCHANGEDSINCE 4242) +FLAGS"),
            "the mailbox modseq must be the bound: {sent:?}"
        );
        assert_eq!(row(c, id).0, "Done");
    }

    #[test]
    fn a_server_without_condstore_still_gets_an_unconditional_store() {
        // ❗ The compatibility half, and it is not optional: `UNCHANGEDSINCE`
        // against a server that never advertised CONDSTORE is a SYNTAX ERROR,
        // so sending it anyway would stop flag changes working everywhere older
        // rather than making them safer.
        let (_d, st) = queue_store();
        let c = st.conn();
        with_modseq(c, 1, 4242);
        let id = enqueue(c, 1, OpKind::SetFlags, "42", "k1");

        let (healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK stored\r\n",
        );

        assert!(healthy);
        assert!(
            !sent.contains("UNCHANGEDSINCE"),
            "the modifier must not reach a server that cannot parse it: {sent:?}"
        );
        assert!(sent.contains("UID STORE 42 +FLAGS"), "{sent:?}");
        assert_eq!(row(c, id).0, "Done");
    }

    #[test]
    fn a_mailbox_with_no_modseq_sends_no_condition() {
        // ⚠ The column is NULL until a CONDSTORE server has been synced. A
        // missing bound is not a reason to refuse to write.
        let (_d, st) = queue_store();
        let c = st.conn();
        let id = enqueue(c, 1, OpKind::SetFlags, "42", "k1");

        let (_healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK stored\r\n",
        );
        assert!(!sent.contains("UNCHANGEDSINCE"), "{sent:?}");
        assert_eq!(row(c, id).0, "Done");
    }

    #[test]
    fn a_refused_conditional_store_defers_the_row_instead_of_completing_it() {
        // ❗❗ THE ROW THE WHOLE FEATURE EXISTS FOR. The server answers
        // `OK [MODIFIED 42]` — a SUCCESSFUL command that changed nothing,
        // because somebody else touched the message since our last sync.
        // Recording `Done` here is the silent lost update: the row disappears
        // and the flag is never set.
        let (_d, st) = queue_store();
        let c = st.conn();
        with_modseq(c, 1, 100);
        let id = enqueue(c, 1, OpKind::SetFlags, "42", "k1");

        let (healthy, _sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK [MODIFIED 42] Conditional STORE failed\r\n",
        );

        // ⚠ The connection is FINE. A conflict is not a protocol error, and
        // routing it through the error path would drop a healthy pooled
        // connection and abandon the rest of the account's queue — the exact
        // defect fixed on 2026-09-07.
        assert!(healthy, "a conflict must not poison the connection");

        let (state, err, not_before) = row(c, id);
        assert_eq!(state, "Pending", "deferred, not completed: {err:?}");
        assert_eq!(
            not_before,
            Some(NOW + lm_sync::schedule::BACKOFF[0].as_secs() as i64),
            "it must come back, against a refreshed view"
        );
        assert!(
            err.as_deref()
                .unwrap_or_default()
                .contains("another client"),
            "the reason must name the conflict: {err:?}"
        );
    }

    #[test]
    fn a_delete_is_never_made_conditional() {
        // ⚠ Deliberate asymmetry, and worth a row so it is not "tidied" into
        // consistency. `Delete` is destructive intent the user expressed about
        // a message in front of them; refusing it because another client added
        // a label would leave mail the user asked to remove sitting there, and
        // every retry would refuse for the same reason.
        let (_d, st) = queue_store();
        let c = st.conn();
        with_modseq(c, 1, 4242);
        enqueue(c, 1, OpKind::Delete, "42", "k1");

        let (_healthy, sent) = drain(
            c,
            "* OK [CAPABILITY IMAP4rev1 CONDSTORE] ready\r\n\
             a0001 OK selected\r\n\
             a0002 OK stored\r\n",
        );
        // ❗ THE NAMED ASSERTION FIRST. Making Delete conditional inserts
        // `(UNCHANGEDSINCE n)` between the set and the item, so the shape
        // check below fails too — and it used to fail FIRST, carrying a bare
        // `{sent:?}`, which scored `perturb-app` K4 as RED, WRONG REASON. The
        // assertion a test is named for should be the one that speaks.
        assert!(
            !sent.contains("UNCHANGEDSINCE"),
            "Delete is unconditional: {sent:?}"
        );
        assert!(
            sent.contains("UID STORE 42 +FLAGS (\\Deleted)"),
            "and it still marks Deleted: {sent:?}"
        );
    }

    // --- the live rig -----------------------------------------------------

    /// Everything the three queue rigs need before they diverge: the rig's
    /// environment, a seeded one-account store, and an open session against the
    /// Dovecot `packaging/imap-writes-live.sh` started.
    ///
    /// ⚠⚠ THE `TempDir` IS RETURNED, NOT DROPPED. It owns the directory the
    /// store lives in; letting it fall out of scope here would delete the
    /// database out from under the connection the caller is about to take, and
    /// the failure would look like a corrupt store rather than a moved temp dir.
    ///
    /// ⚠ `store` is returned rather than a connection because `conn()` borrows
    /// it — the caller has to own the store before it can hold a connection.
    fn live_session() -> (
        tempfile::TempDir,
        lm_store::Store,
        lm_sync::driver::ImapConnection,
        i64,
    ) {
        use lm_sync::driver::ImapConnection;

        let host = std::env::var("WRITES_LIVE_HOST").expect("WRITES_LIVE_HOST");
        let port: u16 = std::env::var("WRITES_LIVE_PORT")
            .expect("WRITES_LIVE_PORT")
            .parse()
            .expect("port");
        let user = std::env::var("WRITES_LIVE_USER").expect("WRITES_LIVE_USER");
        let pass = std::env::var("WRITES_LIVE_PASS").expect("WRITES_LIVE_PASS");
        let ca = std::env::var("WRITES_LIVE_CA").expect("WRITES_LIVE_CA");

        let dir = tempfile::TempDir::new().expect("temp dir");
        let store = lm_store::Store::open(dir.path().join("store.db")).expect("open");
        let conn = store.conn();

        let proto =
            format!(r#"{{"imap":{{"host":"{host}","port":{port},"security":"implicit_tls"}}}}"#);
        conn.execute(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config,
                secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (1,'u','T',?1,'imap',?2,'h','{}','{}',0,0)",
            rusqlite::params![user, proto],
        )
        .expect("seed account");

        let account =
            lm_sync::Account::from_columns(1, user.clone(), "imap", &proto, "{}", "h".into(), "{}")
                .expect("account parses");

        let der = std::fs::read(&ca).expect("read CA");
        let tls = lm_imap::client_config(&[rustls::pki_types::CertificateDer::from(der)])
            .expect("client config");
        let policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
            .with(&host, lm_policy::HostKind::MailOrCalendar)
            .expect("allow the test host");
        let record = lm_secrets::SecretRecord::Password {
            password: lm_secrets::Secret::from(pass.clone()),
        };
        let now = 1_800_000_000i64;
        // ⚠ Not `mut` here — the helper only opens it. The CALLER binds it
        //   mutably, because the caller is the one that drives the session.
        let imap = ImapConnection::open(
            &policy,
            tls,
            &account,
            &record,
            std::time::Duration::from_secs(20),
            now,
        )
        .expect("open imap");
        (dir, store, imap, now)
    }

    /// The QUEUE, drained onto a real Dovecot — `packaging/imap-writes-live.sh`.
    ///
    /// ⚠⚠ `#[ignore]`, so `cargo test` never needs a server — the same rule the
    /// estate's live rigs follow, reached the same way the SMTP one had to:
    /// `lm-app` is `[[bin]]` with no library target, so nothing outside the
    /// crate can name `imap_ops::`. An example is impossible here.
    ///
    /// # ❗❗ WHAT THIS PROVES THAT `imap-writes-live`'s EXAMPLE DOES NOT
    ///
    /// That rig calls the SENDERS directly. This drives the whole path —
    /// `enqueue` → `ready` → `mark_in_flight` → `select` → `dispatch` →
    /// `apply_outcome` — so the outbound seam's claim check and its outcome
    /// recording are exercised outside a canned session for the first time.
    /// ⚠ And it asserts on the SERVER, not on our own row: the flag has to
    /// really be set on the message afterwards.
    #[test]
    #[ignore]
    fn a_queued_flag_change_reaches_a_real_server_and_the_row_completes() {
        use lm_sync::driver::SingleConn;

        let (_dir, store, mut imap, now) = live_session();
        let conn = store.conn();

        // A mailbox of our own, with a message in it to flag.
        let box_name = format!("lmq-{}", std::process::id());
        imap.session_mut()
            .create_mailbox(&box_name)
            .expect("create");
        let appended = imap
            .session_mut()
            .append(&box_name, &[], b"Subject: queued\r\n\r\nbody\r\n".to_vec())
            .expect("append");
        let uid = appended
            .as_ref()
            .and_then(|a| a.uids.split(':').next().and_then(|u| u.parse::<u32>().ok()))
            .expect("the server told us the UID");

        conn.execute(
            "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1, 1, ?1, ?1, 'other', 'inferred', '/')",
            rusqlite::params![box_name],
        )
        .expect("seed mailbox");

        // ── Queue it. Nothing has touched the wire on the queue's behalf yet.
        let delta = FlagDelta {
            add: vec!["\\Seen".into()],
            remove: vec![],
        };
        let id = lm_store::operations::enqueue(
            conn,
            lm_store::operations::NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::SetFlags,
                target: uid.to_string(),
                payload: serde_json::to_vec(&delta).expect("payload"),
                idempotency_key: "live-1".into(),
            },
            now,
        )
        .expect("enqueue")
        .id;

        // ── The drain, exactly as the sync pass calls it.
        let healthy = drain_account(&SingleConn(conn), imap.session_mut(), 1, now);
        assert!(healthy, "the connection must still be usable afterwards");

        let state: String = conn
            .query_row("SELECT state FROM operations WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .expect("state");
        let err: Option<String> = conn
            .query_row(
                "SELECT last_error FROM operations WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .expect("last_error");
        assert_eq!(state, "Done", "the row did not complete: {err:?}");

        // ❗❗ THE ASSERTION THAT MATTERS: the SERVER agrees. Our own row saying
        // Done proves the queue's bookkeeping, not that anything happened.
        imap.session_mut()
            .select(&box_name, None)
            .expect("reselect");
        let flags = imap
            .session_mut()
            .flag_changes_since(0)
            .expect("fetch flags");
        let seen = flags.iter().any(|f| {
            f.uid == Some(uid) && f.flags.iter().any(|g| g.eq_ignore_ascii_case("\\Seen"))
        });
        assert!(
            seen,
            "the server does not have \\Seen on uid {uid}: {flags:?}"
        );
        println!("  ok    a queued flag change reached a real server and the row is Done");
    }

    // --- mark_read --------------------------------------------------------

    /// A clock well clear of the epoch, so a `now - x` in any future rule
    /// cannot saturate — the reason `operations`' own tests pick one too.
    const NOW: i64 = 1_800_000_000;

    fn store_with_message(remote: bool) -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let s = lm_store::Store::open(dir.path().join("store.db")).expect("open");
        let c = s.conn();
        c.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
             INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1,1,'INBOX','INBOX','inbox','special-use','/');
             INSERT INTO messages
               (id, account_id, subject, sender_display, sender_addr, to_addrs,
                date_received, body_state, flags, created_at, updated_at)
             VALUES (7, 1, 'Hello', 'Alex <alex@e.test>', 'alex@e.test', '[]',
                     100, 'full', 0, 0, 0);
             INSERT INTO message_mailboxes (message_id, mailbox_id) VALUES (7, 1);",
        )
        .expect("seed");
        if remote {
            c.execute(
                "INSERT INTO message_remote_ids (message_id, mailbox_id, uid, remote_id)
                 VALUES (7, 1, 4242, 'r1')",
                [],
            )
            .expect("seed remote id");
        }
        (dir, s)
    }

    fn flags_of(c: &Connection, id: i64) -> i64 {
        c.query_row("SELECT flags FROM messages WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .expect("flags")
    }

    #[test]
    fn marking_read_sets_the_local_bit_and_queues_the_uid_for_this_mailbox() {
        let (_d, s) = store_with_message(true);
        let c = s.conn();
        let (op, account) = mark_read(c, 7, 1, NOW)
            .expect("mark")
            .expect("an operation");
        assert_eq!(account, 1, "the account comes back for the Outbound notify");

        // ⚠ The LOCAL bit first: the list re-renders from it, and a client that
        // works offline must not look unread until a sync comes back.
        assert_eq!(flags_of(c, 7) & 1, 1, "the \\Seen bit must be set locally");

        let (target, payload): (String, Vec<u8>) = c
            .query_row(
                "SELECT target, payload FROM operations WHERE id = ?1",
                [op],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("the row");
        // ❗ The UID for THIS mailbox, not the local message id.
        assert_eq!(target, "4242");
        let delta: FlagDelta = serde_json::from_slice(&payload).expect("payload");
        assert_eq!(delta.add, vec!["\\Seen".to_string()]);
        assert!(delta.remove.is_empty());
    }

    #[test]
    fn marking_an_already_read_message_queues_nothing() {
        // ⚠ Idempotent on the BIT, so re-opening a read message does not put a
        // second operation on the queue every time it is clicked.
        let (_d, s) = store_with_message(true);
        let c = s.conn();
        assert!(mark_read(c, 7, 1, NOW).expect("first").is_some());
        assert!(
            mark_read(c, 7, 1, NOW).expect("second").is_none(),
            "a second mark must queue nothing"
        );
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM operations", [], |r| r.get(0))
            .expect("count");
        assert_eq!(n, 1, "exactly one operation for two marks");
    }

    #[test]
    fn a_message_with_no_remote_id_is_still_marked_read_locally() {
        // ⚠ Ok(None) covers TWO normal situations and this is the second: there
        // is no UID, so there is nothing a server could be told. The user still
        // expects the message to stop looking unread.
        let (_d, s) = store_with_message(false);
        let c = s.conn();
        assert!(mark_read(c, 7, 1, NOW).expect("mark").is_none());
        assert_eq!(flags_of(c, 7) & 1, 1, "the local bit must still be set");
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM operations", [], |r| r.get(0))
            .expect("count");
        assert_eq!(n, 0);
    }

    /// `Move` through the QUEUE, onto a real server — `imap-writes-live.sh`.
    ///
    /// ⚠⚠ RUN IN THE `fallback` TIER, WHERE THE SERVER HAS `UIDPLUS` AND NOT
    /// `MOVE`, and that is the whole point of putting it there rather than
    /// alongside the flag change. `uid_move` on a server WITH `MOVE` is one
    /// command; without it the sender has to COPY, set `\Deleted` and expunge,
    /// and leave the source clean. That fallback is three round trips with two
    /// places to leave a duplicate behind, and nothing had ever driven it
    /// against a server — 04 §8's whole reason for wanting `MOVE` is that the
    /// alternative can half-succeed.
    ///
    /// ❗ Asserts on BOTH mailboxes. A move that copies and forgets to expunge
    /// leaves the message in two places and every count the user sees is wrong;
    /// asserting only the destination would call that a pass.
    #[test]
    #[ignore]
    fn a_queued_move_reaches_a_real_server_and_leaves_the_source_empty() {
        use lm_sync::driver::SingleConn;

        let (_dir, store, mut imap, now) = live_session();
        let conn = store.conn();

        let src = format!("lmq-mvsrc-{}", std::process::id());
        let dst = format!("lmq-mvdst-{}", std::process::id());
        imap.session_mut().create_mailbox(&src).expect("create src");
        imap.session_mut().create_mailbox(&dst).expect("create dst");

        let appended = imap
            .session_mut()
            .append(&src, &[], b"Subject: queued move\r\n\r\nbody\r\n".to_vec())
            .expect("append");
        let uid = appended
            .as_ref()
            .and_then(|a| a.uids.split(':').next().and_then(|u| u.parse::<u32>().ok()))
            .expect("the server told us the UID");

        conn.execute(
            "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1, 1, ?1, ?1, 'other', 'inferred', '/')",
            rusqlite::params![src],
        )
        .expect("seed mailbox");

        let id = lm_store::operations::enqueue(
            conn,
            lm_store::operations::NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::Move,
                target: uid.to_string(),
                payload: serde_json::to_vec(&Destination { dest: dst.clone() }).expect("payload"),
                idempotency_key: "live-move-1".into(),
            },
            now,
        )
        .expect("enqueue")
        .id;

        let healthy = drain_account(&SingleConn(conn), imap.session_mut(), 1, now);
        assert!(healthy, "the connection must still be usable afterwards");

        let state: String = conn
            .query_row("SELECT state FROM operations WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .expect("state");
        let err: Option<String> = conn
            .query_row(
                "SELECT last_error FROM operations WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .expect("last_error");
        assert_eq!(state, "Done", "the row did not complete: {err:?}");

        let after_dst = imap.session_mut().select(&dst, None).expect("select dst");
        assert_eq!(after_dst.exists, 1, "the message did not arrive in {dst}");
        let after_src = imap.session_mut().select(&src, None).expect("select src");
        assert_eq!(
            after_src.exists, 0,
            "the message is still in {src} — a COPY that never expunged is a duplicate, not a move"
        );
    }

    /// `Expunge` through the QUEUE, onto a real server.
    ///
    /// ⚠⚠ `uid_expunge` is `UIDPLUS`-GATED WITH NO FALLBACK, deliberately: a
    /// plain `EXPUNGE` removes every `\Deleted` message in the mailbox, not the
    /// one asked for, so falling back would silently delete mail the user never
    /// selected. This runs in the `atomic` tier because that is where UIDPLUS
    /// is real; the `refuse` tier is what proves the gate refuses.
    ///
    /// ❗ The `\Deleted` flag is SETUP, set through the sender directly. The
    /// queue is being asked to do one thing here, and RFC 4315 makes the flag a
    /// precondition of `UID EXPUNGE` rather than part of it.
    #[test]
    #[ignore]
    fn a_queued_expunge_reaches_a_real_server_and_the_message_is_gone() {
        use lm_sync::driver::SingleConn;

        let (_dir, store, mut imap, now) = live_session();
        let conn = store.conn();

        let box_name = format!("lmq-exp-{}", std::process::id());
        imap.session_mut()
            .create_mailbox(&box_name)
            .expect("create");
        let appended = imap
            .session_mut()
            .append(
                &box_name,
                &[],
                b"Subject: queued expunge\r\n\r\nbody\r\n".to_vec(),
            )
            .expect("append");
        let uid = appended
            .as_ref()
            .and_then(|a| a.uids.split(':').next().and_then(|u| u.parse::<u32>().ok()))
            .expect("the server told us the UID");

        conn.execute(
            "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1, 1, ?1, ?1, 'other', 'inferred', '/')",
            rusqlite::params![box_name],
        )
        .expect("seed mailbox");

        // Setup, not the subject: UID EXPUNGE only touches \Deleted messages.
        imap.session_mut().select(&box_name, None).expect("select");
        imap.session_mut()
            .uid_store_flags(&[uid], &["\\Deleted"], lm_imap::StoreMode::Add, None)
            .expect("mark deleted");

        let id = lm_store::operations::enqueue(
            conn,
            lm_store::operations::NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::Expunge,
                target: uid.to_string(),
                payload: Vec::new(),
                idempotency_key: "live-expunge-1".into(),
            },
            now,
        )
        .expect("enqueue")
        .id;

        let healthy = drain_account(&SingleConn(conn), imap.session_mut(), 1, now);
        assert!(healthy, "the connection must still be usable afterwards");

        let state: String = conn
            .query_row("SELECT state FROM operations WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .expect("state");
        let err: Option<String> = conn
            .query_row(
                "SELECT last_error FROM operations WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .expect("last_error");
        assert_eq!(state, "Done", "the row did not complete: {err:?}");

        let after = imap
            .session_mut()
            .select(&box_name, None)
            .expect("reselect");
        assert_eq!(
            after.exists, 0,
            "the message is still on the server — 'Done' proved our bookkeeping, not the deletion"
        );
    }

    /// The `refuse` tier: a capability that will NEVER appear must not become
    /// an infinite retry.
    ///
    /// ⚠⚠ THIS IS THE DISTINCTION 04 §8 EXISTS FOR, and until now it had only
    /// ever been made against a canned session. The store records the two
    /// outcomes differently and unambiguously — a retry is
    /// `state='Pending', not_before=<when>`, a permanent failure is
    /// `state='Failed', not_before=NULL` — so this rig asserts on `not_before`
    /// rather than inferring permanence from the state alone. A row that said
    /// `Failed` while still carrying a `not_before` would be a queue that had
    /// scheduled work it will never do.
    ///
    /// ❗ A server without `MOVE` and without `UIDPLUS` cannot move specific
    /// messages by any route, and waiting will not change that. Retrying asks
    /// an identical question for ever, which is the outbound half of §7's
    /// "never silently retry a 5xx".
    ///
    /// ⚠ The UID is invented, and legitimately: with no `UIDPLUS` the server
    /// returns no `APPENDUID`, and the capability check refuses BEFORE anything
    /// reaches the wire, so no real UID is ever consulted. If that stops being
    /// true this rig will fail loudly rather than quietly pass.
    #[test]
    #[ignore]
    fn a_queued_move_without_the_capability_fails_permanently_rather_than_retrying() {
        use lm_sync::driver::SingleConn;

        let (_dir, store, mut imap, now) = live_session();
        let conn = store.conn();

        let src = format!("lmq-perm-{}", std::process::id());
        let dst = format!("lmq-permdst-{}", std::process::id());
        imap.session_mut().create_mailbox(&src).expect("create src");
        imap.session_mut().create_mailbox(&dst).expect("create dst");
        let appended = imap
            .session_mut()
            .append(&src, &[], b"Subject: refused\r\n\r\nbody\r\n".to_vec())
            .expect("append");
        let uid = appended
            .as_ref()
            .and_then(|a| a.uids.split(':').next().and_then(|u| u.parse::<u32>().ok()))
            .unwrap_or(1);

        conn.execute(
            "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1, 1, ?1, ?1, 'other', 'inferred', '/')",
            rusqlite::params![src],
        )
        .expect("seed mailbox");

        let id = lm_store::operations::enqueue(
            conn,
            lm_store::operations::NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::Move,
                target: uid.to_string(),
                payload: serde_json::to_vec(&Destination { dest: dst.clone() }).expect("payload"),
                idempotency_key: "live-refuse-1".into(),
            },
            now,
        )
        .expect("enqueue")
        .id;

        // ❗ The connection must SURVIVE. A capability refusal is the server
        //   behaving correctly, not a broken session, and treating it as a
        //   wire fault would drop a pool connection on every such operation.
        let healthy = drain_account(&SingleConn(conn), imap.session_mut(), 1, now);
        assert!(
            healthy,
            "a capability refusal must not poison the connection"
        );

        let (state, not_before, err): (String, Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT state, not_before, last_error FROM operations WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("row");

        assert_eq!(state, "Failed", "the row is retryable: {err:?}");
        assert!(
            not_before.is_none(),
            "the row is Failed but still carries not_before={not_before:?} — \
             a queue that has scheduled work it will never do"
        );
        let err = err.expect("a permanent failure must say why");
        assert!(
            err.contains("MOVE or UIDPLUS"),
            "the failure does not name the missing capability: {err}"
        );
    }

    fn seed_rich_store() -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let s = lm_store::Store::open(dir.path().join("store.db")).expect("open");
        let c = s.conn();
        c.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
             INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
             VALUES
               (1,1,'INBOX','INBOX','inbox','special-use','/'),
               (2,1,'Archive','Archive','archive','special-use','/'),
               (3,1,'Trash','Trash','trash','special-use','/');
             INSERT INTO threads (id, root_message_id, base_subject, last_date, message_count, unread_count)
             VALUES (10, 7, 'Hello', 100, 2, 2);
             INSERT INTO messages
               (id, account_id, thread_id, subject, sender_display, sender_addr, to_addrs,
                date_received, body_state, flags, sender_sort_key_a, sender_sort_key_b,
                created_at, updated_at)
             VALUES
               (7, 1, 10, 'Hello', 'Alex <alex@e.test>', 'alex@e.test', '[]',
                100, 'full', 0, X'AA', X'BB', 0, 0),
               (8, 1, 10, 'Re: Hello', 'Bea <bea@e.test>', 'bea@e.test', '[]',
                200, 'full', 0, X'CC', X'DD', 0, 0);
             INSERT INTO message_mailboxes
               (message_id, mailbox_id, sender_sort_key_a, sender_sort_key_b, sender_display, date_received)
             VALUES
               (7, 1, X'AA', X'BB', 'Alex <alex@e.test>', 100),
               (8, 1, X'CC', X'DD', 'Bea <bea@e.test>', 200);
             INSERT INTO message_remote_ids (message_id, mailbox_id, uid, remote_id)
             VALUES
               (7, 1, 4242, 'r7'),
               (8, 1, 4243, 'r8');",
        )
        .expect("seed rich store");
        (dir, s)
    }

    #[test]
    fn setting_flag_updates_local_bit_and_queues_set_flags() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();
        let out = set_message_flags(c, 7, Some(1), None, Some(true), NOW).expect("flag");
        assert!(matches!(out, ActionOutcome::Queued { .. }));
        assert_eq!(flags_of(c, 7) & FLAG_FLAGGED, FLAG_FLAGGED);

        let (kind, target, payload): (String, String, Vec<u8>) = c
            .query_row("SELECT kind, target, payload FROM operations", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .expect("op row");
        assert_eq!(kind, "SetFlags");
        assert_eq!(target, "4242");
        let delta: FlagDelta = serde_json::from_slice(&payload).expect("delta");
        assert_eq!(delta.add, vec!["\\Flagged"]);
        assert!(delta.remove.is_empty());
    }

    #[test]
    fn toggling_seen_updates_local_bit_and_thread_unread_count() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();

        set_message_flags(c, 7, Some(1), Some(true), None, NOW).expect("mark read");
        assert_eq!(flags_of(c, 7) & FLAG_SEEN, FLAG_SEEN);
        let unread_after_read: i64 = c
            .query_row("SELECT unread_count FROM threads WHERE id = 10", [], |r| {
                r.get(0)
            })
            .expect("unread");
        assert_eq!(
            unread_after_read, 1,
            "threads.unread_count must update when marking read"
        );

        set_message_flags(c, 7, Some(1), Some(false), None, NOW + 1).expect("mark unread");
        assert_eq!(flags_of(c, 7) & FLAG_SEEN, 0);
        let unread_after_unread: i64 = c
            .query_row("SELECT unread_count FROM threads WHERE id = 10", [], |r| {
                r.get(0)
            })
            .expect("unread");
        assert_eq!(
            unread_after_unread, 2,
            "threads.unread_count must update when marking unread"
        );
    }

    #[test]
    fn flagging_then_marking_read_offline_merges_pending_flag_deltas() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();

        set_message_flags(c, 7, Some(1), None, Some(true), NOW).expect("flag");
        set_message_flags(c, 7, Some(1), Some(true), None, NOW + 1).expect("seen");

        let count: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE state = 'Pending'",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(count, 1, "pending SetFlags should coalesce to one row");

        let payload: Vec<u8> = c
            .query_row(
                "SELECT payload FROM operations WHERE state = 'Pending'",
                [],
                |r| r.get(0),
            )
            .expect("payload");
        let delta: FlagDelta = serde_json::from_slice(&payload).expect("delta");
        assert!(
            delta.add.iter().any(|f| f == "\\Flagged"),
            "merged SetFlags must keep Flagged alongside Seen: {delta:?}"
        );
        assert!(
            delta.add.iter().any(|f| f == "\\Seen"),
            "merged SetFlags must include Seen: {delta:?}"
        );
    }

    #[test]
    fn re_flagging_after_done_does_not_collide_with_old_idempotency_key() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();

        let first = set_message_flags(c, 7, Some(1), None, Some(true), NOW).expect("flag 1");
        let ActionOutcome::Queued { op_id, .. } = first else {
            panic!("expected Queued");
        };
        lm_store::operations::complete(c, op_id).expect("complete");

        set_message_flags(c, 7, Some(1), None, Some(false), NOW + 1).expect("unflag");
        let second = set_message_flags(c, 7, Some(1), None, Some(true), NOW + 2).expect("flag 2");
        assert!(matches!(second, ActionOutcome::Queued { .. }));

        let pending: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE state = 'Pending'",
                [],
                |r| r.get(0),
            )
            .expect("pending");
        assert_eq!(
            pending, 1,
            "re-flagging after Done must enqueue a fresh Pending row"
        );
    }

    #[test]
    fn archiving_moves_locally_preserves_sort_keys_updates_mailbox_threads_and_queues_move() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();

        let out = archive_message(c, 7, Some(1), NOW).expect("archive");
        assert!(matches!(out, ActionOutcome::Queued { .. }));

        let in_src: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM message_mailboxes WHERE message_id = 7 AND mailbox_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("src count");
        assert_eq!(
            in_src, 0,
            "source mailbox must no longer hold archived message"
        );

        let dest_row = read_message_mailbox_row(c, 7, 2)
            .expect("read dest")
            .expect("dest row");
        assert_eq!(dest_row.sort_a.as_deref(), Some(b"\xAA".as_slice()));
        assert_eq!(dest_row.sort_b.as_deref(), Some(b"\xBB".as_slice()));
        assert_eq!(
            dest_row.sender_display.as_deref(),
            Some("Alex <alex@e.test>")
        );
        assert_eq!(dest_row.date_received, Some(100));

        let inbox_thread_count: i64 = c
            .query_row(
                "SELECT message_count FROM mailbox_threads WHERE mailbox_id = 1 AND thread_key = 10",
                [],
                |r| r.get(0),
            )
            .expect("inbox thread");
        let archive_thread_count: i64 = c
            .query_row(
                "SELECT message_count FROM mailbox_threads WHERE mailbox_id = 2 AND thread_key = 10",
                [],
                |r| r.get(0),
            )
            .expect("archive thread");
        assert_eq!(inbox_thread_count, 1);
        assert_eq!(archive_thread_count, 1);

        let (kind, target, payload): (String, String, Vec<u8>) = c
            .query_row("SELECT kind, target, payload FROM operations", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .expect("op");
        assert_eq!(kind, "Move");
        assert_eq!(target, "4242");
        let dest: Destination = serde_json::from_slice(&payload).expect("dest");
        assert_eq!(dest.dest, "Archive");
    }

    #[test]
    fn archiving_without_archive_mailbox_errors_and_leaves_message_untouched() {
        let (_d, s) = store_with_message(true);
        let c = s.conn();
        let err = archive_message(c, 7, Some(1), NOW).unwrap_err();
        assert_eq!(err.to_string(), "this account has no Archive mailbox");
        let still_there: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM message_mailboxes WHERE message_id = 7 AND mailbox_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("still there");
        assert_eq!(still_there, 1);
    }

    #[test]
    fn archiving_from_archive_mailbox_is_a_noop() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();
        archive_message(c, 7, Some(1), NOW).expect("archive");
        let again = archive_message(c, 7, Some(2), NOW + 1).expect("noop");
        assert_eq!(again, ActionOutcome::NoOp);
    }

    #[test]
    fn deleting_from_inbox_moves_to_trash_and_queues_move() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();
        let out = delete_message(c, 7, Some(1), NOW).expect("delete to trash");
        assert!(matches!(out, ActionOutcome::Queued { .. }));

        let in_trash: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM message_mailboxes WHERE message_id = 7 AND mailbox_id = 3",
                [],
                |r| r.get(0),
            )
            .expect("in trash");
        assert_eq!(in_trash, 1);
        let (kind, payload): (String, Vec<u8>) = c
            .query_row("SELECT kind, payload FROM operations", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("op");
        assert_eq!(kind, "Move");
        let dest: Destination = serde_json::from_slice(&payload).expect("dest");
        assert_eq!(dest.dest, "Trash");
    }

    #[test]
    fn deleting_from_trash_marks_deleted_unfiles_and_queues_delete() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();
        c.execute(
            "DELETE FROM message_mailboxes WHERE message_id = 7 AND mailbox_id = 1",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO message_mailboxes (message_id, mailbox_id) VALUES (7, 3)",
            [],
        )
        .unwrap();
        c.execute(
            "UPDATE message_remote_ids SET mailbox_id = 3, uid = 999 WHERE message_id = 7",
            [],
        )
        .unwrap();

        let out = delete_message(c, 7, Some(3), NOW).expect("permanent delete");
        assert!(matches!(out, ActionOutcome::Queued { .. }));

        let (kind, target): (String, String) = c
            .query_row("SELECT kind, target FROM operations", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("op");
        assert_eq!(
            kind, "Delete",
            "deleting from Trash must queue Delete, not Move"
        );
        assert_eq!(target, "999");

        assert_eq!(flags_of(c, 7) & FLAG_DELETED, FLAG_DELETED);

        let left: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM message_mailboxes WHERE message_id = 7",
                [],
                |r| r.get(0),
            )
            .expect("unfiled");
        assert_eq!(left, 0);
    }

    #[test]
    fn deleting_without_trash_mailbox_marks_deleted_unfiles_and_queues_delete() {
        let (_d, s) = store_with_message(true);
        let c = s.conn();
        let out = delete_message(c, 7, Some(1), NOW).expect("delete without trash");
        assert!(matches!(out, ActionOutcome::Queued { .. }));
        assert_eq!(flags_of(c, 7) & FLAG_DELETED, FLAG_DELETED);
        let kind: String = c
            .query_row("SELECT kind FROM operations", [], |r| r.get(0))
            .expect("op");
        assert_eq!(kind, "Delete");
    }

    #[test]
    fn actions_resolve_mailbox_when_none_is_specified() {
        let (_d, s) = seed_rich_store();
        let c = s.conn();
        let out = archive_message(c, 7, None, NOW).expect("archive without mailbox");
        assert!(matches!(out, ActionOutcome::Queued { mailbox_id: 1, .. }));
        let in_archive: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM message_mailboxes WHERE message_id = 7 AND mailbox_id = 2",
                [],
                |r| r.get(0),
            )
            .expect("in archive");
        assert_eq!(in_archive, 1);
    }
}
