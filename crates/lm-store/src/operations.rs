//! 04 §8's durable operation queue — the only write path.
//!
//! **No I/O of its own, no threads, no clock.** Every function takes a
//! `&Connection` and, where time matters, a `now: i64` the caller supplies.
//! That is `retention.rs`'s shape and `lm_sync::schedule`'s rule, and it exists
//! for the reason `schedule.rs` states: *"a decision that can only be exercised
//! by standing up a server is a decision nobody tests"*. Ordering, coalescing,
//! backoff deadlines and crash recovery are all pure functions of state passed
//! in, so none of them needs a server or a wall clock to exercise.
//!
//! # ⚠⚠ What lives here and what deliberately does not
//!
//! | piece | where |
//! | --- | --- |
//! | schema, ordering, coalescing, states | **here** |
//! | the backoff *curve* | `lm_sync::schedule::BACKOFF` |
//! | the dispatcher | `lm-app` |
//! | the wire | `lm-smtp` (done) / `lm-imap` (**absent**) |
//!
//! ❗ **`lm-store` is a leaf crate — zero `lm-*` dependencies, deliberately** —
//! so it cannot import the backoff curve. [`defer`] therefore takes an
//! **absolute deadline the caller computed**. The policy stays in one place and
//! the store never learns it, which is how `retention` already works:
//! `sync_engine` computes `secs` and hands it in.
//!
//! # ❗ Six of the eight kinds have no wire behind them
//!
//! `lm-imap` is read-only: its whole command surface is `noop`, `idle`,
//! `select` and `fetch_body`. Of [`OpKind`]'s eight variants only
//! [`OpKind::Submit`] can currently be dispatched, through `lm-smtp`. The queue
//! is still worth having first — a `Move` is only safe *because* something
//! durable replays it — but nothing here should be read as implying the
//! operations can be carried out yet.

use rusqlite::{params, Connection, OptionalExtension};

use crate::StoreError;

/// 04 §8's operation kinds.
///
/// ⚠ Stored as TEXT rather than an integer. A queue row outlives the build that
/// wrote it, and a renumbered enum silently reinterprets every pending
/// operation; a name does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    SetFlags,
    Move,
    Copy,
    Delete,
    Expunge,
    Append,
    Submit,
    CreateMailbox,
}

impl OpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::SetFlags => "SetFlags",
            OpKind::Move => "Move",
            OpKind::Copy => "Copy",
            OpKind::Delete => "Delete",
            OpKind::Expunge => "Expunge",
            OpKind::Append => "Append",
            OpKind::Submit => "Submit",
            OpKind::CreateMailbox => "CreateMailbox",
        }
    }

    /// ⚠ Returns `None` rather than a default. A row whose kind this build does
    /// not recognise was written by a NEWER build, and guessing at it is how a
    /// downgrade corrupts a queue — 06 §4 refuses a newer store outright for
    /// the same reason.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "SetFlags" => OpKind::SetFlags,
            "Move" => OpKind::Move,
            "Copy" => OpKind::Copy,
            "Delete" => OpKind::Delete,
            "Expunge" => OpKind::Expunge,
            "Append" => OpKind::Append,
            "Submit" => OpKind::Submit,
            "CreateMailbox" => OpKind::CreateMailbox,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpState {
    Pending,
    InFlight,
    Done,
    Failed,
}

impl OpState {
    pub fn as_str(self) -> &'static str {
        match self {
            OpState::Pending => "Pending",
            OpState::InFlight => "InFlight",
            OpState::Done => "Done",
            OpState::Failed => "Failed",
        }
    }
}

/// What a caller asks for.
///
/// ⚠ No `seq`, no `state`, no `attempts` — those are the store's to assign. A
/// caller that could set `seq` could break the per-account ordering the
/// account-wide barrier depends on.
#[derive(Debug, Clone)]
pub struct NewOperation {
    pub account_id: i64,
    /// `None` means **account-wide barrier**, not "unordered". See 0011's
    /// header: a `CreateMailbox` has no mailbox yet, and letting a `Move`
    /// overtake the `CreateMailbox` that makes its destination exist is the
    /// failure that reading is chosen to prevent.
    pub mailbox_id: Option<i64>,
    pub kind: OpKind,
    pub target: String,
    pub payload: Vec<u8>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone)]
