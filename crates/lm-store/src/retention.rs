//! 06 §5's retention sweep — the half of the store that gives anything back.
//!
//! ❗ **Until this module existed, nothing in Lamb Mail ever reclaimed a byte.**
//! `lm_blob::Blobs::sweep` had been proven since 2026-08-19 and its only
//! callers were its own tests; the message side had no implementation at all.
//! Meanwhile 04 §2.3 took *two* decisions — a `VANISHED` UID **unfiles** a
//! message, and a `UIDVALIDITY` reset **unfiles** a mailbox's worth of them —
//! each on the explicit reasoning that a background sweep would collect the
//! orphans. Both were correct decisions and both wrote a cheque this module is
//! the first to honour.
//!
//! ```text
//!   mark    ── messages in no mailbox        ──▶ messages.unfiled_at = now
//!   unmark  ── marked messages back in one   ──▶ messages.unfiled_at = NULL
//!   collect ── marked, still orphaned, old   ──▶ DELETE, then repair the rollups
//! ```
//!
//! # ⚠⚠ Why this MARKS on one visit and COLLECTS on a later one
//!
//! The delay has to be measured from the moment a row became garbage, not from
//! when it was written — `messages.updated_at` is a year old on a message
//! unfiled a minute ago, so a sweep reading it collects immediately. The
//! obvious fix is to stamp at the moment of unfiling, and it is the wrong shape:
//! there are two production sites that file a message and two that unfile one,
//! and a rule spread over four call sites is a rule the fifth site forgets. So
//! the stamp is an OBSERVATION this module makes, and any future path that
//! files or unfiles a message is covered without knowing the column exists.
//!
//! ⚠ The cost, stated plainly: collection happens up to one sweep interval
//! later than a literal reading of 06 §5 would have it. That is the direction
//! that cannot lose mail.
//!
//! # ⚠⚠ The three orderings that are load-bearing
//!
//! **1. Unmark before mark.** A message re-filed since the last visit must lose
//! its stamp *before* anything reads it, or the clock restarts in the wrong
//! place. This is `lm_blob::Blobs::put`'s mtime touch in SQL — the
//! dedup-shaped bug is a timestamp recording the first event rather than the
//! latest one. It is subtler here than there, because collection re-checks
//! membership anyway, so a stale stamp cannot by itself delete a filed
//! message; what it does is collect a message **two days early** after an
//! unfile / re-file / unfile. `a_refiled_message_does_not_keep_its_unfiled_stamp`.
//!
//! **2. `messages_fts` before `messages`.** The FTS rowid is only reachable
//! through `fts_map`, and `fts_map` has `ON DELETE CASCADE` on the message. So
//! deleting the message first takes the map row with it and leaves the indexed
//! text of deleted mail on disk with **nothing left that can name it** — no
//! error, and a store that keeps the searchable body of every message the user
//! deleted. This is the same shape as `apply_vanished`'s ordering rule, where
//! the memberships are reached through the remote ids.
//!
//! **3. Repair the rollups before deleting empty threads.** A thread is deleted
//! when its last message goes, and `message_count` is what says it is empty.
//!
//! # ⚠⚠ `threads.root_message_id` has NO foreign key
//!
//! 06 §3.2 declares it `INTEGER` with no `REFERENCES`, so deleting a message
//! leaves every thread it rooted pointing at an id that is not there — silently,
//! with no cascade and no constraint to trip. It is re-pointed at the oldest
//! surviving message rather than nulled, because a thread with members and no
//! root is a second broken state rather than a fixed one.
//!
//! # What this module deliberately does not do
//!
//! Checked by `grep` rather than remembered, because this crate has shipped a
//! stale "none of that is here" header before:
//!
//! - **It does not touch blobs.** Deleting a message cascades `message_parts`
//!   away, which is what makes its blobs unreferenced; `lm_blob::Blobs::sweep`
//!   is what unlinks them, 24 hours later, and 06 §1's delay is why that is a
//!   separate step rather than the same one.
//! - **It does not implement 06 §5's sync window.** *"Per-mailbox sync window
//!   (FR-2.9), bodies evicted before headers"* is retention over messages the
//!   user still has filed, which is a policy needing a configuration layer that
//!   does not exist. This module collects only messages that are in **no**
//!   mailbox at all — mail the server has already told us is gone.
//! - **It does not implement the 5 GB attachment LRU cap.** Same reason
//!   `lm-blob` does not: it needs an access record nothing keeps.
//! - **It does not run `PRAGMA incremental_vacuum`.** 06 §5 gates that on the
//!   free-page count exceeding 10% of the database, which is a measurement this
//!   module makes no attempt at. Named so its absence is a conclusion.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

