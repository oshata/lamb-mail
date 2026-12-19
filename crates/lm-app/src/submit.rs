//! The Submit dispatcher — where the operation queue meets the SMTP wire.
//!
//! 04 §7's pipeline is `compose → validate → enqueue → hold → submit → record`.
//! `lm_store::operations` is the *enqueue/hold* half and `lm-smtp` is the
//! *submit* half; until this module existed **neither had a caller**. Slice 1
//! built the wire, slice 2a built the queue, and `lm-smtp` had no dependents at
//! all. This is the edge that joins them.
//!
//! # ⚠⚠ THIS DOES NOT CLOSE `engine.rs`'s "no producer" BULLET
//!
//! `docs/spike/opqueue-dispatcher-2026-09-03-s35.md` is explicit, and it is
//! worth repeating here because the next reader will otherwise assume it did:
//! `Priority::Outbound` is a priority in the **sync engine's own job queue**,
//! and it means *IMAP work competing for the engine's connections*. **A
//! `Submit` never touches the engine, never takes a lease, and never queues at
//! any priority.** It runs beside the engine, not inside it, because `lm-sync`
//! does not depend on `lm-smtp` and must not.
//!
//! ❗ So `engine.rs:107`'s missing-producer bullet is exactly as true after this
//! module as before it. The producer arrives with the **IMAP** dispatcher, and
//! that is blocked on slice 2b — six of eight `OpKind`s still have no wire.
//!
//! # What a `Submit` row carries
//!
//! `OpKind::Submit` coalesces with nothing (`operations.rs`'s `subsumable`
//! returns `&[]` for it), so `target` is free for this module to define:
//!
//! - **`target`** — the SMTP *envelope*, as JSON: `{"from":"…","to":["…"]}`.
//!   ⚠ The envelope, NOT the headers. RFC 5322 `To:` and the RCPT list differ
//!   whenever anyone is Bcc'd, and taking recipients from the message body is
//!   how a Bcc becomes visible or a delivery silently goes missing.
//! - **`payload`** — the RFC 5322 message, byte for byte, as DATA.
//!
//! # ⚠ The seam, and why it is not a trait
//!
//! [`submit_once`] takes the send step as a closure. That is a **test seam**,
//! not an abstraction: the design doc warns against putting `Submit` behind a
//! trait because there is one wire and six absent ones, and *"an abstraction
//! designed against a single example"* is a shape this estate keeps paying for.
//! A closure lets the decision logic be tested exhaustively with no socket,
//! while committing to nothing about what the other kinds will need.

use lm_store::operations;
use lm_store::StoreError;
use lm_sync::account::Submission;
use rusqlite::Connection;

/// What the dispatcher decided to do with one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    /// Retry after `when` (a unix timestamp), recording why.
    Defer {
        when: i64,
        text: String,
    },
    /// Terminal. `text` is surfaced to the user verbatim.
    Fail {
        text: String,
    },
}

/// The SMTP envelope carried in `Operation::target`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Envelope {
    pub from: String,
    pub to: Vec<String>,
}

/// Why a queued row could not even be attempted.
///
/// ⚠ Separate from [`Outcome`] because these are faults in the ROW, decided
/// before any server is contacted. Folding them into `Fail` would work, but it
/// would make "the server rejected this" and "we wrote this row wrong"
/// indistinguishable in the failure list the user reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowFault {
    BadEnvelope(String),
    NoRecipients,
}

impl std::fmt::Display for RowFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RowFault::BadEnvelope(e) => write!(f, "the queued envelope is not readable: {e}"),
            RowFault::NoRecipients => f.write_str("the queued envelope names no recipient"),
        }
    }
}

impl Envelope {
    /// Parse and validate one row's envelope.
    ///
    /// ⚠ An empty recipient list is refused here rather than handed to
    /// `lm-smtp`. A `MAIL FROM` with no `RCPT TO` is a protocol error the
    /// server would answer with a rejection, and a rejection is retried or
    /// surfaced as though the SERVER were at fault. It is not.
    pub fn parse(target: &str) -> Result<Envelope, RowFault> {
        let env: Envelope =
            serde_json::from_str(target).map_err(|e| RowFault::BadEnvelope(e.to_string()))?;
        if env.to.iter().all(|r| r.trim().is_empty()) {
            return Err(RowFault::NoRecipients);
        }
        Ok(env)
    }
}

/// The `Sent` mailbox for an account, if it has one.
///
/// ⚠⚠ THE ORDERING KEY FOR A `Submit`, AND THE SCHEMA FORCES THE CHOICE.
/// `0011` treats `mailbox_id IS NULL` as an **account-wide barrier**, so a
/// `Submit` filed under `NULL` would block every flag change on every mailbox
/// queued behind it — plainly wrong, since a send has nothing to do with
/// marking a message read. Filing it under `Sent` makes the ordering mean
/// something: 04 §7's pipeline ends in *"record"*, and the sent copy is
/// `APPEND`ed to Sent, so a `Submit` and its follow-on `Append` serialise.
///
/// ⚠ Today nothing appends anything — `APPEND` is slice 2b — so the id is
/// carried for a relationship that does not exist yet. That is deliberate and
/// far cheaper than a migration later: rows queued in the meantime would
/// otherwise carry the wrong ordering key for ever.
///
/// ❗ **The fallback is genuinely bad and is said out loud:** an account with no
/// Sent mailbox gets `None`, which IS the barrier. Rare, and a real cost.
pub fn sent_mailbox(
    conn: &Connection,
    account_id: i64,
) -> Result<Option<(i64, String)>, StoreError> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            "SELECT id, path FROM mailboxes WHERE account_id = ?1 AND role = 'sent' ORDER BY id LIMIT 1",
            [account_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?)
}

pub fn sent_mailbox_id(conn: &Connection, account_id: i64) -> Result<Option<i64>, StoreError> {
    Ok(sent_mailbox(conn, account_id)?.map(|(id, _)| id))
}

/// Providers whose SMTP submission servers automatically file a copy into Sent.
pub fn provider_auto_saves_sent(imap_host: &str, smtp_host: &str) -> bool {
    let hosts = [imap_host.trim(), smtp_host.trim()];
    hosts.iter().any(|h| {
        h.eq_ignore_ascii_case("imap.gmail.com")
            || h.eq_ignore_ascii_case("imap.googlemail.com")
            || h.eq_ignore_ascii_case("smtp.gmail.com")
            || h.eq_ignore_ascii_case("smtp.googlemail.com")
            || h.eq_ignore_ascii_case("outlook.office365.com")
            || h.eq_ignore_ascii_case("smtp.office365.com")
            || h.eq_ignore_ascii_case("smtp-mail.outlook.com")
    })
}

/// Queue an IMAP `APPEND` to the account's `Sent` mailbox after SMTP delivery.
pub fn enqueue_sent_append(
    conn: &Connection,
    account_id: i64,
    submit_op_id: i64,
    message: &[u8],
    imap_host: &str,
    smtp_host: &str,
    now: i64,
) -> Result<Option<(i64, i64)>, StoreError> {
    if provider_auto_saves_sent(imap_host, smtp_host) {
        return Ok(None);
    }
    let Some((sent_id, sent_path)) = sent_mailbox(conn, account_id)? else {
        return Ok(None);
    };
    let target = serde_json::to_string(&crate::imap_ops::AppendTarget {
        mailbox: sent_path,
        flags: vec!["\\Seen".into()],
    })
    .map_err(|e| StoreError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
    let out = operations::enqueue(
        conn,
        operations::NewOperation {
            account_id,
            mailbox_id: Some(sent_id),
            kind: operations::OpKind::Append,
            target,
            payload: message.to_vec(),
            idempotency_key: format!("sent-append:{submit_op_id}"),
        },
        now,
    )?;
    Ok(Some((out.id, sent_id)))
}

pub const MAX_UNDO_HOLD_SECS: u32 = 3600;
pub const MAX_SCHEDULE_AHEAD_SECS: i64 = 366 * 24 * 3600;

/// Enqueue a submission, optionally scheduled for `send_at` (unix secs) or held
/// for `hold_secs` (clamped to [`MAX_UNDO_HOLD_SECS`]).
///
/// A future `send_at` takes precedence over `hold_secs` and is clamped to
/// [`MAX_SCHEDULE_AHEAD_SECS`] ahead of `now`.
#[allow(clippy::too_many_arguments)]
pub fn enqueue_submission_scheduled(
    conn: &Connection,
    account_id: i64,
    env: &Envelope,
    message: &[u8],
    idempotency_key: Option<String>,
    now: i64,
    send_at: Option<i64>,
    hold_secs: u32,
) -> Result<operations::EnqueueOutcome, EnqueueError> {
    if env.to.iter().all(|r| r.trim().is_empty()) {
        return Err(EnqueueError::Row(RowFault::NoRecipients));
    }
    if env.from.trim().is_empty() {
        return Err(EnqueueError::Row(RowFault::BadEnvelope(
            "the envelope names no sender".into(),
        )));
    }
    let target = serde_json::to_string(env)
        .map_err(|e| EnqueueError::Row(RowFault::BadEnvelope(e.to_string())))?;

    let key = idempotency_key.unwrap_or_else(|| {
        let mut buf = target.as_bytes().to_vec();
        buf.extend_from_slice(message);
        format!("submit:{}", lm_blob::hash(&buf))
    });

    let not_before: Option<i64> = match send_at {
        Some(ts) if ts > now => Some(ts.min(now.saturating_add(MAX_SCHEDULE_AHEAD_SECS))),
        _ if hold_secs > 0 => {
            Some(now.saturating_add(i64::from(hold_secs.min(MAX_UNDO_HOLD_SECS))))
        }
        _ => None,
    };

    let tx = conn.unchecked_transaction().map_err(StoreError::from)?;
    let out = operations::enqueue(
        &tx,
        operations::NewOperation {
            account_id,
            mailbox_id: sent_mailbox_id(&tx, account_id)?,
            kind: operations::OpKind::Submit,
            target,
            payload: message.to_vec(),
            idempotency_key: key,
        },
        now,
    )?;
    if let Some(ts) = not_before {
        if out.coalesced_into.is_none() {
            operations::hold(&tx, out.id, ts)?;
        }
    }
    tx.commit().map_err(StoreError::from)?;
    Ok(out)
}

/// Enqueue a submission, optionally held for `hold_secs` (clamped to [`MAX_UNDO_HOLD_SECS`]).
pub fn enqueue_submission_held(
    conn: &Connection,
    account_id: i64,
    env: &Envelope,
    message: &[u8],
    idempotency_key: Option<String>,
    now: i64,
    hold_secs: u32,
) -> Result<operations::EnqueueOutcome, EnqueueError> {
    enqueue_submission_scheduled(
        conn,
        account_id,
        env,
        message,
        idempotency_key,
        now,
        None,
        hold_secs,
    )
}

/// Put one composed message on the queue.
///
/// ⚠⚠ THE IDEMPOTENCY KEY DEFAULTS TO A HASH OF THE ENVELOPE AND THE MESSAGE,
/// AND THE CONSEQUENCE IS REAL. `operations::enqueue` answers a repeated key
/// with the EXISTING row, so an identical message enqueued twice is **one**
/// send. That is the right answer for a double-clicked Send button, which is
/// the common case, and the WRONG answer for someone deliberately sending the
/// same bytes twice — they get one message and no error.
/// ❗ So the key is overridable: a caller that knows the draft's identity should
/// pass it and get exactly the semantics it means.
#[cfg(test)]
pub fn enqueue_submission(
    conn: &Connection,
    account_id: i64,
    env: &Envelope,
    message: &[u8],
    idempotency_key: Option<String>,
    now: i64,
) -> Result<operations::EnqueueOutcome, EnqueueError> {
    enqueue_submission_held(conn, account_id, env, message, idempotency_key, now, 0)
}

/// Cancel a held `Pending` `Submit` operation (Undo Send / Recall).
///
/// ⚠ Restricts to `kind = 'Submit' AND state = 'Pending'` so a webview caller
/// cannot delete arbitrary IMAP queue rows or in-flight submissions.
pub fn cancel_submission(conn: &Connection, op_id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "DELETE FROM operations WHERE id = ?1 AND kind = 'Submit' AND state = 'Pending'",
        [op_id],
    )?;
    Ok(n == 1)
}