pub struct Operation {
    pub id: i64,
    pub account_id: i64,
    pub seq: i64,
    pub mailbox_id: Option<i64>,
    pub kind: OpKind,
    pub target: String,
    pub payload: Vec<u8>,
    pub idempotency_key: String,
    pub attempts: u32,
    pub last_error: Option<String>,
}

/// What [`enqueue`] actually did.
///
/// ⚠⚠ Returned rather than logged, **so coalescing is observable**. A queue that
/// silently rewrites what the user asked for, with no way to assert on it, is
/// the estate's recurring shape: a thing that can drift with no check watching
/// it drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueOutcome {
    /// The row that now carries the request — either a new row, or the existing
    /// row this coalesced into.
    pub id: i64,
    /// Set when this request was absorbed by an existing pending row.
    pub coalesced_into: Option<i64>,
    /// Rows this request subsumed and removed.
    pub subsumed: Vec<i64>,
}

// ---------------------------------------------------------------------------
// enqueue
// ---------------------------------------------------------------------------

/// Record a mutation. **Coalescing happens here, not in a separate pass.**
///
/// ⚠⚠ Deliberately not a `coalesce()` the caller remembers to call. §8 says
/// *"Coalescing happens before dispatch"*, and a rule spread across call sites
/// is a rule the next call site forgets — `retention.rs`'s own header makes the
/// same argument (*"a rule spread over four call sites is a rule the fifth site
/// forgets"*), and 0010 chose triggers over call sites for it.
///
/// The rules are **derived from [`lm_sync::schedule::Queue::push`]**, which
/// already solved this shape for the sync scheduler, rather than invented:
///
/// * a later operation on the same target **subsumes** an earlier pending one
///   when it makes it redundant (move→move, move→delete);
/// * ⚠⚠ **the surviving row KEEPS THE EARLIEST `seq`.** This is the
///   load-bearing rule and it is not obvious. If a `Delete` that swallows a
///   queued `Move` took a *new* seq, it would land behind operations the user
///   issued *after* the move, and the collapsed result would apply in an order
///   the user never expressed. The scheduler states the same rule for a milder
///   reason ("does not also send it to the back of its new class").
///
/// ⚠ Only `Pending` rows are eligible. A row already handed to the wire cannot
/// be rewritten.
pub fn enqueue(
    conn: &Connection,
    op: NewOperation,
    now: i64,
) -> Result<EnqueueOutcome, StoreError> {
    // ⚠ Idempotency first. §8's key exists so a replay after an ambiguous
    // failure is safe; here it also makes a double-enqueue a no-op rather than
    // a duplicate operation.
    if let Some((id, seq)) = conn
        .query_row(
            "SELECT id, seq FROM operations WHERE idempotency_key = ?1",
            params![op.idempotency_key],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
    {
        let _ = seq;
        return Ok(EnqueueOutcome {
            id,
            coalesced_into: Some(id),
            subsumed: Vec::new(),
        });
    }

    let subsumed = subsumable(conn, &op)?;

    // The earliest seq of everything this replaces, or a fresh one.
    // ⚠ MAX(seq)+1 is safe only under the store's single-writer discipline.
    let seq: i64 = match subsumed.iter().map(|(_, s)| *s).min() {
        Some(earliest) => earliest,
        None => conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM operations WHERE account_id = ?1",
            params![op.account_id],
            |r| r.get(0),
        )?,
    };

    for (id, _) in &subsumed {
        conn.execute("DELETE FROM operations WHERE id = ?1", params![id])?;
    }

    conn.execute(
        "INSERT INTO operations
           (account_id, seq, mailbox_id, kind, target, payload,
            idempotency_key, attempts, state, created_at, not_before, last_error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 'Pending', ?8, NULL, NULL)",
        params![
            op.account_id,
            seq,
            op.mailbox_id,
            op.kind.as_str(),
            op.target,
            op.payload,
            op.idempotency_key,
            now,
        ],
    )?;

    Ok(EnqueueOutcome {
        id: conn.last_insert_rowid(),
        coalesced_into: None,
        subsumed: subsumed.into_iter().map(|(id, _)| id).collect(),
    })
}