use crate::StoreError;

/// How long a message stays marked before it is collected.
///
/// ⚠ 24 hours, matching `lm_blob::SWEEP_MIN_AGE`, and for a related reason
/// rather than for symmetry: both bound the window in which a row looks like
/// garbage and is not. Here the window is 04 §2.3 step 2's — between
/// `drop_local_uids` and `relink` every message in a recreated mailbox is
/// orphaned, and collecting one mid-reset loses the re-link optimisation
/// silently, because the row counts come out identical either way.
pub const UNFILED_MIN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// What one sweep did.
///
/// ⚠ `marked` and `unmarked` are reported rather than kept internal: a sweep
/// that collects nothing is the normal case, and without these two numbers it
/// is indistinguishable from a sweep whose marking step is broken. The same
/// one-sided-bound problem `Reconciled` has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// Messages newly observed to be in no mailbox.
    pub marked: usize,
    /// Marked messages found back in a mailbox, whose clock was reset.
    pub unmarked: usize,
    /// Messages deleted.
    pub messages_removed: usize,
    /// `messages_fts` rows deleted with them. ⚠ Should equal `messages_removed`
    /// only for messages that were indexed; see `sweep_messages`.
    pub fts_rows_removed: usize,
    /// Threads whose rollup columns were recomputed.
    pub threads_recounted: usize,
    /// Threads whose `root_message_id` pointed at a message that had just gone.
    pub roots_repaired: usize,
    /// Threads deleted because they had no messages left.
    pub threads_removed: usize,
}