/// Immediately release a held or scheduled `Pending` `Submit` row for dispatch.
pub fn send_submission_now(conn: &Connection, op_id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "UPDATE operations
            SET not_before = NULL
          WHERE id = ?1 AND kind = 'Submit' AND state = 'Pending'",
        [op_id],
    )?;
    Ok(n == 1)
}

/// Reschedule a `Pending` `Submit` row to send at `send_at` (clamped to `[now, now + MAX_SCHEDULE_AHEAD_SECS]`).
pub fn reschedule_submission(
    conn: &Connection,
    op_id: i64,
    send_at: i64,
    now: i64,
) -> Result<bool, StoreError> {
    let target_ts = send_at
        .max(now)
        .min(now.saturating_add(MAX_SCHEDULE_AHEAD_SECS));
    let n = conn.execute(
        "UPDATE operations
            SET not_before = ?2
          WHERE id = ?1 AND kind = 'Submit' AND state = 'Pending'",
        rusqlite::params![op_id, target_ts],
    )?;
    Ok(n == 1)
}

fn split_addr_header(raw: Option<(String, lm_mime::Quirks)>) -> Vec<String> {
    let Some((val, _)) = raw else {
        return Vec::new();
    };
    val.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("undisclosed-recipients:;"))
        .map(ToString::to_string)
        .collect()
}

/// Recall a `Pending` `Submit` row and save its headers/body into local `drafts`.
///
/// Atomically deletes the queued submission and inserts a draft in a single
/// transaction so a recalled message is never silently lost.
pub fn cancel_submission_to_draft(
    conn: &Connection,
    op_id: i64,
    now: i64,
) -> Result<bool, StoreError> {
    use rusqlite::OptionalExtension;
    let tx = conn.unchecked_transaction().map_err(StoreError::from)?;
    let row: Option<(i64, String, Vec<u8>)> = tx
        .query_row(
            "SELECT account_id, target, payload
               FROM operations
              WHERE id = ?1 AND kind = 'Submit' AND state = 'Pending'",
            [op_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((account_id, target, payload)) = row else {
        return Ok(false);
    };
    let deleted = tx.execute(
        "DELETE FROM operations WHERE id = ?1 AND kind = 'Submit' AND state = 'Pending'",
        [op_id],
    )?;
    if deleted != 1 {
        return Ok(false);
    }

    let headers = lm_mime::parse_headers(&payload, lm_mime::Limits::default());
    let subject = headers
        .decoded("subject")
        .map(|(s, _)| s)
        .unwrap_or_default();
    let in_reply_to = headers
        .decoded("in-reply-to")
        .map(|(s, _)| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let references_hdr = headers
        .decoded("references")
        .map(|(s, _)| s.trim().to_string())
        .unwrap_or_default();

    let to_hdr_present = headers.get("to").is_some();
    let mut to_list = split_addr_header(headers.decoded("to"));
    let cc_list = split_addr_header(headers.decoded("cc"));
    let env_recipients = Envelope::parse(&target).map(|e| e.to).unwrap_or_default();
    let mut bcc_list = Vec::new();
    let mut seen: std::collections::HashSet<String> = to_list
        .iter()
        .chain(cc_list.iter())
        .map(|a| a.to_ascii_lowercase())
        .collect();
    for addr in env_recipients {
        let trimmed = addr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            bcc_list.push(trimmed.to_string());
        }
    }
    if to_list.is_empty() && cc_list.is_empty() && !bcc_list.is_empty() && !to_hdr_present {
        to_list = std::mem::take(&mut bcc_list);
    }

    let msg = lm_mime::parse_message(&payload, lm_mime::Limits::default());
    let walked = msg.root.walk();
    let mut budget = 2 * 1024 * 1024;
    let body_plain = walked
        .iter()
        .find(|p| p.content_type.full() == "text/plain")
        .map(|part| {
            let (bytes, _) = lm_mime::decode_body(&payload, part, &mut budget);
            String::from_utf8_lossy(&bytes).into_owned()
        })
        .unwrap_or_default();
    let body_html = walked
        .iter()
        .find(|p| p.content_type.full() == "text/html")
        .map(|part| {
            let (bytes, _) = lm_mime::decode_body(&payload, part, &mut budget);
            String::from_utf8_lossy(&bytes).into_owned()
        })
        .filter(|h| !h.trim().is_empty());

    let to_addrs = serde_json::to_string(&to_list).unwrap_or_else(|_| "[]".into());
    let cc_addrs = serde_json::to_string(&cc_list).unwrap_or_else(|_| "[]".into());
    let bcc_addrs = serde_json::to_string(&bcc_list).unwrap_or_else(|_| "[]".into());
    let rich_text = body_html.is_some();

    lm_store::drafts::upsert(
        &tx,
        &lm_store::drafts::NewOrUpdateDraft {
            id: None,
            account_id,
            to_addrs,
            cc_addrs,
            bcc_addrs,
            subject,
            body_plain,
            body_html,
            rich_text,
            in_reply_to,
            references_hdr,
        },
        now,
    )?;
    tx.commit().map_err(StoreError::from)?;
    Ok(true)
}

/// Outbound queue item surfaced to the UI when pending, in-flight, or permanently failed.
#[derive(serde::Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct OutboxEntry {
    pub id: i64,
    pub account_id: i64,
    pub to: Vec<String>,
    pub subject: String,
    pub state: String,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub not_before: Option<i64>,
}

/// List outbound `Submit` rows (failed first, then in-flight, then pending ordered by send time).
pub fn list_outbox(conn: &Connection) -> Result<Vec<OutboxEntry>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, target, payload, state, attempts, last_error, created_at, not_before
           FROM operations
          WHERE kind = 'Submit' AND state IN ('Pending', 'InFlight', 'Failed')
          ORDER BY CASE state WHEN 'Failed' THEN 0 WHEN 'InFlight' THEN 1 ELSE 2 END,
                   COALESCE(not_before, created_at) ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Vec<u8>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, u32>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, Option<i64>>(8)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (id, account_id, target, payload, state, attempts, last_error, created_at, not_before) =
            row?;
        let to = Envelope::parse(&target).map(|e| e.to).unwrap_or_default();
        let headers = lm_mime::parse_headers(&payload, lm_mime::Limits::default());
        let subject = headers
            .decoded("subject")
            .map(|(s, _)| s)
            .unwrap_or_default();
        out.push(OutboxEntry {
            id,
            account_id,
            to,
            subject,
            state,
            attempts,
            last_error,
            created_at,
            not_before,
        });
    }
    Ok(out)
}

/// Requeue a permanently failed `Submit` row for immediate retry.
pub fn retry_submission(conn: &Connection, op_id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "UPDATE operations
            SET state = 'Pending', not_before = NULL, last_error = NULL
          WHERE id = ?1 AND kind = 'Submit' AND state = 'Failed'",
        [op_id],
    )?;
    Ok(n == 1)
}

/// Discard a permanently failed `Submit` row from the Outbox.
pub fn discard_submission(conn: &Connection, op_id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "DELETE FROM operations WHERE id = ?1 AND kind = 'Submit' AND state = 'Failed'",
        [op_id],
    )?;
    Ok(n == 1)
}

/// Compute how long the dispatcher should wait before waking for the next held submission.
pub fn next_wait(next_deadline: Option<i64>, now: i64) -> std::time::Duration {
    match next_deadline {
        Some(d) if d > now => std::time::Duration::from_secs(((d - now) as u64).max(1)).min(TICK),
        _ => TICK,
    }
}

/// Why a message could not be queued.
#[derive(Debug)]
pub enum EnqueueError {
    Row(RowFault),
    Store(StoreError),
}

impl From<StoreError> for EnqueueError {
    fn from(e: StoreError) -> Self {
        EnqueueError::Store(e)
    }
}

impl std::fmt::Display for EnqueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnqueueError::Row(r) => write!(f, "{r}"),
            EnqueueError::Store(e) => write!(f, "{e}"),
        }
    }
}