/// Pending rows the incoming operation makes redundant, with their seqs.
///
/// ⚠ Same `target` AND same mailbox only. Two operations on different messages
/// are not the same work however alike they look, and §8's examples are all
/// about one message's history.
fn subsumable(conn: &Connection, op: &NewOperation) -> Result<Vec<(i64, i64)>, StoreError> {
    // Which earlier kinds does this one make redundant?
    let replaces: &[&str] = match op.kind {
        // "a move followed by a move becomes one move to the final destination"
        OpKind::Move => &["Move", "Copy"],
        // "a move followed by a delete becomes a delete"
        OpKind::Delete => &["Move", "Copy", "SetFlags"],
        // "five flag toggles on one message become one SetFlags"
        OpKind::SetFlags => &["SetFlags"],
        // ⚠ The rest coalesce with nothing. Append and Submit each add a
        // distinct message; Expunge and CreateMailbox are not idempotent in the
        // way a repeat would imply.
        _ => &[],
    };
    if replaces.is_empty() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT id, seq, kind FROM operations
          WHERE account_id = ?1
            AND mailbox_id IS ?2
            AND target = ?3
            AND state = 'Pending'
          ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![op.account_id, op.mailbox_id, op.target], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (id, seq, kind) = row?;
        if replaces.contains(&kind.as_str()) {
            out.push((id, seq));
        }
    }
    Ok(out)
}

/// Read one row, refusing a kind this build does not recognise.
///
/// ⚠⚠ `OpKind::parse` returns `None` on purpose and this is the only place that
/// consumes it. An earlier draft of this file wrote `.unwrap_or(OpKind::Submit)`
/// here — a default, directly under a doc comment saying not to default. That
/// would have turned an unrecognised row from a NEWER build into a spurious
/// `Submit`, which is the one outcome 06 §4's downgrade refusal exists to stop.
/// Unknown rows are SKIPPED and left untouched for the build that understands
/// them.
fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Operation>> {
    let kind_raw: String = r.get(4)?;
    let Some(kind) = OpKind::parse(&kind_raw) else {
        return Ok(None);
    };
    Ok(Some(Operation {
        id: r.get(0)?,
        account_id: r.get(1)?,
        seq: r.get(2)?,
        mailbox_id: r.get(3)?,
        kind,
        target: r.get(5)?,
        payload: r.get(6)?,
        idempotency_key: r.get(7)?,
        attempts: r.get::<_, i64>(8)? as u32,
        last_error: r.get(9)?,
    }))
}

// ---------------------------------------------------------------------------
// dispatch
// ---------------------------------------------------------------------------

/// The head of each mailbox's queue that is ready to run now.
///
/// ❗❗ **`state IN ('Pending','InFlight')` in the head-of-queue test is the whole
/// ordering guarantee.** If it considered only `Pending`, an operation whose
/// predecessor is *in flight* would look like the head and dispatch
/// concurrently — a queue that orders correctly right up until it is actually
/// busy. §8 wants per-mailbox ordering precisely because *"move-then-flag and
/// flag-then-move are not equivalent"*.
///
/// ⚠ `mailbox_id IS ?` and `x.mailbox_id IS o.mailbox_id`, never `=`. SQLite's
/// `=` is NULL-propagating, so `=` matches nothing for the barrier rows and
/// each account-wide operation would think it was the head. One character, and
/// it only shows once a `CreateMailbox` is queued.
pub fn ready(conn: &Connection, account_id: i64, now: i64) -> Result<Vec<Operation>, StoreError> {
    // The earliest outstanding account-wide barrier, if any.
    // Future-scheduled `Submit` rows must not block IMAP operations or earlier sends.
    let barrier: Option<i64> = conn.query_row(
        "SELECT MIN(seq) FROM operations
          WHERE account_id = ?1
            AND state IN ('Pending','InFlight')
            AND mailbox_id IS NULL
            AND NOT (kind = 'Submit' AND state = 'Pending' AND not_before IS NOT NULL AND not_before > ?2)",
        params![account_id, now],
        |r| r.get(0),
    )?;

    let mut stmt = conn.prepare(
        "SELECT id, account_id, seq, mailbox_id, kind, target, payload,
                idempotency_key, attempts, last_error
           FROM operations o
          WHERE o.account_id = ?1
            AND o.state = 'Pending'
            AND (o.not_before IS NULL OR o.not_before <= ?2)
            AND (?3 IS NULL OR o.seq <= ?3)
            AND o.seq = (SELECT MIN(seq) FROM operations x
                          WHERE x.account_id  =  o.account_id
                            AND x.mailbox_id IS o.mailbox_id
                            AND x.state IN ('Pending','InFlight')
                            AND NOT (x.kind = 'Submit' AND x.state = 'Pending' AND x.not_before IS NOT NULL AND x.not_before > ?2))
          ORDER BY o.seq",
    )?;
    let rows = stmt.query_map(params![account_id, now, barrier], read_row)?;

    let mut out = Vec::new();
    for row in rows {
        if let Some(op) = row? {
            out.push(op);
        }
    }
    Ok(out)
}