/// 06 §5, for messages: collect what has been out of every mailbox long enough.
///
/// `now` is epoch seconds, passed in rather than read from the clock so the
/// delay is testable without waiting a day — the same trade
/// `lm_blob::Blobs::sweep` makes.
///
/// Runs as one transaction: a sweep that deleted messages and then failed to
/// repair the rollups would leave threads counting mail that is not there,
/// which is worse than not sweeping.
pub fn sweep_messages(conn: &Connection, now: i64) -> Result<RetentionReport, StoreError> {
    let tx = conn.unchecked_transaction()?;

    // 1. Unmark. ⚠ FIRST — see the module docs, ordering rule 1.
    let unmarked = tx.execute(
        "UPDATE messages SET unfiled_at = NULL
          WHERE unfiled_at IS NOT NULL
            AND EXISTS (SELECT 1 FROM message_mailboxes WHERE message_id = messages.id)",
        [],
    )?;

    // 2. Mark.
    let marked = tx.execute(
        "UPDATE messages SET unfiled_at = ?1
          WHERE unfiled_at IS NULL
            AND NOT EXISTS (SELECT 1 FROM message_mailboxes WHERE message_id = messages.id)",
        [now],
    )?;

    // 3. Choose. ⚠⚠ The membership check is repeated here even though step 1
    // has just cleared every stamp it could contradict. That is deliberate: it
    // makes a stale or hand-written `unfiled_at` unable to delete a filed
    // message under any circumstances, so the column is an accelerator for the
    // decision and never the whole of it. The expensive half is the age.
    //
    // ⚠⚠ **AND ITS FAILURE IS UNOBSERVABLE FROM ANY RETURN VALUE, WHICH IS
    // STATED HERE RATHER THAN LEFT FOR SOMEONE TO REDISCOVER.** Because step 1
    // runs first, removing this clause changes no outcome that a test can see —
    // `perturb-retention` R3 scored STILL GREEN against exactly that mutation,
    // correctly. It is defence in depth against step 1 being wrong, and the
    // only thing a harness can assert is that the two are not BOTH removable,
    // which is what R3 does now. Do not delete this on the evidence that
    // nothing goes red.
    let cutoff = now.saturating_sub(UNFILED_MIN_AGE.as_secs() as i64);
    let doomed: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM messages
              WHERE unfiled_at IS NOT NULL
                AND unfiled_at <= ?1
                AND NOT EXISTS (SELECT 1 FROM message_mailboxes WHERE message_id = messages.id)",
        )?;
        let rows = stmt.query_map([cutoff], |r| r.get::<_, i64>(0))?;
        rows.collect::<Result<_, _>>()?
    };
    if doomed.is_empty() {
        tx.commit()?;
        return Ok(RetentionReport {
            marked,
            unmarked,
            ..RetentionReport::default()
        });
    }
    let ids = id_list(&doomed);

    // The threads that will need repairing, read BEFORE the rows go.
    let threads: Vec<i64> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT DISTINCT thread_id FROM messages
              WHERE id IN ({ids}) AND thread_id IS NOT NULL"
        ))?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        rows.collect::<Result<_, _>>()?
    };

    // 4. ⚠⚠ FTS FIRST — see the module docs, ordering rule 2. `fts_map`
    // cascades away with the message and the rowid is only in `fts_map`.
    let fts_rows_removed = tx.execute(
        &format!(
            "DELETE FROM messages_fts
              WHERE rowid IN (SELECT rowid FROM fts_map WHERE message_id IN ({ids}))"
        ),
        [],
    )?;

    // 5. The messages. `message_parts`, `message_mailboxes`,
    // `message_remote_ids` and `fts_map` all cascade.
    let messages_removed = tx.execute(&format!("DELETE FROM messages WHERE id IN ({ids})"), [])?;

    // 6. Repair the rollups. ⚠ Before the empty-thread delete below, which
    // reads `message_count` to decide.
    let roots_repaired = repair_roots(&tx, &threads)?;
    let threads_recounted = recount_threads(&tx, &threads)?;
    let threads_removed = tx.execute(
        &format!(
            "DELETE FROM threads
              WHERE id IN ({}) AND message_count = 0",
            id_list(&threads)
        ),
        [],
    )?;

    tx.commit()?;
    Ok(RetentionReport {
        marked,
        unmarked,
        messages_removed,
        fts_rows_removed,
        threads_recounted,
        roots_repaired,
        threads_removed,
    })
}

/// Re-point `threads.root_message_id` at the oldest surviving message.
///
/// ⚠⚠ There is no foreign key on this column (06 §3.2), so nothing else in the
/// schema notices when the message it names is deleted. A thread pointing at a
/// missing root is not a constraint violation; it is a row that reads fine and
/// resolves to nothing.
///
/// ⚠ Only threads whose root has ACTUALLY gone are touched. Re-pointing every
/// thread in the list would rewrite roots that were correct, and 03's list UI
/// takes the root's subject — so a thread would silently change what it is
/// called because an unrelated message in it was collected.
fn repair_roots(conn: &Connection, threads: &[i64]) -> Result<usize, StoreError> {
    if threads.is_empty() {
        return Ok(0);
    }
    let list = id_list(threads);
    Ok(conn.execute(
        &format!(
            "UPDATE threads
                SET root_message_id = (
                      SELECT m.id FROM messages m
                       WHERE m.thread_id = threads.id
                       ORDER BY m.date_received ASC, m.id ASC LIMIT 1)
              WHERE id IN ({list})
                AND root_message_id IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM messages WHERE id = threads.root_message_id)"
        ),
        [],
    )?)
}