/// The error table, and it is TOTAL.
///
/// ⚠⚠ There is no wildcard arm. `lm_smtp::Error` gains a variant → this stops
/// compiling, which is the point: the alternative is a new failure mode
/// silently inheriting whatever the catch-all happened to say.
///
/// `attempts` is the count BEFORE this attempt, and `now` is passed in rather
/// than read, for the reason `housekeeping_once` states — a clock a test cannot
/// move is a test that cannot check a backoff curve.
pub fn decide(result: Result<(), SendError>, attempts: u32, now: i64) -> Outcome {
    use lm_smtp::Error as E;
    match result {
        Ok(()) => Outcome::Complete,

        // ⚠⚠ CONNECT FAILURES ARE CLASSIFIED SEPARATELY AND NOT FOLDED INTO
        // `lm_smtp::Error`. Mapping them through it is LOSSY in the direction
        // that matters: `ConnectError::Denied` is 10 §5 refusing the host, and
        // squeezed into `Io` it would defer for ever against a host the policy
        // will never allow.
        Err(SendError::Connect(e)) => decide_connect(e, attempts, now),

        Err(SendError::Smtp(e)) => match e {
            // 04 §7: 4xx retries with backoff.
            // ⚠ `permanent` is matched as `false` and `true` rather than bound and
            // branched on, so the bool is exhausted by the compiler too.
            E::Rejected {
                code,
                text,
                permanent: false,
            } => defer(attempts, now, format!("{code} {text}")),

            // ❗ 04 §7: "never silently retry a 5xx; a permanent rejection retried
            // in a loop is how users get blocked by their provider." The server's
            // text is carried VERBATIM.
            E::Rejected {
                code,
                text,
                permanent: true,
            } => Outcome::Fail {
                text: format!("{code} {text}"),
            },

            // A socket, not a verdict.
            E::Io(e) => defer(attempts, now, format!("connection failed: {e}")),

            // ❗ Refusing to authenticate in the clear is not retryable — retrying
            // re-derives the same refusal, and 10 §3 offers no override.
            E::Cleartext(m) => Outcome::Fail {
                text: format!("refused to authenticate on an unencrypted connection: {m}"),
            },

            // No mutually-supported AUTH mechanism. Retrying asks the same question.
            E::NoMechanism(m) => Outcome::Fail {
                text: format!("no supported authentication mechanism: {m}"),
            },

            // ⚠ THE ONE JUDGEMENT CALL, AND IT IS NAMED. The server said something
            // unparseable. That is not a 4xx, so backoff has no authority behind
            // it, and retrying an unparseable exchange in a loop is the shape §7
            // warns about even though §7 names only 5xx. If this proves wrong in
            // practice it is ONE row to change — which is why this is a table.
            E::Protocol(m) => Outcome::Fail {
                text: format!("the server's reply could not be parsed: {m}"),
            },
        },
    }
}

/// Why one attempt could not deliver.
///
/// ⚠ Two sources, kept apart: `lm-smtp` speaks for the SERVER and `lm-tls`
/// speaks for the CONNECTION, and they need opposite treatment often enough
/// that collapsing them loses the distinction the queue is deciding on.
#[derive(Debug)]
pub enum SendError {
    Smtp(lm_smtp::Error),
    Connect(lm_tls::ConnectError),
}

impl From<lm_smtp::Error> for SendError {
    fn from(e: lm_smtp::Error) -> Self {
        SendError::Smtp(e)
    }
}
impl From<lm_tls::ConnectError> for SendError {
    fn from(e: lm_tls::ConnectError) -> Self {
        SendError::Connect(e)
    }
}

/// The connect table, and it is TOTAL for the same reason the SMTP one is.
///
/// ⚠⚠ THE PRINCIPLE THAT DECIDES EACH ROW: *does retrying ask the provider
/// anything?* 04 §7's warning is about a permanent rejection retried into a
/// provider lockout. A failure that never reaches an authenticated exchange
/// cannot lock anyone out — so the question becomes whether a retry could ever
/// succeed, and whether staying silent about it is safe.
pub fn decide_connect(e: lm_tls::ConnectError, attempts: u32, now: i64) -> Outcome {
    use lm_tls::ConnectError as C;
    match e {
        // ❗ 10 §5 refused the host, before a socket was opened. A retry
        // re-derives the identical refusal for ever.
        C::Denied(d) => Outcome::Fail {
            text: format!("the egress policy refuses this host: {d}"),
        },

        // ⚠⚠ FAILS RATHER THAN DEFERS, and it is a judgement worth naming. This
        // is a local fault, so deferring costs the provider nothing — but a
        // send that retries silently for ever is a send the user believes went
        // out. 10 §3's posture is to REFUSE rather than trust everything, and a
        // refusal nobody is shown is indistinguishable from a hang.
        C::NoTrustAnchors => Outcome::Fail {
            text: "the platform trust store has no certificates, so the server's \
                   identity cannot be checked"
                .into(),
        },

        // Configuration. It will not become true by waiting.
        C::BadServerName(h) => Outcome::Fail {
            text: format!("{h:?} is not a name a certificate can be checked against"),
        },

        // ❗❗ A CERTIFICATE THAT DOES NOT VERIFY IS A SECURITY EVENT, NOT A
        // HICCUP. Deferring would retry quietly and leave a possible
        // interception looking like a slow network.
        C::Tls(e) => Outcome::Fail {
            text: format!("the server's certificate was not accepted: {e}"),
        },

        // A socket, not a verdict — the same reading as `lm_smtp::Error::Io`.
        C::Io(e) => defer(attempts, now, format!("connection failed: {e}")),

        // ⚠ THE ONE MIXED ROW. It covers both "the server's STARTTLS failed"
        // and "we refused it" (the pipelining defence). The first is commonly a
        // transient server-side misconfiguration and the second is not, and the
        // variant carries only a string, so they cannot be told apart here.
        // Deferred because it happens before any authentication, so a retry
        // asks the provider nothing it could be punished for.
        C::StartTls(m) => defer(attempts, now, format!("STARTTLS did not complete: {m}")),
    }
}

/// The backoff curve, resolved where the curve and the column can meet.
///
/// ⚠⚠ `lm_sync::schedule::BACKOFF` is the ONE curve, and it is not copied here.
/// `lm-app` depends on both `lm-sync` and `lm-store`, which is precisely why the
/// arithmetic belongs in this crate: the store never learns the policy and stays
/// a leaf, and the curve never acquires a second definition to drift from.
fn defer(attempts: u32, now: i64, text: String) -> Outcome {
    let idx = (attempts as usize).min(lm_sync::schedule::BACKOFF.len() - 1);
    Outcome::Defer {
        when: now + lm_sync::schedule::BACKOFF[idx].as_secs() as i64,
        text,
    }
}

/// What one drain pass did. ⚠ Returned rather than logged, for the reason
/// `EnqueueOutcome` gives: behaviour a test cannot assert on is behaviour that
/// drifts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drained {
    pub completed: usize,
    pub deferred: usize,
    pub failed: usize,
    /// Rows another worker had already claimed between `ready` and
    /// `mark_in_flight`.
    pub lost_races: usize,
}

/// Drain the ready `Submit` rows for one account, once.
///
/// `send` is the seam described in the module docs. It is called at most once
/// per row, only after the row has been claimed.
/// ⚠ `#[cfg(test)]` because it IS test-only, rather than `allow(dead_code)`
/// because a warning is inconvenient. Production drains through
/// [`run_account_once`], which reads with the [`lm_store::Reader`] and writes
/// through [`WriterQueue`] so no lock is held across the network. This is the
/// one-connection convenience the tests want; if a production caller ever
/// appears it moves back out, and the move is the honest signal.
#[cfg(test)]
pub fn submit_once<F>(
    conn: &Connection,
    account_id: i64,
    now: i64,
    send: F,
) -> Result<Drained, StoreError>
where
    F: FnMut(&Envelope, &[u8]) -> Result<(), SendError>,
{
    let rows = operations::ready_submits(conn, account_id, now)?;
    dispatch_rows(&ConnQueue(conn), rows, now, send)
}

/// The two writes a dispatch makes, behind a seam.
///
/// # ⚠⚠ WHY THIS IS A TRAIT, WHEN THE WIRE DELIBERATELY IS NOT
///
/// Not for abstraction — for **lock duration**. The application funnels every
/// write through ONE `lm_store::Writer` thread, so running the loop inside a
/// single `write_blocking` would hold that writer for the whole SMTP
/// conversation: a connect, a TLS handshake, an AUTH round trip and a DATA
/// upload. Ingest, flag changes and everything else would queue behind one slow
/// server. ❗ Splitting the writes lets the network happen with **no lock held
/// at all**, and the writer is taken twice per row for a single statement each.
///
/// ⚠ The same justification `lm_sync::driver::Credentials` gives — *"so the
/// orchestration above it can be tested without a Secret Service"* — applies
/// here: [`ConnQueue`] is one connection for tests, [`WriterQueue`] is the real
/// writer, and there is exactly ONE dispatch loop over both.
pub trait Queue {
    /// `false` means another worker claimed the row first.
    fn claim(&self, id: i64) -> Result<bool, StoreError>;
    fn apply(&self, id: i64, outcome: &Outcome) -> Result<(), StoreError>;
}

/// Record one decision. ⚠ The single place an [`Outcome`] becomes a row state,
/// so the two implementations cannot drift on what "deferred" writes.
pub fn apply_outcome(conn: &Connection, id: i64, outcome: &Outcome) -> Result<(), StoreError> {
    match outcome {
        Outcome::Complete => operations::complete(conn, id),
        Outcome::Defer { when, text } => operations::defer(conn, id, *when, text),
        Outcome::Fail { text } => operations::fail(conn, id, text),
    }
}

/// One connection, taken directly — the shape tests use. ⚠ See
/// [`submit_once`] for why this is `#[cfg(test)]` and not `allow(dead_code)`.
#[cfg(test)]
pub struct ConnQueue<'a>(pub &'a Connection);

#[cfg(test)]
impl Queue for ConnQueue<'_> {
    fn claim(&self, id: i64) -> Result<bool, StoreError> {
        operations::mark_in_flight(self.0, id)
    }
    fn apply(&self, id: i64, outcome: &Outcome) -> Result<(), StoreError> {
        apply_outcome(self.0, id, outcome)
    }
}

/// The application's real writer. ⚠ Each call is one short statement; the
/// network never happens inside one.
pub struct WriterQueue(pub lm_store::Writer);

impl Queue for WriterQueue {
    fn claim(&self, id: i64) -> Result<bool, StoreError> {
        self.0
            .write_blocking(move |conn| operations::mark_in_flight(conn, id))
    }
    fn apply(&self, id: i64, outcome: &Outcome) -> Result<(), StoreError> {
        let outcome = outcome.clone();
        self.0
            .write_blocking(move |conn| apply_outcome(conn, id, &outcome))
    }
}

/// The claim-and-dispatch half, split out from [`submit_once`].
///
/// ⚠⚠ SPLIT SO THE LOST-RACE PATH CAN BE TESTED AT ALL. The first version of
/// this module folded the `ready` read into the loop, and the test named for
/// the double-send guard asserted on a row that `ready` had already filtered
/// out — it passed while exercising nothing, because an `InFlight` row is not
/// ready. **A test that cannot fail for the reason it is named after is the
/// defect this estate keeps rediscovering.** Taking the rows as an argument
/// lets a caller hand in a row it has already claimed, which is exactly the
/// race the guard exists for.
#[cfg(test)]
pub fn dispatch_rows<Q, F>(
    q: &Q,
    rows: Vec<operations::Operation>,
    now: i64,
    send: F,
) -> Result<Drained, StoreError>
where
    Q: Queue + ?Sized,
    F: FnMut(&Envelope, &[u8]) -> Result<(), SendError>,
{
    dispatch_rows_with_hook(q, rows, now, send, |_, _| {})
}