/// Every due `Pending` `Submit` operation for an account, ordered by send time.
///
/// Unlike [`ready`], this deliberately does not apply per-mailbox FIFO
/// head-of-line blocking: an email scheduled for tomorrow must never stall an
/// email the user sends right now.
pub fn ready_submits(
    conn: &Connection,
    account_id: i64,
    now: i64,
) -> Result<Vec<Operation>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, seq, mailbox_id, kind, target, payload,
                idempotency_key, attempts, last_error
           FROM operations
          WHERE account_id = ?1
            AND kind = 'Submit'
            AND state = 'Pending'
            AND (not_before IS NULL OR not_before <= ?2)
          ORDER BY COALESCE(not_before, created_at) ASC, seq ASC",
    )?;
    let rows = stmt.query_map(params![account_id, now], read_row)?;

    let mut out = Vec::new();
    for row in rows {
        if let Some(op) = row? {
            out.push(op);
        }
    }
    Ok(out)
}

/// Claim a row for dispatch.
///
/// ⚠⚠ Returns `false` when the row was **no longer `Pending`** — it had been
/// coalesced away, or another dispatcher took it. The caller must then drop it
/// and re-read, never send it. Returning `()` would make a lost race
/// indistinguishable from a won one, and the operation would go out twice.
pub fn mark_in_flight(conn: &Connection, id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "UPDATE operations SET state = 'InFlight', attempts = attempts + 1
          WHERE id = ?1 AND state = 'Pending'",
        params![id],
    )?;
    Ok(n == 1)
}

/// The operation landed.
pub fn complete(conn: &Connection, id: i64) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE operations SET state = 'Done', last_error = NULL WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

/// Retryable failure — 4xx, or a socket error. **Back to `Pending`, not before
/// `not_before`.**
///
/// ⚠⚠ Separate from [`fail`] rather than `fail(permanent: bool)`. `lm-smtp`
/// already carries `permanent` as a typed field because 04 §7 is emphatic —
/// *"never silently retry a 5xx; a permanent rejection retried in a loop is how
/// users get blocked by their provider"* — and a bool parameter is where that
/// distinction dies: `fail(id, e, true)` says nothing at a call site.
///
/// ❗ `not_before` is **required and absolute**, so "retry with no deadline" —
/// the busy-loop 0011's header names — is not expressible. The caller computes
/// it from `lm_sync::schedule::BACKOFF`; this crate is a leaf and cannot.
pub fn defer(
    conn: &Connection,
    id: i64,
    not_before: i64,
    last_error: &str,
) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE operations SET state = 'Pending', not_before = ?2, last_error = ?3
          WHERE id = ?1",
        params![id, not_before, last_error],
    )?;
    Ok(())
}

/// Permanent failure — 5xx, or anything not retryable by definition.
///
/// ⚠ `last_error` is stored **verbatim**. 04 §7 asks for the server's own text,
/// and a paraphrase is how a user ends up unable to search for the message
/// their provider actually sent them.
pub fn fail(conn: &Connection, id: i64, last_error: &str) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE operations SET state = 'Failed', not_before = NULL, last_error = ?2
          WHERE id = ?1",
        params![id, last_error],
    )?;
    Ok(())
}

/// Hold a pending operation until `not_before` (used by Undo Send).
pub fn hold(conn: &Connection, id: i64, not_before: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "UPDATE operations SET not_before = ?2 WHERE id = ?1 AND state = 'Pending'",
        params![id, not_before],
    )?;
    Ok(n == 1)
}