/// Recompute every rollup column on `threads` that a deletion can invalidate.
///
/// ⚠⚠ `last_date` is in this list and it is the one that would have been
/// forgotten. 06 §3.2 indexes `threads(last_date DESC)` and 03's list is
/// ordered by it, so a thread whose newest message was collected keeps sorting
/// to the top of the mailbox with nothing in it to justify the position — a
/// wrong answer that looks like a UI bug rather than a retention bug.
///
/// ⚠ `has_flagged` is recomputed HERE and deliberately is not in
/// `lm_sync::reconcile` — not an inconsistency. There it is derived from
/// `flag_colours`, which no IMAP flag writes, so recomputing it would redefine
/// the column; here the SET OF MESSAGES has changed, which is the input the
/// rollup was always a function of.
fn recount_threads(conn: &Connection, threads: &[i64]) -> Result<usize, StoreError> {
    if threads.is_empty() {
        return Ok(0);
    }
    let list = id_list(threads);
    Ok(conn.execute(
        &format!(
            "UPDATE threads SET
                 message_count = (SELECT count(*) FROM messages m WHERE m.thread_id = threads.id),
                 unread_count  = (SELECT {UNREAD} FROM messages m WHERE m.thread_id = threads.id),
                 has_flagged   = (SELECT coalesce(max(CASE WHEN m.flag_colours != 0 THEN 1 ELSE 0 END), 0)
                                    FROM messages m WHERE m.thread_id = threads.id),
                 last_date     = coalesce(
                                   (SELECT max(m.date_received) FROM messages m
                                     WHERE m.thread_id = threads.id),
                                   last_date)
               WHERE id IN ({list})"
        ),
        [],
    )?)
}

/// 06 §3.2's unread predicate — this crate's copy of it.
///
/// ⚠⚠ **AND IT IS A COPY, WHICH IS WORTH STATING BECAUSE THE FIRST DRAFT OF
/// THIS MODULE CLAIMED THE OPPOSITE.** `(flags & 1) = 0` is pinned by the
/// partial index `idx_msg_unread` and then written out again in
/// `lm_ingest::thread_messages` and in `lm_sync::reconcile::recount_threads`.
/// A `pub fn` here for the other two to call would remove the duplication and
/// would also make `lm-sync` depend on `lm-store`, which it deliberately does
/// not — that non-dependency is why `lm_sync::SyncError::Store` carries a
/// `String` instead of a `StoreError`, and it is defended in `lm-sync`'s
/// manifest. Inverting a stated architectural boundary to share one SQL
/// fragment is the worse trade.
///
/// ⚠ So the rule is guarded by perturbation rather than by construction:
/// `perturb-sync` S5 guards the flag mapping, `perturb-sync` R3 the read-back,
/// and `perturb-retention` R8 this copy. If a fourth home appears, it needs a
/// row too — that, not a shared constant, is what keeps them honest.
///
/// ⚠ `count(*)` over a `WHERE` and `sum(CASE …)` over the whole set give the
/// same answer; the `sum` form is used because it is what
/// `lm_ingest::thread_messages` writes at threading time.
const UNREAD: &str = "coalesce(sum(CASE WHEN (m.flags & 1) = 0 THEN 1 ELSE 0 END), 0)";