pub fn dispatch_rows_with_hook<Q, F, H>(
    q: &Q,
    rows: Vec<operations::Operation>,
    now: i64,
    mut send: F,
    mut on_complete: H,
) -> Result<Drained, StoreError>
where
    Q: Queue + ?Sized,
    F: FnMut(&Envelope, &[u8]) -> Result<(), SendError>,
    H: FnMut(i64, &[u8]),
{
    let mut out = Drained::default();

    for op in rows {
        if op.kind != operations::OpKind::Submit {
            // ⚠ `ready` is ordered and returns every kind. The other seven have
            // no wire yet (slice 2b), and skipping them here is NOT the same as
            // dispatching them: they stay Pending and keep their place in the
            // ordering. Marking them failed would discard user intent for the
            // sole reason that this build cannot act on it yet.
            continue;
        }

        // ⚠⚠ CLAIM BEFORE SENDING, AND CHECK THE CLAIM. `mark_in_flight`
        // answers false when another worker took the row between `ready` and
        // here. Sending anyway is how one message gets submitted twice.
        if !q.claim(op.id)? {
            out.lost_races += 1;
            continue;
        }

        let env = match Envelope::parse(&op.target) {
            Ok(e) => e,
            Err(fault) => {
                // ⚠ Terminal, and no server was contacted. Deferring a row that
                // is malformed retries a thing that cannot become well-formed.
                q.apply(
                    op.id,
                    &Outcome::Fail {
                        text: fault.to_string(),
                    },
                )?;
                out.failed += 1;
                continue;
            }
        };

        // ❗ THE NETWORK HAPPENS HERE, BETWEEN THE TWO WRITES AND INSIDE
        // NEITHER. See the [`Queue`] docs.
        let outcome = decide(send(&env, &op.payload), op.attempts, now);
        q.apply(op.id, &outcome)?;
        match outcome {
            Outcome::Complete => {
                on_complete(op.id, &op.payload);
                out.completed += 1;
            }
            Outcome::Defer { .. } => out.deferred += 1,
            Outcome::Fail { .. } => out.failed += 1,
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// The wire
// ---------------------------------------------------------------------------

/// What the dispatcher needs to reach a server, resolved once per pass.
///
/// ⚠ `tls` is built once and shared. `lm_tls::client_config` loads the platform
/// trust store, which is not work to repeat per message.
pub struct Wire<'a> {
    pub policy: &'a lm_policy::EgressPolicy,
    pub tls: std::sync::Arc<lm_tls::TlsClientConfig>,
    pub timeout: std::time::Duration,
    /// ⚠ What to say in `EHLO`. A submission server may reject a name it cannot
    /// resolve, and `[127.0.0.1]` is the address literal the live harness uses.
    pub ehlo_name: &'a str,
}

/// Turn a stored secret into an SMTP credential.
///
/// ⚠⚠ THE ACCOUNT'S ONE `secret_handle` IS REUSED FOR SUBMISSION, AND THAT IS A
/// DECISION, NOT AN OVERSIGHT. `SecretRecord`'s own doc names the variant *"IMAP
/// /SMTP `LOGIN` or `AUTHENTICATE PLAIN`"*, so the record type was built
/// expecting exactly this. It is nevertheless an inference: a provider issuing a
/// SEPARATE submission credential will fail to authenticate, and the failure
/// will be a 5xx that reads as the server's fault.
/// ❗ When that needs fixing it is one optional handle on the submission config,
/// not a redesign — which is why it is recorded here rather than guarded against
/// speculatively.
pub fn credential_of<'a>(
    rec: &'a lm_secrets::SecretRecord,
    user: &'a str,
) -> Result<lm_smtp::Credential<'a>, String> {
    match rec {
        lm_secrets::SecretRecord::Password { password } => Ok(lm_smtp::Credential::Password {
            user,
            password: std::str::from_utf8(password.expose())
                .map_err(|_| "the stored password is not valid UTF-8".to_string())?,
        }),
        lm_secrets::SecretRecord::OAuth { access, .. } => Ok(lm_smtp::Credential::OAuth {
            user,
            access_token: std::str::from_utf8(access.expose())
                .map_err(|_| "the stored access token is not valid UTF-8".to_string())?,
        }),
    }
}