/// Cancel a pending operation by id. Never deletes `InFlight`, `Done`, or `Failed` rows.
pub fn cancel_pending(conn: &Connection, id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "DELETE FROM operations WHERE id = ?1 AND state = 'Pending'",
        params![id],
    )?;
    Ok(n == 1)
}

/// Requeue a permanently failed operation back to `Pending`. Only affects `Failed` rows.
pub fn retry_failed(conn: &Connection, id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "UPDATE operations
            SET state = 'Pending', not_before = NULL, last_error = NULL
          WHERE id = ?1 AND state = 'Failed'",
        params![id],
    )?;
    Ok(n == 1)
}

/// Delete a permanently failed operation. Only affects `Failed` rows.
pub fn delete_failed(conn: &Connection, id: i64) -> Result<bool, StoreError> {
    let n = conn.execute(
        "DELETE FROM operations WHERE id = ?1 AND state = 'Failed'",
        params![id],
    )?;
    Ok(n == 1)
}

/// Earliest future `not_before` among pending `Submit` operations.
pub fn next_submit_deadline(conn: &Connection, now: i64) -> Result<Option<i64>, StoreError> {
    let deadline: Option<i64> = conn.query_row(
        "SELECT MIN(not_before) FROM operations
          WHERE kind = 'Submit'
            AND state = 'Pending'
            AND not_before IS NOT NULL
            AND not_before > ?1",
        params![now],
        |r| r.get(0),
    )?;
    Ok(deadline)
}

/// Startup recovery: `InFlight` → `Pending`. Returns how many were re-queued.
///
/// ❗❗ **This is the case the whole idempotency story exists for, and §8 does
/// not spell it out.** §8 lists `InFlight` as a state and says nothing about a
/// crash. A process killed mid-dispatch leaves rows claiming to be in flight
/// with nothing flying them — which is exactly §8's *"ambiguous failure (we
/// sent it, we don't know if it landed)"*. Recovery is to re-queue and rely on
/// the idempotency key.
///
/// ⚠ `attempts` is deliberately NOT reset. A row that crashes the process
/// repeatedly must still walk up the backoff curve, or it retries at full speed
/// forever.
pub fn recover_in_flight(conn: &Connection) -> Result<usize, StoreError> {
    let n = conn.execute(
        "UPDATE operations SET state = 'Pending' WHERE state = 'InFlight'",
        [],
    )?;
    Ok(n)
}

/// §8: *"Failure is visible."* The UI's read path.
pub fn failed(conn: &Connection, account_id: i64) -> Result<Vec<Operation>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, account_id, seq, mailbox_id, kind, target, payload,
                idempotency_key, attempts, last_error
           FROM operations
          WHERE account_id = ?1 AND state = 'Failed'
          ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![account_id], read_row)?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(op) = row? {
            out.push(op);
        }
    }
    Ok(out)
}