/// ⚠ Formatted rather than bound, for the reason `lm_ingest::id_list` gives:
/// rusqlite cannot bind a variable-length `IN` list, and these are row ids this
/// process just read out of the store — never anything off the wire.
fn id_list(ids: &[i64]) -> String {
    ids.iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

// ---------------------------------------------------------------------------
// 06 §4's other half — "keeps it for 7 days"
// ---------------------------------------------------------------------------

/// Remove pre-migration snapshots older than [`crate::SNAPSHOT_MAX_AGE`].
///
/// ❗ 06 §4 is two sentences and this is the second one. `Store::snapshot_before`
/// writes `store.db.pre-NNNN` and, without this, keeps it forever — so the rule
/// that exists to make a destructive migration recoverable would instead leave
/// a full copy of the user's mail beside the store permanently, which is a
/// privacy cost rather than a disk one.
///
/// ⚠ Only files matching the suffix this crate writes are considered, and the
/// version is required to parse. A sweep over `store.db.*` would also match
/// `-wal` and `-shm`, which are the live database.
pub fn sweep_snapshots(store_path: &Path, now: SystemTime) -> Result<Vec<PathBuf>, StoreError> {
    let Some(dir) = store_path.parent() else {
        return Ok(Vec::new());
    };
    let Some(stem) = store_path.file_name().and_then(|n| n.to_str()) else {
        return Ok(Vec::new());
    };
    let cutoff = now
        .checked_sub(crate::SNAPSHOT_MAX_AGE)
        .unwrap_or(SystemTime::UNIX_EPOCH);

    let mut removed = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(removed),
        Err(e) => return Err(StoreError::Io(e)),
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(rest) = name.strip_prefix(stem) else {
            continue;
        };
        // `.pre-0005` and nothing else — the version must be there and must be
        // a number, so a file someone renamed by hand is left alone.
        let Some(v) = rest.strip_prefix(".pre-") else {
            continue;
        };
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if mtime > cutoff {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed.push(entry.path());
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use tempfile::TempDir;

    const DAY: i64 = 24 * 60 * 60;
    /// An arbitrary "now" well clear of the epoch, so `now - UNFILED_MIN_AGE`
    /// cannot saturate and quietly make every stamp look old.
    const NOW: i64 = 1_800_000_000;

    fn store() -> (TempDir, Store) {
        let dir = TempDir::new().expect("temp dir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        (dir, store)
    }

    /// One account, one mailbox, one thread, and `n` messages filed in it.
    fn seed(conn: &Connection, n: i64) {
        conn.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config,
                secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
             INSERT INTO mailboxes
               (id, account_id, name, path, role, role_source, delimiter)
             VALUES (1,1,'INBOX','INBOX','inbox','special-use','/');
             INSERT INTO threads (id, root_message_id, base_subject, message_count,
                                  unread_count, has_flagged, last_date)
             VALUES (1, 1, 'subject', 0, 0, 0, 0);",
        )
        .expect("seed");
        for i in 1..=n {
            conn.execute(
                "INSERT INTO messages
                   (id, account_id, thread_id, sender_display, date_received,
                    body_state, flags, flag_colours, created_at, updated_at)
                 VALUES (?1, 1, 1, 'Ada <ada@e.test>', ?2, 'full', 0, 0, 0, 0)",
                rusqlite::params![i, 100 + i],
            )
            .expect("message");
            conn.execute(
                "INSERT INTO message_mailboxes (message_id, mailbox_id) VALUES (?1, 1)",
                [i],
            )
            .expect("file");
            conn.execute(
                "INSERT INTO fts_map (rowid, message_id) VALUES (?1, ?1)",
                [i],
            )
            .expect("map");
            conn.execute(
                "INSERT INTO messages_fts
                   (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                 VALUES (?1, 'quarterly', 'ada', '', '', 'secret body text', '')",
                [i],
            )
            .expect("fts");
        }
        conn.execute(
            "UPDATE threads SET message_count = ?1, unread_count = ?1, last_date = ?2",
            rusqlite::params![n, 100 + n],
        )
        .expect("rollup");
    }

    /// Unfile `id` from every mailbox, the way `apply_vanished` does.
    fn unfile(conn: &Connection, id: i64) {
        conn.execute("DELETE FROM message_mailboxes WHERE message_id = ?1", [id])
            .expect("unfile");
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).expect("count")
    }

    // --- marking -----------------------------------------------------------

    #[test]
    fn a_filed_message_is_never_marked() {
        let (_d, s) = store();
        seed(s.conn(), 2);
        let out = sweep_messages(s.conn(), NOW).expect("sweep");
        assert_eq!(out.marked, 0, "messages in a mailbox must not be marked");
        assert_eq!(out.messages_removed, 0);
    }

    #[test]
    fn an_orphan_is_marked_but_not_collected_on_the_same_visit() {
        let (_d, s) = store();
        seed(s.conn(), 2);
        unfile(s.conn(), 1);

        let out = sweep_messages(s.conn(), NOW).expect("sweep");
        assert_eq!(out.marked, 1);
        assert_eq!(
            out.messages_removed, 0,
            "collecting on the visit that marked it is the delay not existing"
        );
        assert_eq!(count(s.conn(), "SELECT count(*) FROM messages"), 2);
    }

    #[test]
    fn an_orphan_is_collected_once_the_delay_has_passed() {
        let (_d, s) = store();
        seed(s.conn(), 2);
        unfile(s.conn(), 1);

        sweep_messages(s.conn(), NOW).expect("mark");
        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");
        assert_eq!(out.messages_removed, 1);
        assert_eq!(count(s.conn(), "SELECT count(*) FROM messages"), 1);
        assert_eq!(
            count(s.conn(), "SELECT count(*) FROM messages WHERE id = 2"),
            1,
            "the message that is still filed was collected too"
        );
    }

    /// ⚠ The boundary, in the direction that cannot lose mail.
    #[test]
    fn an_orphan_exactly_at_the_bound_is_not_yet_old_enough_to_be_early() {
        let (_d, s) = store();
        seed(s.conn(), 1);
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");

        let out = sweep_messages(s.conn(), NOW + DAY - 1).expect("sweep");
        assert_eq!(
            out.messages_removed, 0,
            "collected before the delay elapsed"
        );
    }

    // --- the mtime-touch bug, in SQL ---------------------------------------

    /// ⚠⚠ The `lm_blob::Blobs::put` lesson: a timestamp that records the FIRST
    /// event rather than the latest one.
    ///
    /// Unfile, sweep (marks), re-file, sweep (must unmark), unfile again, sweep
    /// (must re-mark at the LATER time). Without the unmark step the message
    /// still carries the first stamp and is collected a full day early — while
    /// the row counts after every individual sweep are identical either way,
    /// which is why this is asserted through the CLOCK and not through a count.
    #[test]
    fn a_refiled_message_does_not_keep_its_unfiled_stamp() {
        let (_d, s) = store();
        seed(s.conn(), 1);

        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");

        s.conn()
            .execute(
                "INSERT INTO message_mailboxes (message_id, mailbox_id) VALUES (1, 1)",
                [],
            )
            .expect("re-file");
        let out = sweep_messages(s.conn(), NOW + 60).expect("unmark");
        assert_eq!(out.unmarked, 1, "a re-filed message kept its stamp");

        unfile(s.conn(), 1);
        let out = sweep_messages(s.conn(), NOW + 120).expect("re-mark");
        assert_eq!(out.marked, 1);

        // A day after the FIRST unfiling, and it must still be here: the clock
        // restarted at the second one.
        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("sweep");
        assert_eq!(
            out.messages_removed, 0,
            "collected a day early — the stamp was never cleared on re-filing"
        );
        let out = sweep_messages(s.conn(), NOW + 120 + DAY + 1).expect("sweep");
        assert_eq!(out.messages_removed, 1, "never collected at all");
    }

    /// ⚠ A stamp alone must not be able to delete a message that is filed.
    /// `unfiled_at` is an accelerator for the decision, never the whole of it.
    #[test]
    fn a_hand_written_stamp_cannot_collect_a_filed_message() {
        let (_d, s) = store();
        seed(s.conn(), 1);
        s.conn()
            .execute("UPDATE messages SET unfiled_at = 0 WHERE id = 1", [])
            .expect("stamp");

        let out = sweep_messages(s.conn(), NOW).expect("sweep");
        assert_eq!(out.messages_removed, 0, "a filed message was collected");
        assert_eq!(count(s.conn(), "SELECT count(*) FROM messages"), 1);
    }

    // --- what deletion has to take with it ---------------------------------

    /// ⚠⚠ The whole reason migration 0005 exists. If the FTS row survives, the
    /// searchable body of every deleted message stays on disk — and because
    /// `fts_map` cascades away with the message, nothing is left that can even
    /// name the row to remove it later.
    #[test]
    fn collecting_a_message_removes_its_indexed_text() {
        let (_d, s) = store();
        seed(s.conn(), 2);
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");

        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");
        assert_eq!(out.fts_rows_removed, 1);
        assert_eq!(
            count(
                s.conn(),
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'secret'"
            ),
            1,
            "the deleted message's body text is still searchable"
        );
        assert_eq!(count(s.conn(), "SELECT count(*) FROM fts_map"), 1);
    }

    /// ⚠⚠ Ordering rule 2, asserted through the outcome the wrong order
    /// produces: `fts_map` gone AND the index row left behind.
    #[test]
    fn the_index_row_goes_even_though_fts_map_cascades() {
        let (_d, s) = store();
        seed(s.conn(), 1);
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");
        sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(count(s.conn(), "SELECT count(*) FROM fts_map"), 0);
        assert_eq!(
            count(s.conn(), "SELECT count(*) FROM messages_fts"),
            0,
            "the index outlived the map that was the only way to address it"
        );
    }

    #[test]
    fn collecting_a_message_removes_its_parts_by_cascade() {
        let (_d, s) = store();
        seed(s.conn(), 1);
        s.conn()
            .execute(
                "INSERT INTO message_parts
                   (message_id, part_path, mime_type, size_bytes, blob_hash)
                 VALUES (1, '1', 'text/plain', 10, 'ab')",
                [],
            )
            .expect("part");
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");
        sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(
            count(s.conn(), "SELECT count(*) FROM message_parts"),
            0,
            "parts survived, so the blob stays referenced and is never swept"
        );
    }

    // --- the rollups -------------------------------------------------------

    #[test]
    fn the_thread_rollup_stops_counting_a_collected_message() {
        let (_d, s) = store();
        seed(s.conn(), 3);
        // All three unread; one of them is about to go.
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");
        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(out.threads_recounted, 1);
        let (mc, uc): (i64, i64) = s
            .conn()
            .query_row(
                "SELECT message_count, unread_count FROM threads WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("rollup");
        assert_eq!(mc, 2, "message_count still counts a deleted message");
        assert_eq!(uc, 2, "unread_count still counts a deleted message");
    }

    /// ⚠⚠ `last_date` orders the whole message list (06 §3.2's
    /// `idx_thread_last`). A thread whose newest message was collected keeps
    /// sorting to the top with nothing in it to justify the position, which
    /// reads as a UI bug rather than a retention one.
    #[test]
    fn a_collected_newest_message_stops_dragging_its_thread_to_the_top() {
        let (_d, s) = store();
        seed(s.conn(), 3); // dates 101, 102, 103
        unfile(s.conn(), 3);
        sweep_messages(s.conn(), NOW).expect("mark");
        sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        let last: i64 = s
            .conn()
            .query_row("SELECT last_date FROM threads WHERE id = 1", [], |r| {
                r.get(0)
            })
            .expect("last_date");
        assert_eq!(
            last, 102,
            "the thread still sorts by a message that is gone"
        );
    }

    #[test]
    fn a_collected_flagged_message_clears_the_thread_flag() {
        let (_d, s) = store();
        seed(s.conn(), 2);
        s.conn()
            .execute("UPDATE messages SET flag_colours = 4 WHERE id = 1", [])
            .expect("colour");
        s.conn()
            .execute("UPDATE threads SET has_flagged = 1", [])
            .expect("rollup");
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");
        sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(
            count(s.conn(), "SELECT has_flagged FROM threads WHERE id = 1"),
            0
        );
    }

    /// ⚠⚠ `threads.root_message_id` has no foreign key, so nothing in the
    /// schema notices. A thread pointing at a missing root resolves to nothing
    /// and 03's list takes its subject from there.
    #[test]
    fn a_thread_whose_root_was_collected_is_repointed_not_left_dangling() {
        let (_d, s) = store();
        seed(s.conn(), 3); // root_message_id = 1
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");
        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(out.roots_repaired, 1);
        let root: Option<i64> = s
            .conn()
            .query_row(
                "SELECT root_message_id FROM threads WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .expect("root");
        assert_eq!(
            root,
            Some(2),
            "the root must move to the oldest surviving message"
        );
    }

    /// ⚠ And a thread whose root is intact must NOT be rewritten — 03's list
    /// takes the thread's subject from the root, so re-pointing every thread in
    /// the batch would rename threads because an unrelated message went.
    #[test]
    fn a_thread_whose_root_survived_keeps_it() {
        let (_d, s) = store();
        seed(s.conn(), 3); // root = 1
        unfile(s.conn(), 3);
        sweep_messages(s.conn(), NOW).expect("mark");
        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(out.roots_repaired, 0, "an intact root was rewritten");
        let root: Option<i64> = s
            .conn()
            .query_row(
                "SELECT root_message_id FROM threads WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .expect("root");
        assert_eq!(root, Some(1));
    }

    #[test]
    fn a_thread_that_loses_every_message_is_removed() {
        let (_d, s) = store();
        seed(s.conn(), 2);
        unfile(s.conn(), 1);
        unfile(s.conn(), 2);
        sweep_messages(s.conn(), NOW).expect("mark");
        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(out.messages_removed, 2);
        assert_eq!(out.threads_removed, 1);
        assert_eq!(
            count(s.conn(), "SELECT count(*) FROM threads"),
            0,
            "an empty thread is the same unbounded growth one level up"
        );
    }

    #[test]
    fn a_thread_that_keeps_a_message_is_not_removed() {
        let (_d, s) = store();
        seed(s.conn(), 2);
        unfile(s.conn(), 1);
        sweep_messages(s.conn(), NOW).expect("mark");
        let out = sweep_messages(s.conn(), NOW + DAY + 1).expect("collect");

        assert_eq!(out.threads_removed, 0);
        assert_eq!(count(s.conn(), "SELECT count(*) FROM threads"), 1);
    }

    // --- 06 §4's "keeps it for 7 days" -------------------------------------

    #[test]
    fn a_snapshot_older_than_seven_days_is_removed_and_a_fresh_one_is_not() {
        let dir = TempDir::new().unwrap();
        let store_path = dir.path().join("store.db");
        std::fs::write(&store_path, b"not really a database").unwrap();

        let old = dir.path().join("store.db.pre-0005");
        let new = dir.path().join("store.db.pre-0006");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&new, b"new").unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
        filetime_set(&old, long_ago);

        let removed = sweep_snapshots(&store_path, SystemTime::now()).expect("sweep");
        assert_eq!(removed.len(), 1);
        assert!(!old.exists(), "an eight-day-old snapshot was kept");
        assert!(new.exists(), "a fresh snapshot was removed");
    }

    /// ⚠⚠ The live database and its sidecars are `store.db-wal` and
    /// `store.db-shm`, which share the prefix this sweep matches on. Deleting
    /// either destroys the store.
    #[test]
    fn the_sweep_never_touches_the_database_or_its_sidecars() {
        let dir = TempDir::new().unwrap();
        let store_path = dir.path().join("store.db");
        let long_ago = SystemTime::now() - Duration::from_secs(400 * 24 * 60 * 60);
        for name in ["store.db", "store.db-wal", "store.db-shm", "store.db.pre-x"] {
            let p = dir.path().join(name);
            std::fs::write(&p, b"x").unwrap();
            filetime_set(&p, long_ago);
        }

        let removed = sweep_snapshots(&store_path, SystemTime::now()).expect("sweep");
        assert!(removed.is_empty(), "removed {removed:?}");
        for name in ["store.db", "store.db-wal", "store.db-shm", "store.db.pre-x"] {
            assert!(dir.path().join(name).exists(), "{name} was deleted");
        }
    }

    /// Sets mtime without a dependency: opens the file and rewinds the time
    /// through `std::fs::File::set_times`, which is stable since 1.75.
    fn filetime_set(path: &Path, when: SystemTime) {
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
    }
}