/// Connect, authenticate, submit one message, and close.
///
/// ⚠⚠ NO DOWNGRADE PATH. `Security` has no cleartext variant, so the two arms
/// below are the only two transports that exist. A STARTTLS server that fails to
/// upgrade produces `ConnectError::StartTls`, which is an error — never a
/// cleartext session.
///
/// ⚠ `quit()` is issued before the send result is inspected, so a rejected
/// message still closes the session politely rather than dropping the socket on
/// a server that is behaving correctly.
pub fn connect_and_send(
    sub: &Submission,
    cred: &lm_smtp::Credential<'_>,
    wire: &Wire<'_>,
    env: &Envelope,
    message: &[u8],
) -> Result<(), SendError> {
    use lm_sync::account::Security;

    let mut session = match sub.security {
        Security::ImplicitTls => {
            let stream = lm_tls::connect(
                wire.policy,
                &sub.host,
                sub.port,
                wire.tls.clone(),
                wire.timeout,
            )?;
            let duplex = lm_tls::TlsDuplex::new(stream);
            lm_smtp::Session::connect(
                duplex.clone(),
                duplex,
                lm_smtp::Transport::ImplicitTls,
                wire.ehlo_name,
            )?
        }
        Security::StartTls => {
            // ⚠ `starttls_connect` performs the greeting, the STARTTLS command
            // and the upgrade, and REFUSES a server that pipelines bytes before
            // the handshake. The cleartext capability list it saw is discarded;
            // `after_starttls` issues a fresh EHLO.
            let stream = lm_smtp::starttls_connect(
                wire.policy,
                &sub.host,
                sub.port,
                wire.tls.clone(),
                wire.timeout,
                wire.ehlo_name,
            )?;
            let duplex = lm_tls::TlsDuplex::new(stream);
            lm_smtp::Session::after_starttls(duplex.clone(), duplex, wire.ehlo_name)?
        }
    };

    session.authenticate(cred)?;
    let to: Vec<&str> = env.to.iter().map(String::as_str).collect();
    let sent = session.send(&env.from, &to, message);
    session.quit();
    sent?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The thread
// ---------------------------------------------------------------------------

/// How often the dispatcher looks for work when nothing wakes it.
///
/// ⚠⚠ A TIMER, NOT A CONDVAR, and the design doc says why in as many words:
/// *"a condvar is tempting and is a race waiting to be written — the timer is
/// duller and provably terminates."* The channel below gives the wake-up for
/// free, exactly as `lm_sync::engine`'s `recv_timeout` does, so an enqueue can
/// still be acted on immediately without anyone hand-rolling a wait.
const TICK: std::time::Duration = std::time::Duration::from_secs(30);

enum Msg {
    /// Something was queued; look now rather than at the next tick.
    Wake,
    Shutdown,
}

/// A running dispatcher.
pub struct Handle {
    tx: std::sync::mpsc::Sender<Msg>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Handle {
    /// Ask for a pass now. ⚠ Best effort: a full or closed channel is not an
    /// error, because the tick will pick the work up regardless.
    pub fn wake(&self) {
        let _ = self.tx.send(Msg::Wake);
    }

    /// ⚠⚠ SENDS THROUGH THE CHANNEL, THEN JOINS — the shape `sync_engine`'s
    /// header argues for. A stop flag alone would leave exit blocked until the
    /// tick expired, and the matrix watchdog gives the app 45 seconds: a clean
    /// shutdown that waits 30 would be scored as one that never stopped.
    pub fn shutdown(mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// One pass over one account: resolve its endpoint and credential, then drain
/// whatever is ready.
///
/// ⚠ Returns `Ok(None)` when the account simply has nothing to do — no
/// submission configuration, or no ready rows. That is not a failure and must
/// not be logged as one.
pub fn run_account_once(
    reader: &lm_store::Reader,
    writer: &lm_store::Writer,
    creds: &crate::shared_creds::SharedCredentials,
    account: &lm_sync::account::Account,
    ehlo_name: &str,
    now: i64,
) -> Result<Option<Drained>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let id = account.id;

    // ⚠ The account-layer error is returned as a VALUE and unwrapped outside,
    // rather than flattened into a `StoreError`. There is no String variant to
    // flatten it into, and inventing one would make "the database failed" and
    // "this account's configuration is wrong" the same error.
    let sub = reader
        .read_blocking(&token, move |conn| Ok(Submission::load(conn, id)))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let Some(sub) = sub else { return Ok(None) };

    let rows = reader
        .read_blocking(&token, move |conn| operations::ready_submits(conn, id, now))
        .map_err(|e| e.to_string())?;
    // ❗ Checked BEFORE the keyring is touched. Asking for a secret when there
    // is nothing to send would provoke an unlock prompt for no reason — the
    // hazard 10 §2.1's "use the mirror to decide whether to LOOK" is about.
    if !rows.iter().any(|r| r.kind == operations::OpKind::Submit) {
        return Ok(None);
    }

    // ⚠⚠ THE REFRESHING SOURCE, NOT THE BARE KEYRING, AND THE FIRST VERSION OF
    // THIS FILE GOT IT WRONG. `KeyringCredentials` reads and does NOT refresh;
    // `refreshing_creds` exists precisely because 10 §2.3's renewal otherwise
    // has no caller but a test — a shape this tree has found five times. With
    // the bare keyring an OAuth account's token expires, the server rejects the
    // AUTH, and `decide` classifies that 5xx as PERMANENT: every queued message
    // dead at the first expiry, which is the exact lockout §2.3 forbids.
    // ⚠ `.get()` is called HERE, after the ready-rows check, so an empty queue
    // still never provokes an unlock prompt.
    let creds = creds.get()?;
    let rec = {
        use lm_sync::driver::Credentials as _;
        creds.fetch(account, now).map_err(|e| e.to_string())?
    };
    let cred = credential_of(&rec, &sub.username)?;
    // ❗❗ THE POLICY ALLOWS THE SUBMISSION HOST, NOT THE IMAP ONE, AND THAT IS A
    // BUG THIS ALMOST SHIPPED WITH. Everywhere else in `lm-app` the egress
    // policy is assembled from `account.host` — the IMAP one (`sync_once.rs:96`)
    // — and `lm_tls::connect` asks the policy BEFORE the socket. Handing that
    // policy here would have refused the SMTP host, and `decide_connect` maps
    // `Denied` to a PERMANENT failure: every message dead for ever, blaming
    // egress policy, on a perfectly good account.
    // ⚠ Built once per pass by [`submission_policy`] and shared with the
    // credential refresh, so a renewal cannot reach a host the send could not.
    let policy = policy_for(&sub.host)?;

    let tls = lm_tls::client_config(&[]).map_err(|e| e.to_string())?;
    let wire = Wire {
        policy: &policy,
        tls,
        timeout: std::time::Duration::from_secs(30),
        ehlo_name,
    };

    let q = WriterQueue(writer.clone());
    let mut sent_copies: Vec<(i64, Vec<u8>)> = Vec::new();
    let drained = dispatch_rows_with_hook(
        &q,
        rows,
        now,
        |env, body| connect_and_send(&sub, &cred, &wire, env, body),
        |op_id, body| sent_copies.push((op_id, body.to_vec())),
    )
    .map_err(|e| e.to_string())?;

    if !sent_copies.is_empty() && !provider_auto_saves_sent(&account.host, &sub.host) {
        let imap_host = account.host.clone();
        let smtp_host = sub.host.clone();
        let mb_ids = writer
            .write_blocking(move |conn| {
                let mut mbs = Vec::new();
                for (submit_id, raw) in &sent_copies {
                    if let Some((_, mb_id)) =
                        enqueue_sent_append(conn, id, *submit_id, raw, &imap_host, &smtp_host, now)?
                    {
                        if !mbs.contains(&mb_id) {
                            mbs.push(mb_id);
                        }
                    }
                }
                Ok(mbs)
            })
            .map_err(|e| e.to_string())?;
        for mb_id in mb_ids {
            crate::sync_engine::notify_outbound(id, mb_id);
        }
    }
    Ok(Some(drained))
}

/// The allowed set for one pass: every configured submission host.
///
/// ⚠ Mode stays `Configured`. A host with no submission block contributes
/// nothing, so an account that cannot send cannot widen the policy either.
fn submission_policy(
    reader: &lm_store::Reader,
    accounts: &[lm_sync::account::Account],
) -> Result<lm_policy::EgressPolicy, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let mut policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    for a in accounts {
        let id = a.id;
        let sub = reader
            .read_blocking(&token, move |conn| Ok(Submission::load(conn, id)))
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        if let Some(sub) = sub {
            policy = policy
                .with(&sub.host, lm_policy::HostKind::MailOrCalendar)
                .map_err(|e| {
                    format!(
                        "account {id}: submission host {:?} is unusable: {e}",
                        sub.host
                    )
                })?;
        }
    }
    Ok(policy)
}

/// The allowed set for ONE send.
fn policy_for(host: &str) -> Result<lm_policy::EgressPolicy, String> {
    lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured)
        .with(host, lm_policy::HostKind::MailOrCalendar)
        .map_err(|e| format!("submission host {host:?} is unusable: {e}"))
}

/// Start the dispatcher on its own OS thread.
///
/// ⚠⚠ A PLAIN `std::thread`, for the three reasons `sync_engine`'s header
/// records and which all apply here unchanged: a blocking SMTP read would
/// starve a tokio worker, `lm-secrets`' keyring calls `block_on`, and
/// `lm_store::Writer::write_blocking` panics inside a runtime **by design**.
/// `spawn_blocking` is not a refuge either — its pool is process-wide, and a
/// loop that lives as long as the application would hold one of its threads for
/// ever.
pub fn spawn(reader: lm_store::Reader, writer: lm_store::Writer, ehlo_name: String) -> Handle {
    let (tx, rx) = std::sync::mpsc::channel::<Msg>();
    let join = std::thread::Builder::new()
        .name("lm-submit".into())
        .spawn(move || {
            loop {
                // ⚠ A bare block, not an `if`. It used to be
                // `if let Some(creds) = ...` around a keyring opened once
                // at startup; the credential source is now built per pass,
                // so there is nothing to test — the block is kept only to
                // scope the pass's locals away from the wait below.
                {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let token = tokio_util::sync::CancellationToken::new();
                    let loaded = reader
                        .read_blocking(&token, move |conn| {
                            Ok(lm_sync::account::Account::load_all(conn))
                        })
                        .map_err(|e| e.to_string())
                        .and_then(|r| r.map_err(|e| e.to_string()));
                    match loaded {
                        Ok(loaded) => {
                            // ⚠⚠ ONE policy for the pass, built from every
                            // account's SUBMISSION host — mirroring
                            // `sync_engine`'s single mail-host policy. It is
                            // also what the credential refresh is checked
                            // against: `shared_creds` clones it into the
                            // wrapper so a token renewal cannot reach a host the
                            // mail connection could not, which is the bypass
                            // 10 §5 exists to prevent.
                            let policy = match submission_policy(&reader, &loaded.ok) {
                                Ok(p) => p,
                                Err(e) => {
                                    eprintln!("lm-mail: submit policy: {e}");
                                    let wait_now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let deadline = reader
                    .read_blocking(&tokio_util::sync::CancellationToken::new(), move |conn| {
                        operations::next_submit_deadline(conn, wait_now)
                    })
                    .ok()
                    .flatten();
                match rx.recv_timeout(next_wait(deadline, wait_now)) {
                                        Ok(Msg::Shutdown)
                                        | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                            break
                                        }
                                        _ => continue,
                                    }
                                }
                            };
                            let creds = crate::shared_creds::SharedCredentials::new(policy);
                            for account in &loaded.ok {
                                match run_account_once(
                                    &reader, &writer, &creds, account, &ehlo_name, now,
                                ) {
                                    Ok(Some(d)) if d.failed > 0 || d.completed > 0 => {
                                        eprintln!(
                                            "lm-mail: submit account {}: {} sent, {} deferred, {} failed",
                                            account.id, d.completed, d.deferred, d.failed
                                        );
                                    }
                                    Ok(_) => {}
                                    Err(e) => eprintln!(
                                        "lm-mail: submit account {}: {e}",
                                        account.id
                                    ),
                                }
                            }
                        }
                        Err(e) => eprintln!("lm-mail: submit could not read accounts: {e}"),
                    }
                }

                let wait_now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let deadline = reader
                    .read_blocking(&tokio_util::sync::CancellationToken::new(), move |conn| {
                        operations::next_submit_deadline(conn, wait_now)
                    })
                    .ok()
                    .flatten();
                match rx.recv_timeout(next_wait(deadline, wait_now)) {
                    Ok(Msg::Shutdown) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        break
                    }
                    Ok(Msg::Wake) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        })
        .expect("spawn lm-submit thread");

    Handle {
        tx,
        join: Some(join),
    }
}

/// The running dispatcher, if there is one.
///
/// ⚠⚠ A `Mutex<Option<_>>` rather than a `OnceLock`, for the reason
/// `sync_engine::ENGINE` gives: [`Handle::shutdown`] consumes the handle, so it
/// has to be TAKEN out. A `OnceLock` could only ever lend it.
static DISPATCHER: std::sync::Mutex<Option<Handle>> = std::sync::Mutex::new(None);

/// Start the dispatcher, replacing any previous one.
///
/// ⚠ Mirrors `sync_engine::start_or_restart` deliberately — the account set can
/// change under both, and two different lifecycles for two threads doing the
/// same kind of work is how one of them gets forgotten.
pub fn start_or_restart(reader: lm_store::Reader, writer: lm_store::Writer, ehlo_name: String) {
    if let Some(old) = DISPATCHER.lock().ok().and_then(|mut g| g.take()) {
        old.shutdown();
    }
    let h = spawn(reader, writer, ehlo_name);
    if let Ok(mut g) = DISPATCHER.lock() {
        *g = Some(h);
    }
}

/// Ask the running dispatcher for a pass now.
///
/// ⚠ Silent when nothing is running: queueing must not fail because the
/// dispatcher is down. The row is durable, and the next start drains it — which
/// is the whole reason 04 §7 separates *enqueue* from *submit*.
pub fn wake() {
    if let Ok(g) = DISPATCHER.lock() {
        if let Some(h) = g.as_ref() {
            h.wake();
        }
    }
}

/// Stop it, if it is running.
pub fn stop() {
    if let Some(h) = DISPATCHER.lock().ok().and_then(|mut g| g.take()) {
        h.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::operations::{NewOperation, OpKind, OpState};
    use lm_store::Store;
    use tempfile::TempDir;

    const NOW: i64 = 1_800_000_000;

    fn store() -> (TempDir, Store) {
        let dir = TempDir::new().expect("temp dir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        (dir, store)
    }

    fn seed(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config,
                secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
             INSERT INTO mailboxes
               (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1,1,'Sent','Sent','sent','special-use','/');",
        )
        .expect("seed");
    }

    const ENV: &str = r#"{"from":"me@example.com","to":["you@example.com"]}"#;

    fn enqueue_submit(conn: &Connection, key: &str) -> i64 {
        operations::enqueue(
            conn,
            NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::Submit,
                target: ENV.to_string(),
                payload: b"Subject: hi\r\n\r\nbody\r\n".to_vec(),
                idempotency_key: key.to_string(),
            },
            NOW,
        )
        .expect("enqueue")
        .id
    }

    fn state_of(conn: &Connection, id: i64) -> String {
        conn.query_row("SELECT state FROM operations WHERE id = ?1", [id], |r| {
            r.get::<_, String>(0)
        })
        .expect("state")
    }

    // --- the error table --------------------------------------------------

    #[test]
    fn a_successful_send_completes() {
        assert_eq!(decide(Ok(()), 0, NOW), Outcome::Complete);
    }

    #[test]
    fn a_4xx_defers_with_backoff_and_a_5xx_fails_verbatim() {
        // ⚠⚠ THE 4xx/5xx SPLIT IS THE WHOLE REASON `permanent` EXISTS. 04 §7:
        // "never silently retry a 5xx".
        let transient = decide(
            Err(SendError::Smtp(lm_smtp::Error::Rejected {
                code: 451,
                text: "try again later".into(),
                permanent: false,
            })),
            0,
            NOW,
        );
        assert_eq!(
            transient,
            Outcome::Defer {
                when: NOW + lm_sync::schedule::BACKOFF[0].as_secs() as i64,
                text: "451 try again later".into(),
            }
        );

        let permanent = decide(
            Err(SendError::Smtp(lm_smtp::Error::Rejected {
                code: 550,
                text: "no such user here".into(),
                permanent: true,
            })),
            0,
            NOW,
        );
        // ❗ Verbatim, including the server's own wording.
        assert_eq!(
            permanent,
            Outcome::Fail {
                text: "550 no such user here".into()
            }
        );
    }

    #[test]
    fn a_socket_failure_defers_because_it_is_not_a_verdict() {
        let o = decide(
            Err(SendError::Smtp(lm_smtp::Error::Io(std::io::Error::other(
                "reset",
            )))),
            0,
            NOW,
        );
        assert!(matches!(o, Outcome::Defer { .. }), "got {o:?}");
    }

    #[test]
    fn cleartext_no_mechanism_and_protocol_all_fail_rather_than_retry() {
        // ⚠ Each of these re-derives the SAME answer on a retry, so a backoff
        // loop would ask a server the same unanswerable question for ever.
        for e in [
            lm_smtp::Error::Cleartext("would send AUTH in clear".into()),
            lm_smtp::Error::NoMechanism("server offers none we support".into()),
            lm_smtp::Error::Protocol("garbage".into()),
        ] {
            let o = decide(Err(SendError::Smtp(e)), 0, NOW);
            assert!(matches!(o, Outcome::Fail { .. }), "got {o:?}");
        }
    }

    #[test]
    fn the_backoff_walks_the_shared_curve_and_saturates_at_its_last_step() {
        // ⚠⚠ Reads `lm_sync::schedule::BACKOFF` rather than restating 30s/1m/
        // 5m/15m. A test that hard-codes the curve stops testing that the
        // dispatcher uses THE curve and starts asserting a copy of it.
        let curve = &lm_sync::schedule::BACKOFF;
        for (attempts, step) in curve.iter().enumerate() {
            let o = decide(
                Err(SendError::Smtp(lm_smtp::Error::Io(std::io::Error::other(
                    "x",
                )))),
                attempts as u32,
                NOW,
            );
            match o {
                Outcome::Defer { when, .. } => {
                    assert_eq!(when, NOW + step.as_secs() as i64)
                }
                other => panic!("attempts {attempts}: {other:?}"),
            }
        }
        // Far past the end — saturates, never indexes out of bounds.
        let o = decide(
            Err(SendError::Smtp(lm_smtp::Error::Io(std::io::Error::other(
                "x",
            )))),
            99_999,
            NOW,
        );
        match o {
            Outcome::Defer { when, .. } => assert_eq!(
                when,
                NOW + curve[curve.len() - 1].as_secs() as i64,
                "a long-failing row must not walk off the end of the curve"
            ),
            other => panic!("{other:?}"),
        }
    }

    // --- the connect table ------------------------------------------------

    #[test]
    fn a_policy_refusal_fails_because_waiting_cannot_change_it() {
        // ❗ 10 §5 refused the host before a socket existed. A retry re-derives
        // the identical refusal for ever.
        let o = decide_connect(
            lm_tls::ConnectError::Denied(lm_policy::Denied::Endpoint {
                host: "smtp.evil.test".into(),
                port: 587,
                mode: lm_policy::EgressMode::Configured,
            }),
            0,
            NOW,
        );
        assert!(matches!(o, Outcome::Fail { .. }), "got {o:?}");
    }

    #[test]
    fn a_certificate_that_does_not_verify_fails_loudly_rather_than_retrying_quietly() {
        // ❗❗ A security event, not a hiccup. Deferring would leave a possible
        // interception looking like a slow network.
        // ✅ COVERED FOR REAL SINCE 2026-09-04. This arm used to be "covered by
        // inspection": `ConnectError::Tls` wraps a `rustls::Error` and `lm-app`
        // did not link rustls. The live rig needed a `CertificateDer` anyway, so
        // rustls became a DEV-dependency — the binary still does not link it —
        // and the row that was an admitted gap is now an assertion.
        let o = decide_connect(
            lm_tls::ConnectError::Tls(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            )),
            0,
            NOW,
        );
        assert!(
            matches!(o, Outcome::Fail { .. }),
            "an unverifiable certificate must FAIL, not retry quietly: {o:?}"
        );

        let o = decide_connect(lm_tls::ConnectError::NoTrustAnchors, 0, NOW);
        assert!(matches!(o, Outcome::Fail { .. }), "got {o:?}");

        let o = decide_connect(
            lm_tls::ConnectError::BadServerName("1.2.3.4".into()),
            0,
            NOW,
        );
        assert!(matches!(o, Outcome::Fail { .. }), "got {o:?}");
    }

    #[test]
    fn a_connect_socket_error_and_a_starttls_failure_both_defer() {
        // ⚠ Both happen BEFORE any authenticated exchange, so a retry asks the
        // provider nothing it could punish us for — the principle the connect
        // table is decided on.
        let o = decide_connect(
            lm_tls::ConnectError::Io(std::io::Error::other("refused")),
            0,
            NOW,
        );
        assert!(matches!(o, Outcome::Defer { .. }), "got {o:?}");

        let o = decide_connect(
            lm_tls::ConnectError::StartTls("not advertised".into()),
            0,
            NOW,
        );
        assert!(matches!(o, Outcome::Defer { .. }), "got {o:?}");
    }

    #[test]
    fn a_connect_failure_reaches_the_queue_through_decide_not_only_decide_connect() {
        // ⚠⚠ THE WIRING ROW. `decide` must ROUTE a Connect error to the connect
        // table. An earlier shape folded connect errors into `lm_smtp::Error`,
        // where a policy refusal would have become `Io` and deferred for ever.
        let o = decide(
            Err(SendError::Connect(lm_tls::ConnectError::Denied(
                lm_policy::Denied::Endpoint {
                    host: "h".into(),
                    port: 25,
                    mode: lm_policy::EgressMode::Configured,
                },
            ))),
            0,
            NOW,
        );
        assert!(
            matches!(o, Outcome::Fail { .. }),
            "a policy refusal must not defer: {o:?}"
        );
    }

    // --- the envelope -----------------------------------------------------

    #[test]
    fn an_envelope_round_trips_and_a_malformed_one_is_a_row_fault() {
        assert_eq!(
            Envelope::parse(ENV).unwrap(),
            Envelope {
                from: "me@example.com".into(),
                to: vec!["you@example.com".into()],
            }
        );
        assert!(matches!(
            Envelope::parse("not json"),
            Err(RowFault::BadEnvelope(_))
        ));
    }

    #[test]
    fn an_envelope_with_no_usable_recipient_is_refused_before_any_server_is_told() {
        // ⚠ MAIL FROM with no RCPT TO is a protocol error the server would
        // answer with a rejection — and a rejection reads as the server's
        // fault. It is ours.
        assert_eq!(
            Envelope::parse(r#"{"from":"a@b","to":[]}"#),
            Err(RowFault::NoRecipients)
        );
        assert_eq!(
            Envelope::parse(r#"{"from":"a@b","to":["  "]}"#),
            Err(RowFault::NoRecipients)
        );
    }

    // --- enqueue ----------------------------------------------------------

    fn seed_without_sent(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config,
                secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (2,'u2','T','t2@e','imap','{}','h','{}','{}',0,0);
             INSERT INTO mailboxes
               (id, account_id, name, path, role, role_source, delimiter)
             VALUES (9,2,'INBOX','INBOX','inbox','special-use','/');",
        )
        .expect("seed2");
    }

    fn env() -> Envelope {
        Envelope {
            from: "me@example.com".into(),
            to: vec!["you@example.com".into()],
        }
    }

    fn mailbox_of(conn: &Connection, id: i64) -> Option<i64> {
        conn.query_row(
            "SELECT mailbox_id FROM operations WHERE id = ?1",
            [id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .expect("mailbox_id")
    }

    #[test]
    fn a_queued_send_is_ordered_under_the_sent_mailbox_not_as_a_barrier() {
        // ⚠⚠ `mailbox_id IS NULL` is an ACCOUNT-WIDE BARRIER in 0011. Filing a
        // send there would block every flag change on every mailbox behind it.
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);
        let out = enqueue_submission(conn, 1, &env(), b"msg", None, NOW).expect("enqueue");
        assert_eq!(
            mailbox_of(conn, out.id),
            Some(1),
            "must be filed under Sent"
        );
    }

    #[test]
    fn an_account_with_no_sent_mailbox_falls_back_to_the_barrier_and_that_is_the_known_cost() {
        // ❗ Documented as genuinely bad rather than hidden: this row WILL block
        // other operations for the account until it resolves.
        let (_d, s) = store();
        let conn = s.conn();
        seed_without_sent(conn);
        assert_eq!(sent_mailbox_id(conn, 2).expect("lookup"), None);
        let out = enqueue_submission(conn, 2, &env(), b"msg", None, NOW).expect("enqueue");
        assert_eq!(mailbox_of(conn, out.id), None);
    }

    #[test]
    fn the_same_message_queued_twice_is_one_send_and_an_explicit_key_overrides_that() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);

        // ⚠ The double-clicked Send button: identical bytes coalesce to ONE row.
        let a = enqueue_submission(conn, 1, &env(), b"same", None, NOW).expect("a");
        let b = enqueue_submission(conn, 1, &env(), b"same", None, NOW).expect("b");
        assert_eq!(a.id, b.id, "identical content must not queue twice");

        // ❗ And the deliberate resend, which the default would silently swallow.
        let c =
            enqueue_submission(conn, 1, &env(), b"same", Some("draft-7".into()), NOW).expect("c");
        assert_ne!(c.id, a.id, "an explicit key must queue a distinct send");
    }

    #[test]
    fn a_send_with_no_recipient_or_no_sender_is_refused_at_the_queue() {
        // ⚠ Refused on the way IN. A row that cannot be sent should never
        // occupy the queue and then fail at dispatch, where it reads as the
        // server's fault.
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);

        let no_to = Envelope {
            from: "me@e".into(),
            to: vec![" ".into()],
        };
        assert!(matches!(
            enqueue_submission(conn, 1, &no_to, b"m", None, NOW),
            Err(EnqueueError::Row(RowFault::NoRecipients))
        ));

        let no_from = Envelope {
            from: "  ".into(),
            to: vec!["you@e".into()],
        };
        assert!(matches!(
            enqueue_submission(conn, 1, &no_from, b"m", None, NOW),
            Err(EnqueueError::Row(RowFault::BadEnvelope(_)))
        ));
    }

    #[test]
    fn enqueue_then_dispatch_is_one_unbroken_path_from_compose_to_the_wire() {
        // ✅ THE JOIN. This is the whole point of the module: the queue half and
        // the wire half, exercised end to end in one test.
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);

        let id = enqueue_submission(conn, 1, &env(), b"Subject: x\r\n\r\nhi\r\n", None, NOW)
            .expect("enqueue")
            .id;

        let mut sent: Vec<(String, Vec<String>, Vec<u8>)> = Vec::new();
        let out = submit_once(conn, 1, NOW, |e, body| {
            sent.push((e.from.clone(), e.to.clone(), body.to_vec()));
            Ok(())
        })
        .expect("drain");

        assert_eq!(out.completed, 1);
        assert_eq!(state_of(conn, id), OpState::Done.as_str());
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "me@example.com");
        assert_eq!(sent[0].1, vec!["you@example.com".to_string()]);
        assert_eq!(sent[0].2, b"Subject: x\r\n\r\nhi\r\n".to_vec());
    }

    // --- the drain --------------------------------------------------------

    #[test]
    fn a_sent_row_is_completed_and_the_message_reaches_the_wire_unchanged() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);
        let id = enqueue_submit(conn, "k1");

        let mut seen: Vec<(Envelope, Vec<u8>)> = Vec::new();
        let out = submit_once(conn, 1, NOW, |env, body| {
            seen.push((env.clone(), body.to_vec()));
            Ok(())
        })
        .expect("drain");

        assert_eq!(out.completed, 1);
        assert_eq!(state_of(conn, id), OpState::Done.as_str());
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0.to, vec!["you@example.com".to_string()]);
        // ❗ Byte for byte. The queue is not allowed to rewrite the message.
        assert_eq!(seen[0].1, b"Subject: hi\r\n\r\nbody\r\n".to_vec());
    }

    #[test]
    fn a_transient_rejection_defers_the_row_rather_than_burning_it() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);
        let id = enqueue_submit(conn, "k1");

        let out = submit_once(conn, 1, NOW, |_, _| {
            Err(SendError::Smtp(lm_smtp::Error::Rejected {
                code: 451,
                text: "later".into(),
                permanent: false,
            }))
        })
        .expect("drain");

        assert_eq!(out.deferred, 1);
        assert_eq!(state_of(conn, id), OpState::Pending.as_str());
        // ⚠ And it is NOT ready again at the same instant — the backoff is real.
        let again = operations::ready(conn, 1, NOW).expect("ready");
        assert!(
            again.iter().all(|o| o.id != id),
            "a deferred row must not come straight back"
        );
    }

    #[test]
    fn a_permanent_rejection_fails_the_row_and_keeps_the_servers_words() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);
        let id = enqueue_submit(conn, "k1");

        let out = submit_once(conn, 1, NOW, |_, _| {
            Err(SendError::Smtp(lm_smtp::Error::Rejected {
                code: 550,
                text: "mailbox unavailable".into(),
                permanent: true,
            }))
        })
        .expect("drain");

        assert_eq!(out.failed, 1);
        assert_eq!(state_of(conn, id), OpState::Failed.as_str());
        let err: String = conn
            .query_row(
                "SELECT last_error FROM operations WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .expect("last_error");
        assert!(err.contains("mailbox unavailable"), "got {err:?}");
    }

    #[test]
    fn a_malformed_envelope_fails_without_contacting_a_server() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);
        let id = operations::enqueue(
            conn,
            NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::Submit,
                target: "{{{ not json".into(),
                payload: b"x".to_vec(),
                idempotency_key: "k-bad".into(),
            },
            NOW,
        )
        .expect("enqueue")
        .id;

        let mut called = false;
        let out = submit_once(conn, 1, NOW, |_, _| {
            called = true;
            Ok(())
        })
        .expect("drain");

        assert!(!called, "a row we cannot read must not reach the network");
        assert_eq!(out.failed, 1);
        assert_eq!(state_of(conn, id), OpState::Failed.as_str());
    }

    #[test]
    fn the_seven_kinds_with_no_wire_are_left_pending_not_failed() {
        // ⚠⚠ Slice 2b has not happened. Skipping is NOT dispatching: these rows
        // keep their place in the ordering. Failing them would discard the
        // user's intent because this build cannot act on it yet.
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);
        let id = operations::enqueue(
            conn,
            NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::SetFlags,
                target: "m1".into(),
                payload: b"\\Seen".to_vec(),
                idempotency_key: "k-flags".into(),
            },
            NOW,
        )
        .expect("enqueue")
        .id;

        let mut called = false;
        let out = submit_once(conn, 1, NOW, |_, _| {
            called = true;
            Ok(())
        })
        .expect("drain");

        assert!(!called, "a SetFlags must not be handed to the SMTP wire");
        assert_eq!(out, Drained::default(), "nothing was dispatched");
        assert_eq!(state_of(conn, id), OpState::Pending.as_str());
    }

    #[test]
    fn a_row_already_claimed_elsewhere_is_counted_as_a_lost_race_and_not_sent_twice() {
        // ❗❗ THE DOUBLE-SEND GUARD. `mark_in_flight` answering false means
        // another worker claimed the row between `ready` and here. Sending
        // anyway submits one message TWICE, and no retry can undo that.
        //
        // ⚠⚠ THIS TEST USES `dispatch_rows`, NOT `submit_once`, AND THAT IS THE
        // WHOLE POINT. An earlier version called `submit_once` and asserted the
        // counters were zero — which they were, because `ready` never returns
        // an `InFlight` row, so the branch under test was never reached. It
        // passed without exercising anything. Handing the row in directly is
        // the only way to stand in the race's shoes.
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn);
        let id = enqueue_submit(conn, "k1");

        // Read it while it is genuinely ready...
        let rows = operations::ready(conn, 1, NOW).expect("ready");
        assert_eq!(rows.len(), 1, "the row must be ready before the race");

        // ...then let the "other worker" win, exactly as it would in flight.
        assert!(operations::mark_in_flight(conn, id).expect("other worker claims"));

        let mut called = false;
        let out = dispatch_rows(&ConnQueue(conn), rows, NOW, |_, _| {
            called = true;
            Ok(())
        })
        .expect("dispatch");

        assert!(!called, "a row we lost the race for must NOT be sent");
        assert_eq!(out.lost_races, 1, "the lost race must be counted");
        assert_eq!(out.completed, 0);
    }

    // --- the live rig -----------------------------------------------------

    /// The dispatcher against a REAL Postfix — `packaging/smtp-live.sh`.
    ///
    /// ⚠⚠ `#[ignore]`, so `cargo test` never needs a server. That is the same
    /// rule the estate's live rigs follow — *"it needs a server listening on a
    /// port, which `cargo test` must never require"* — reached a different way,
    /// because those rigs are EXAMPLES and `lm-app` has no library target: it is
    /// `[[bin]]` only, so nothing outside the crate can name `submit::`. An
    /// ignored test is the only door in.
    /// ❗ The structural fix is to lift the dispatcher into its own crate, where
    /// it could be an example like every other live rig. Recorded, not done.
    ///
    /// ⚠ Everything a mock cannot supply is here: a real TLS upgrade, a real
    /// SASL exchange, a real 250, and a real queue row moving to `Done`.
    #[test]
    #[ignore]
    fn a_queued_message_reaches_a_real_postfix_and_the_row_completes() {
        let host = std::env::var("SUBMIT_LIVE_HOST").expect("SUBMIT_LIVE_HOST");
        let port: u16 = std::env::var("SUBMIT_LIVE_PORT")
            .expect("SUBMIT_LIVE_PORT")
            .parse()
            .expect("port");
        let user = std::env::var("SUBMIT_LIVE_USER").expect("SUBMIT_LIVE_USER");
        let pass = std::env::var("SUBMIT_LIVE_PASS").expect("SUBMIT_LIVE_PASS");
        let ca = std::env::var("SUBMIT_LIVE_CA").expect("SUBMIT_LIVE_CA");

        let (_d, s) = store();
        let conn = s.conn();
        // ⚠ The submission endpoint goes in as JSON and comes back through
        // `Submission::load`, so this exercises the CONFIG path too rather than
        // hand-building the struct the dispatcher would never see in production.
        let proto = format!(
            r#"{{"imap":{{"host":"imap.invalid","security":"implicit_tls"}},
                 "submission":{{"host":"{host}","port":{port},"security":"start_tls","username":"{user}"}}}}"#
        );
        conn.execute(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config,
                secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (1,'u','T',?1,'imap',?2,'h','{}','{}',0,0)",
            rusqlite::params![user, proto],
        )
        .expect("seed account");
        conn.execute_batch(
            "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1,1,'Sent','Sent','sent','special-use','/');",
        )
        .expect("seed sent");

        let sub = Submission::load(conn, 1)
            .expect("load")
            .expect("configured");
        assert_eq!(sub.port, port);

        let env = Envelope {
            from: user.clone(),
            to: vec!["someone@example.test".into()],
        };
        let body = b"From: Test <test@example.test>\r\n\
                     To: Someone <someone@example.test>\r\n\
                     Subject: through the queue\r\n\
                     \r\n\
                     queued, dispatched, delivered\r\n";
        let id = enqueue_submission(conn, 1, &env, body, None, NOW)
            .expect("enqueue")
            .id;

        // ⚠ The test CA, exactly as `lm-smtp`'s example does it. Production
        // builds its config with `&[]` — the platform store — and that is the
        // difference this rig deliberately introduces and nothing else.
        let der = std::fs::read(&ca).expect("read CA");
        let tls = lm_tls::client_config(&[rustls::pki_types::CertificateDer::from(der)])
            .expect("client config");
        let policy = policy_for(&sub.host).expect("policy");
        let cred = lm_smtp::Credential::Password {
            user: &user,
            password: &pass,
        };
        let wire = Wire {
            policy: &policy,
            tls,
            timeout: std::time::Duration::from_secs(20),
            ehlo_name: "[127.0.0.1]",
        };

        let rows = operations::ready(conn, 1, NOW).expect("ready");
        assert_eq!(rows.len(), 1, "the queued row must be ready");

        let out = dispatch_rows(&ConnQueue(conn), rows, NOW, |e, b| {
            connect_and_send(&sub, &cred, &wire, e, b)
        })
        .expect("dispatch");

        assert_eq!(
            out.completed,
            1,
            "the message did not complete: {out:?} — last_error: {:?}",
            conn.query_row(
                "SELECT last_error FROM operations WHERE id = ?1",
                [id],
                |r| r.get::<_, Option<String>>(0)
            )
            .ok()
            .flatten()
        );
        assert_eq!(state_of(conn, id), OpState::Done.as_str());
        println!("  ok    a queued message reached a real Postfix and the row is Done");
    }

    #[test]
    fn enqueue_submission_held_is_not_ready_until_hold_expires_and_can_be_cancelled() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let env = Envelope {
            from: "me@e.test".into(),
            to: vec!["you@e.test".into()],
        };
        let out =
            enqueue_submission_held(conn, 1, &env, b"Subject: hi\r\n\r\nhi\r\n", None, NOW, 10)
                .expect("enqueue held");

        assert!(
            operations::ready(conn, 1, NOW).expect("ready").is_empty(),
            "a held submission must not be ready before the undo window expires"
        );
        assert!(operations::ready(conn, 1, NOW + 9)
            .expect("ready")
            .is_empty());
        assert_eq!(
            operations::ready(conn, 1, NOW + 10).expect("ready").len(),
            1
        );

        assert!(cancel_submission(conn, out.id).expect("cancel"));
        assert!(operations::ready(conn, 1, NOW + 10)
            .expect("ready")
            .is_empty());
    }

    #[test]
    fn cancel_submission_does_not_cancel_in_flight_or_non_submit_rows() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let env = Envelope {
            from: "me@e.test".into(),
            to: vec!["you@e.test".into()],
        };
        let sub = enqueue_submission_held(conn, 1, &env, b"Subject: s\r\n\r\nb\r\n", None, NOW, 10)
            .expect("sub");
        assert!(operations::mark_in_flight(conn, sub.id).expect("in flight"));
        assert!(!cancel_submission(conn, sub.id).expect("cannot cancel in-flight"));

        let imap_op = operations::enqueue(
            conn,
            operations::NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: operations::OpKind::SetFlags,
                target: "42".into(),
                payload: Vec::new(),
                idempotency_key: "non-submit-1".into(),
            },
            NOW,
        )
        .expect("imap");
        assert!(
            !cancel_submission(conn, imap_op.id).expect("cancel"),
            "cancel_submission must refuse non-Submit rows"
        );
        let still_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE id = ?1",
                [imap_op.id],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(still_exists, 1);
    }

    #[test]
    fn next_wait_clamps_to_hold_deadline_and_tick() {
        assert_eq!(next_wait(None, 100), TICK);
        assert_eq!(next_wait(Some(100), 100), TICK);
        assert_eq!(next_wait(Some(105), 100), std::time::Duration::from_secs(5));
        assert_eq!(next_wait(Some(200), 100), TICK);
    }

    #[test]
    fn enqueue_sent_append_queues_seen_append_for_non_autosave_provider() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let msg = b"From: me@e.test\r\nSubject: Hi\r\n\r\nbody\r\n";
        let queued = enqueue_sent_append(
            conn,
            1,
            42,
            msg,
            "imap.fastmail.com",
            "smtp.fastmail.com",
            NOW,
        )
        .expect("enqueue")
        .expect("should queue Sent APPEND");
        assert_eq!(queued.1, 1);

        let (kind, mb, target, payload): (String, Option<i64>, String, Vec<u8>) = conn
            .query_row(
                "SELECT kind, mailbox_id, target, payload FROM operations WHERE id = ?1",
                [queued.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .expect("read append op");
        assert_eq!(kind, OpKind::Append.as_str());
        assert_eq!(mb, Some(1));
        assert_eq!(payload, msg);
        let parsed: crate::imap_ops::AppendTarget =
            serde_json::from_str(&target).expect("structured target");
        assert_eq!(parsed.mailbox, "Sent");
        assert_eq!(parsed.flags, vec!["\\Seen".to_string()]);
    }

    #[test]
    fn enqueue_sent_append_skips_gmail_and_office365_providers() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let msg = b"From: me@gmail.com\r\nSubject: Hi\r\n\r\nbody\r\n";
        for (imap, smtp) in [
            ("imap.gmail.com", "smtp.example.test"),
            ("imap.example.test", "smtp.gmail.com"),
            ("outlook.office365.com", "smtp.office365.com"),
            ("IMAP.GMAIL.COM", "smtp.gmail.com"),
        ] {
            let res = enqueue_sent_append(conn, 1, 99, msg, imap, smtp, NOW).expect("enqueue");
            assert!(
                res.is_none(),
                "auto-saving provider must not queue a duplicate Sent APPEND ({imap}, {smtp})"
            );
        }
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE kind = 'Append'",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(
            count, 0,
            "auto-saving provider must not queue a duplicate Sent APPEND"
        );
    }

    #[test]
    fn enqueue_sent_append_is_idempotent_on_same_submit_id() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let msg = b"From: me@e.test\r\nSubject: Hi\r\n\r\nbody\r\n";
        let first = enqueue_sent_append(conn, 1, 77, msg, "imap.test", "smtp.test", NOW)
            .expect("first")
            .expect("queued");
        let second = enqueue_sent_append(conn, 1, 77, msg, "imap.test", "smtp.test", NOW + 1)
            .expect("second")
            .expect("coalesced");
        assert_eq!(first.0, second.0);
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE kind = 'Append'",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn outbox_retry_requeues_only_failed_submit_rows() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let env = Envelope {
            from: "me@e.test".into(),
            to: vec!["you@e.test".into()],
        };
        let failed_op = enqueue_submission(
            conn,
            1,
            &env,
            b"From: me@e.test\r\nSubject: Bounce\r\n\r\nhi\r\n",
            Some("outbox-failed-1".into()),
            NOW,
        )
        .expect("enqueue failed");
        operations::fail(conn, failed_op.id, "550 5.1.1 user unknown").expect("mark failed");

        let pending_op = enqueue_submission_held(
            conn,
            1,
            &env,
            b"From: me@e.test\r\nSubject: Held\r\n\r\nhi\r\n",
            Some("outbox-pending-1".into()),
            NOW,
            20,
        )
        .expect("enqueue pending");

        let append_op = operations::enqueue(
            conn,
            operations::NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::Append,
                target: "Sent".into(),
                payload: b"Subject: s\r\n\r\nb".to_vec(),
                idempotency_key: "outbox-append-1".into(),
            },
            NOW,
        )
        .expect("append op");
        operations::fail(conn, append_op.id, "NO quota").expect("fail append");

        let outbox = list_outbox(conn).expect("list outbox");
        assert_eq!(outbox.len(), 2);
        assert_eq!(outbox[0].id, failed_op.id);
        assert_eq!(outbox[0].subject, "Bounce");
        assert_eq!(
            outbox[0].last_error.as_deref(),
            Some("550 5.1.1 user unknown")
        );

        assert!(
            !retry_submission(conn, pending_op.id).expect("retry pending"),
            "retry_submission must only requeue Failed Submit rows and clear last_error"
        );
        assert!(
            !retry_submission(conn, append_op.id).expect("retry append"),
            "retry_submission must only requeue Failed Submit rows and clear last_error"
        );
        assert!(
            retry_submission(conn, failed_op.id).expect("retry failed"),
            "retry_submission must only requeue Failed Submit rows and clear last_error"
        );
        assert_eq!(state_of(conn, failed_op.id), "Pending");
        let cleared_err: Option<String> = conn
            .query_row(
                "SELECT last_error FROM operations WHERE id = ?1",
                [failed_op.id],
                |r| r.get(0),
            )
            .expect("err");
        assert!(
            cleared_err.is_none(),
            "retry_submission must only requeue Failed Submit rows and clear last_error"
        );

        assert!(!discard_submission(conn, pending_op.id).expect("discard pending"));
        operations::fail(conn, failed_op.id, "550 again").expect("fail again");
        assert!(discard_submission(conn, failed_op.id).expect("discard failed"));
    }

    #[test]
    fn scheduled_send_and_long_recall_hold_respect_not_before() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let env = Envelope {
            from: "me@e.test".into(),
            to: vec!["you@e.test".into()],
        };
        let send_at = NOW + 7200;
        let sched = enqueue_submission_scheduled(
            conn,
            1,
            &env,
            b"From: me@e.test\r\nSubject: Later\r\n\r\nhi\r\n",
            Some("sched-1".into()),
            NOW,
            Some(send_at),
            0,
        )
        .expect("enqueue scheduled");

        let held = enqueue_submission_scheduled(
            conn,
            1,
            &env,
            b"From: me@e.test\r\nSubject: LongHold\r\n\r\nhi\r\n",
            Some("hold-long-1".into()),
            NOW,
            None,
            9999,
        )
        .expect("enqueue clamped long hold");

        let outbox = list_outbox(conn).expect("list outbox");
        let sched_row = outbox.iter().find(|o| o.id == sched.id).expect("sched row");
        assert_eq!(sched_row.not_before, Some(send_at));
        let held_row = outbox.iter().find(|o| o.id == held.id).expect("held row");
        assert_eq!(
            held_row.not_before,
            Some(NOW + i64::from(MAX_UNDO_HOLD_SECS))
        );

        assert!(operations::ready_submits(conn, 1, NOW + 3599)
            .expect("ready_submits")
            .is_empty());
        let ready_held = operations::ready_submits(conn, 1, NOW + 3600).expect("ready_submits");
        assert_eq!(ready_held.len(), 1);
        assert_eq!(ready_held[0].id, held.id);

        let ready_both = operations::ready_submits(conn, 1, send_at).expect("ready_submits");
        assert_eq!(ready_both.len(), 2);
        assert_eq!(ready_both[0].id, held.id);
        assert_eq!(ready_both[1].id, sched.id);

        // Reschedule pushes outbox deadline forward and rejects non-pending rows.
        let rescheduled_at = NOW + 10_000;
        assert!(reschedule_submission(conn, sched.id, rescheduled_at, NOW).expect("reschedule"));
        assert!(operations::ready_submits(conn, 1, send_at)
            .expect("ready_submits")
            .iter()
            .all(|r| r.id != sched.id));
        assert!(send_submission_now(conn, sched.id).expect("send now"));
        assert!(operations::ready_submits(conn, 1, NOW)
            .expect("ready_submits")
            .iter()
            .any(|r| r.id == sched.id));

        assert!(operations::mark_in_flight(conn, sched.id).expect("claim"));
        assert!(
            !reschedule_submission(conn, sched.id, rescheduled_at, NOW).expect("refuse in-flight")
        );
        assert!(!send_submission_now(conn, sched.id).expect("refuse in-flight"));
    }

    #[test]
    fn cancel_submission_to_draft_restores_message_and_refuses_in_flight() {
        let (_d, store) = store();
        let conn = store.conn();
        seed(conn);
        let env = Envelope {
            from: "me@e.test".into(),
            to: vec!["alice@e.test".into(), "secret@e.test".into()],
        };
        let raw = b"From: me@e.test\r\nTo: alice@e.test\r\nSubject: Recall Me\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello draft body\r\n";
        let op = enqueue_submission_scheduled(
            conn,
            1,
            &env,
            raw,
            Some("recall-draft-1".into()),
            NOW,
            None,
            600,
        )
        .expect("enqueue");

        assert!(cancel_submission_to_draft(conn, op.id, NOW + 5).expect("recall"));
        assert!(list_outbox(conn).expect("outbox").is_empty());
        let drafts = lm_store::drafts::list(conn, 50).expect("drafts");
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].subject, "Recall Me");
        assert!(drafts[0].to_addrs.contains("alice@e.test"));
        assert!(drafts[0].bcc_addrs.contains("secret@e.test"));
        assert!(drafts[0].body_plain.contains("Hello draft body"));

        let inflight = enqueue_submission_scheduled(
            conn,
            1,
            &env,
            raw,
            Some("recall-inflight-1".into()),
            NOW,
            None,
            600,
        )
        .expect("enqueue inflight");
        assert!(operations::mark_in_flight(conn, inflight.id).expect("claim"));
        assert!(!cancel_submission_to_draft(conn, inflight.id, NOW + 5).expect("refuse"));
        assert_eq!(lm_store::drafts::list(conn, 50).expect("drafts").len(), 1);
    }
}