/// Cheap enough for every scheduler tick.
///
/// ⚠ This is what a `Priority::Outbound` producer would ask. ❗ But only the
/// IMAP kinds belong at that priority — a `Submit` never takes a lease from the
/// engine's pool and never queues there — so this alone does not close
/// `lm_sync::engine`'s "no producer" gap. See the dispatcher notes.
pub fn has_pending(conn: &Connection, account_id: i64, now: i64) -> Result<bool, StoreError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM operations
          WHERE account_id = ?1 AND state = 'Pending'
            AND (not_before IS NULL OR not_before <= ?2)",
        params![account_id, now],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use tempfile::TempDir;

    /// An arbitrary "now" well clear of the epoch, so a `now - x` in any future
    /// rule cannot saturate — the reason `retention`'s tests pick one too.
    const NOW: i64 = 1_800_000_000;

    fn store() -> (TempDir, Store) {
        let dir = TempDir::new().expect("temp dir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        (dir, store)
    }

    /// One account and two mailboxes, so per-mailbox parallelism is testable.
    fn seed(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config,
                secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
             INSERT INTO mailboxes
               (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1,1,'INBOX','INBOX','inbox','special-use','/');
             INSERT INTO mailboxes
               (id, account_id, name, path, role, role_source, delimiter)
             VALUES (2,1,'Archive','Archive','archive','special-use','/');",
        )
        .expect("seed");
    }

    fn op(mailbox: Option<i64>, kind: OpKind, target: &str, key: &str) -> NewOperation {
        NewOperation {
            account_id: 1,
            mailbox_id: mailbox,
            kind,
            target: target.into(),
            payload: Vec::new(),
            idempotency_key: key.into(),
        }
    }

    #[test]
    fn different_mailboxes_replay_in_parallel() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        enqueue(c, op(Some(1), OpKind::SetFlags, "m1", "k1"), NOW).unwrap();
        enqueue(c, op(Some(2), OpKind::SetFlags, "m2", "k2"), NOW).unwrap();

        let r = ready(c, 1, NOW).unwrap();
        assert_eq!(
            r.len(),
            2,
            "§8: operations on different mailboxes replay in parallel"
        );
    }

    #[test]
    fn one_mailbox_yields_only_its_head() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        enqueue(c, op(Some(1), OpKind::SetFlags, "m1", "k1"), NOW).unwrap();
        enqueue(c, op(Some(1), OpKind::SetFlags, "m2", "k2"), NOW).unwrap();

        let r = ready(c, 1, NOW).unwrap();
        assert_eq!(r.len(), 1, "same mailbox replays in sequence");
        assert_eq!(r[0].target, "m1", "and the head is the earliest seq");
    }

    /// ❗❗ THE LOAD-BEARING ONE. If the head-of-queue test looked only at
    /// `Pending`, the successor of an IN-FLIGHT operation would look like the
    /// head and dispatch concurrently — a queue that orders correctly right up
    /// until it is actually busy, which is the state it matters in.
    #[test]
    fn an_in_flight_operation_still_blocks_its_mailbox() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let first = enqueue(c, op(Some(1), OpKind::SetFlags, "m1", "k1"), NOW)
            .unwrap()
            .id;
        enqueue(c, op(Some(1), OpKind::SetFlags, "m2", "k2"), NOW).unwrap();

        assert!(mark_in_flight(c, first).unwrap());

        let r = ready(c, 1, NOW).unwrap();
        assert!(
            r.is_empty(),
            "the successor must NOT become ready while its predecessor is in flight"
        );
    }

    /// ⚠ `mailbox_id IS NULL` is a BARRIER, not "unordered". Uses `IS` not `=`
    /// in the head-of-queue subquery; with `=` the barrier row matches nothing
    /// and every account-wide operation thinks it is the head.
    #[test]
    fn a_null_mailbox_operation_is_an_account_wide_barrier() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        enqueue(c, op(None, OpKind::CreateMailbox, "New", "k1"), NOW).unwrap();
        enqueue(c, op(Some(1), OpKind::SetFlags, "m2", "k2"), NOW).unwrap();
        enqueue(c, op(Some(2), OpKind::SetFlags, "m3", "k3"), NOW).unwrap();

        let r = ready(c, 1, NOW).unwrap();
        assert_eq!(r.len(), 1, "nothing may overtake the barrier");
        assert_eq!(r[0].kind, OpKind::CreateMailbox);
    }

    /// ⚠⚠ The rule inherited from `Queue::push`, and the one whose absence is
    /// silent: a Delete that swallows a queued Move must NOT take a new seq, or
    /// it lands behind operations the user issued AFTER the move.
    #[test]
    fn coalescing_keeps_the_earliest_seq() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        enqueue(c, op(Some(1), OpKind::Move, "msg", "k1"), NOW).unwrap();
        // something the user asked for AFTER the move, elsewhere
        enqueue(c, op(Some(2), OpKind::SetFlags, "other", "k2"), NOW).unwrap();
        let out = enqueue(c, op(Some(1), OpKind::Delete, "msg", "k3"), NOW).unwrap();

        assert_eq!(out.subsumed.len(), 1, "the Move is swallowed by the Delete");

        let seq: i64 = c
            .query_row(
                "SELECT seq FROM operations WHERE id = ?1",
                params![out.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            seq, 1,
            "the Delete inherits the Move's seq, not a fresh one"
        );
    }

    #[test]
    fn a_repeated_idempotency_key_does_not_duplicate() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let a = enqueue(c, op(Some(1), OpKind::Submit, "m", "same"), NOW).unwrap();
        let b = enqueue(c, op(Some(1), OpKind::Submit, "m", "same"), NOW).unwrap();

        assert_eq!(a.id, b.id);
        assert_eq!(b.coalesced_into, Some(a.id));
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM operations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    /// ❗ §8 lists `InFlight` and never says what happens to one after a crash.
    /// This is exactly its own "we sent it, we don't know if it landed".
    #[test]
    fn startup_requeues_in_flight_and_keeps_attempts() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let id = enqueue(c, op(Some(1), OpKind::SetFlags, "m", "k"), NOW)
            .unwrap()
            .id;
        assert!(mark_in_flight(c, id).unwrap());

        assert_eq!(recover_in_flight(c).unwrap(), 1);

        let r = ready(c, 1, NOW).unwrap();
        assert_eq!(r.len(), 1, "it is dispatchable again");
        assert_eq!(
            r[0].attempts, 1,
            "attempts is NOT reset — a row that crashes the process repeatedly \
             must still walk up the backoff curve"
        );
    }

    /// ⚠ A second claim on a row already taken must FAIL, or the operation goes
    /// out twice.
    #[test]
    fn a_row_can_only_be_claimed_once() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let id = enqueue(c, op(Some(1), OpKind::SetFlags, "m", "k"), NOW)
            .unwrap()
            .id;

        assert!(mark_in_flight(c, id).unwrap(), "first claim wins");
        assert!(!mark_in_flight(c, id).unwrap(), "second claim must lose");
    }

    /// ⚠ `defer` requires an ABSOLUTE deadline, so "retry with no deadline" —
    /// the busy-loop — is not expressible. The curve lives in lm-sync; this
    /// crate is a leaf and only stores the answer.
    #[test]
    fn a_deferred_operation_is_invisible_until_its_deadline() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let id = enqueue(c, op(Some(1), OpKind::Submit, "m", "k"), NOW)
            .unwrap()
            .id;
        mark_in_flight(c, id).unwrap();
        defer(c, id, NOW + 30, "451 try again").unwrap();

        assert!(
            ready(c, 1, NOW).unwrap().is_empty(),
            "not before its deadline"
        );
        assert_eq!(
            ready(c, 1, NOW + 30).unwrap().len(),
            1,
            "ready once it passes"
        );
    }

    /// §8: "Failure is visible ... and it does not block the rest of the queue."
    #[test]
    fn a_failed_operation_surfaces_and_does_not_block_the_queue() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let bad = enqueue(c, op(Some(1), OpKind::Submit, "m1", "k1"), NOW)
            .unwrap()
            .id;
        enqueue(c, op(Some(1), OpKind::SetFlags, "m2", "k2"), NOW).unwrap();

        mark_in_flight(c, bad).unwrap();
        fail(c, bad, "550 mailbox unavailable").unwrap();

        let f = failed(c, 1).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(
            f[0].last_error.as_deref(),
            Some("550 mailbox unavailable"),
            "04 §7 wants the server's own text, verbatim"
        );

        let r = ready(c, 1, NOW).unwrap();
        assert_eq!(r.len(), 1, "the rest of the queue moves on");
        assert_eq!(r[0].target, "m2");
    }

    /// ⚠⚠ A row written by a NEWER build must be SKIPPED, never guessed at.
    /// An earlier draft defaulted it to `Submit`, which would have dispatched a
    /// flag change as a message submission.
    #[test]
    fn an_unrecognised_kind_is_skipped_rather_than_defaulted() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        enqueue(c, op(Some(1), OpKind::SetFlags, "m", "k"), NOW).unwrap();
        c.execute("UPDATE operations SET kind = 'SomethingFromTheFuture'", [])
            .unwrap();

        assert!(
            ready(c, 1, NOW).unwrap().is_empty(),
            "an unknown kind must not be dispatched as anything"
        );
    }

    #[test]
    fn hold_defers_pending_row_until_deadline_and_cancel_pending_deletes_only_pending() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let id = enqueue(c, op(Some(1), OpKind::Submit, "m1", "k1"), NOW)
            .unwrap()
            .id;
        assert!(hold(c, id, NOW + 10).unwrap());

        assert!(ready(c, 1, NOW).unwrap().is_empty());
        assert!(ready(c, 1, NOW + 9).unwrap().is_empty());
        assert_eq!(ready(c, 1, NOW + 10).unwrap().len(), 1);

        assert!(cancel_pending(c, id).unwrap());
        assert!(ready(c, 1, NOW + 10).unwrap().is_empty());
        assert!(!cancel_pending(c, id).unwrap());
    }

    #[test]
    fn cancel_pending_refuses_in_flight_or_done_rows() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let id = enqueue(c, op(Some(1), OpKind::Submit, "m1", "k1"), NOW)
            .unwrap()
            .id;
        assert!(mark_in_flight(c, id).unwrap());
        assert!(!cancel_pending(c, id).unwrap());

        complete(c, id).unwrap();
        assert!(!cancel_pending(c, id).unwrap());
    }

    #[test]
    fn next_submit_deadline_returns_earliest_future_pending_submit() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);
        let s1 = enqueue(c, op(Some(1), OpKind::Submit, "m1", "k1"), NOW)
            .unwrap()
            .id;
        let s2 = enqueue(c, op(Some(1), OpKind::Submit, "m2", "k2"), NOW)
            .unwrap()
            .id;
        let f1 = enqueue(c, op(Some(1), OpKind::SetFlags, "m3", "k3"), NOW)
            .unwrap()
            .id;

        hold(c, s1, NOW + 25).unwrap();
        hold(c, s2, NOW + 10).unwrap();
        hold(c, f1, NOW + 2).unwrap();

        assert_eq!(next_submit_deadline(c, NOW).unwrap(), Some(NOW + 10));
        assert_eq!(next_submit_deadline(c, NOW + 10).unwrap(), Some(NOW + 25));
        assert_eq!(next_submit_deadline(c, NOW + 25).unwrap(), None);
    }

    #[test]
    fn retry_failed_and_delete_failed_only_affect_failed_rows() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);

        let pending_id = enqueue(c, op(Some(1), OpKind::Submit, "m1", "k1"), NOW)
            .unwrap()
            .id;
        let failed_id = enqueue(c, op(Some(1), OpKind::Submit, "m2", "k2"), NOW)
            .unwrap()
            .id;
        let failed_del_id = enqueue(c, op(Some(1), OpKind::Submit, "m3", "k3"), NOW)
            .unwrap()
            .id;

        fail(c, failed_id, "550 rejected").unwrap();
        fail(c, failed_del_id, "550 gone").unwrap();

        assert!(!retry_failed(c, pending_id).unwrap());
        assert!(!delete_failed(c, pending_id).unwrap());

        assert!(retry_failed(c, failed_id).unwrap());
        assert!(!retry_failed(c, failed_id).unwrap());
        let (state, err): (String, Option<String>) = c
            .query_row(
                "SELECT state, last_error FROM operations WHERE id = ?1",
                [failed_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "Pending");
        assert!(err.is_none());

        assert!(delete_failed(c, failed_del_id).unwrap());
        assert!(!delete_failed(c, failed_del_id).unwrap());
    }

    #[test]
    fn a_future_scheduled_submit_does_not_block_later_submits_or_imap_ops() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c);

        let future_a = enqueue(c, op(Some(1), OpKind::Submit, "a", "ka"), NOW)
            .unwrap()
            .id;
        hold(c, future_a, NOW + 3600).unwrap();

        let soon_b = enqueue(c, op(Some(1), OpKind::Submit, "b", "kb"), NOW)
            .unwrap()
            .id;
        hold(c, soon_b, NOW + 10).unwrap();

        let flag_op = enqueue(c, op(Some(1), OpKind::SetFlags, "m", "kf"), NOW)
            .unwrap()
            .id;

        let imap_ready = ready(c, 1, NOW).unwrap();
        assert_eq!(imap_ready.len(), 1);
        assert_eq!(imap_ready[0].id, flag_op);

        assert!(ready_submits(c, 1, NOW).unwrap().is_empty());

        let due_b = ready_submits(c, 1, NOW + 10).unwrap();
        assert_eq!(due_b.len(), 1);
        assert_eq!(due_b[0].id, soon_b);

        let due_both = ready_submits(c, 1, NOW + 3600).unwrap();
        assert_eq!(due_both.len(), 2);
        assert_eq!(due_both[0].id, soon_b);
        assert_eq!(due_both[1].id, future_a);
    }
}
