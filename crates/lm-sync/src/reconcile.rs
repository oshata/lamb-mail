//! The other half of a sync — what happened to mail the store ALREADY has.
//!
//! [`crate::apply`] adds messages. Until this module existed nothing changed
//! one: `apply` ignored `select.vanished` and never touched `messages.flags`
//! on a stored row, so a message read, flagged or deleted in another client
//! **never changed locally** — new mail arrived correctly and nothing else did.
//! That made *"the sync engine runs"* a much weaker claim than it sounds.
//!
//! ```text
//!   SyncPass.flag_changes  ──▶ apply_flags    ──▶ messages.flags, threads.unread_count
//!   SyncPass.select.vanished ─▶ apply_vanished ─▶ message_mailboxes, message_remote_ids
//! ```
//!
//! # The three decisions this module takes rather than defaults into
//!
//! **1. Flags: the server wins, wholesale.** FR-2.8 is explicit — *"server wins
//! for flags on divergence"* — so a `FLAGS` response REPLACES the stored
//! bitfield rather than being OR-ed into it. That is what makes un-reading a
//! message on another client propagate; an OR could only ever add bits, so a
//! message could go read and never come back.
//! ⚠ IMAP reports the complete flag set on every `FETCH FLAGS`, so replacement
//! loses nothing. `flag_colours` is a separate column and is NOT touched: it is
//! 03's local colour mask, not an IMAP flag.
//! ⚠⚠ **`flags` is per MESSAGE and a UID is per MAILBOX** (06 §3.1 vs §3.2).
//! A message filed in two mailboxes has one bitfield, so the last mailbox
//! reconciled in a pass wins. That is a modelling tension in the schema, not
//! one this module can resolve, and it is named here rather than discovered
//! later.
//!
//! **2. A VANISHED UID UNFILES the message; it does not delete it.** The
//! `message_remote_ids` and `message_mailboxes` rows for that (mailbox, uid) go
//! — so the message leaves that mailbox's list, which is the user-visible
//! meaning of an expunge. The `messages` row **stays**, even when that was its
//! last mailbox. Three reasons, in increasing order of how expensive they are
//! to get wrong:
//! - 06 §5 already makes message lifetime a RETENTION policy (*"per-mailbox
//!   sync window"*), not a sync step, and 06 §1 already runs deletion as a
//!   background sweep with a 24-hour delay rather than inline.
//! - Deleting cascades into `threads` (whose `unread_count` and
//!   `message_count` are computed at threading time and would need the whole
//!   thread re-rolled) and into blob refcounts.
//! - ⚠⚠ **It could not be done completely at all until 2026-08-21, and that has
//!   now changed — the conclusion has not.** `messages_fts` was FTS5 with
//!   `content=''` and no `contentless_delete=1`, so a contentless row could not
//!   be removed by `DELETE`: `fts_map` cascades away and the indexed TEXT of a
//!   deleted message would have stayed on disk, unreachable and unremovable.
//!   Migration **0005** added the option, and
//!   `a_contentless_fts_row_cannot_be_deleted` — which RAN the statement and
//!   required the refusal — went red on the day it landed, exactly as it was
//!   written to. It is now
//!   `a_contentless_fts_row_can_be_deleted_but_this_module_still_does_not`.
//!   ⚠ **Read that carefully: the blocker is gone and the policy stands.** The
//!   first two reasons above were never contingent on it, and 06 §5 puts the
//!   deletion in a background sweep with a delay because 04 §2.3 step 2 leaves
//!   a whole mailbox orphaned between `drop_local_uids` and `relink`. Deleting
//!   inline here would collect those mid-reset.
//!
//! ⚠ The cost of the choice, stated plainly: a message expunged from every
//! watched mailbox is invisible to the list but still occupies the store, and
//! `threads.unread_count` still counts it — **until the sweep runs**.
//! `lm_store::retention::sweep_messages` is what collects it, 24 hours after it
//! is first observed orphaned, and it is what repairs the rollup. Both states
//! are consistent with *"unfiled, pending retention"*; neither is consistent
//! with *"deleted"*, and *"pending retention"* is no longer a promissory note.
//!
//! **3. Bit 0 is pinned by an index, in a second place now.** 06 §3.2's
//! `idx_msg_unread` is `WHERE (flags & 1) = 0`, so [`crate::flags::SEEN`] must
//! be 1 — and the thread recount below re-uses the same `(flags & 1) = 0`
//! expression, which means a wrong bit breaks the unread count twice over.
//! `perturb-sync` S5 guards the mapping; the rows added with this module guard
//! the write.

use lm_imap::{FlagUpdate, UidSet};
use rusqlite::Connection;
use std::collections::BTreeSet;

/// What reconciling one mailbox in one pass changed.
///
/// ⚠ Counts, plus the two "we saw a UID we do not have" tallies. Those are not
/// errors — a flag change for a message outside our sync window, or a VANISHED
/// for a UID we never fetched, are both ordinary — but a pass where *every*
/// update is unknown means the UID mapping is wrong, and a struct that only
/// counted successes could not say so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Stored messages whose `flags` column was rewritten.
    pub flags_updated: usize,
    /// Flag updates naming a UID this mailbox has no row for.
    pub flags_unknown: usize,
    /// `message_mailboxes` rows removed — messages that left this mailbox.
    pub unfiled: usize,
    /// VANISHED UIDs this mailbox had no row for.
    ///
    /// ⚠ Derived by subtraction from the size of the vanished set, which is
    /// why [`apply_vanished`] refuses an unbounded one — see there.
    pub vanished_unknown: usize,
    /// Threads whose `unread_count` was recomputed after a flag change.
    pub threads_recounted: usize,
}

impl Reconciled {
    /// Did this reconcile touch anything at all?
    ///
    /// ⚠ For logging and for tests, never for a decision: `false` is also what
    /// a mailbox with nothing to reconcile returns, and 04 §2.3's
    /// [`lm_imap::FlagSource::Unavailable`] tier returns it too. Which of the
    /// three it was is on [`lm_imap::Reconcile`], not here.
    pub fn is_empty(&self) -> bool {
        self.flags_updated == 0 && self.unfiled == 0
    }
}

/// ⚠ A `VANISHED` range wider than this is refused rather than expanded.
///
/// `VANISHED (EARLIER)` reports UIDs from the known-set we sent, so it is
/// bounded by the mailbox in practice — but a plain `VANISHED` carries whatever
/// the server chooses, `1:4294967295` included, and the arithmetic that turns
/// a range into a count would then overflow into a nonsense `vanished_unknown`.
/// The SQL itself is range-based and would be fine; this bound exists so the
/// REPORTING cannot lie.
const MAX_VANISHED_SPAN: u64 = 5_000_000;

/// Apply flag changes to messages this mailbox already holds — FR-2.8's
/// *"server wins for flags"*.
///
/// ⚠⚠ Keyed on `(mailbox_id, uid)` through `message_remote_ids`, never on the
/// FETCH's sequence number. A sequence number names a different message the
/// moment anything before it is expunged, so applying by `seq` would mark an
/// arbitrary neighbour read. `lm_imap::Session::sync_mailbox` already drops
/// updates with no UID; this refuses to grow a `seq` path so that the drop
/// cannot be "helpfully" undone here.
pub fn apply_flags(
    conn: &Connection,
    mailbox_id: i64,
    updates: &[FlagUpdate],
) -> Result<Reconciled, crate::SyncError> {
    let mut out = Reconciled::default();
    if updates.is_empty() {
        return Ok(out);
    }

    let mut resolve = conn
        .prepare("SELECT message_id FROM message_remote_ids WHERE mailbox_id = ?1 AND uid = ?2")?;
    let mut set = conn.prepare("UPDATE messages SET flags = ?1 WHERE id = ?2")?;
    let mut touched: BTreeSet<i64> = BTreeSet::new();

    for u in updates {
        let Some(uid) = u.uid else {
            // Already dropped upstream; counted rather than silently ignored so
            // that a regression there shows up as a number instead of as
            // nothing at all.
            out.flags_unknown += 1;
            continue;
        };
        let found: Option<i64> = match resolve
            .query_row(rusqlite::params![mailbox_id, uid as i64], |r| {
                r.get::<_, i64>(0)
            }) {
            Ok(id) => Some(id),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(crate::SyncError::Sqlite(e)),
        };
        let Some(message_id) = found else {
            out.flags_unknown += 1;
            continue;
        };
        set.execute(rusqlite::params![
            crate::flags::from_imap(&u.flags),
            message_id
        ])?;
        out.flags_updated += 1;
        touched.insert(message_id);
    }
    drop(resolve);
    drop(set);

    out.threads_recounted = recount_threads(conn, &touched)?;
    Ok(out)
}

/// Recompute `threads.unread_count` for every thread the flag writes touched.
///
/// ⚠⚠ **Without this, flag propagation half-works in the worst way.**
/// `lm_ingest::thread_messages` computes `unread_count` once, at threading
/// time, from `(flags & 1) = 0`. Rewriting `messages.flags` afterwards leaves
/// that rollup describing the flags the message had when it arrived — so the
/// message list would show a message read and the thread beside it still
/// bold, with nothing anywhere to indicate which one is lying.
///
/// ⚠ `has_flagged` is deliberately NOT recomputed: `thread_messages` derives it
/// from `flag_colours`, which is 03's local colour mask and which no IMAP flag
/// writes. Recomputing it here from `flags` would quietly redefine the column.
fn recount_threads(conn: &Connection, messages: &BTreeSet<i64>) -> Result<usize, crate::SyncError> {
    if messages.is_empty() {
        return Ok(0);
    }
    let list = messages
        .iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    // ⚠ Built by formatting integers rather than by binding, for the reason
    // `lm-ingest::id_list` gives: rusqlite cannot bind a variable-length IN
    // list, and these are row ids this process just read out of the store, not
    // anything that came off the wire.
    let n = conn.execute(
        &format!(
            "UPDATE threads SET unread_count = (
                 SELECT count(*) FROM messages m
                  WHERE m.thread_id = threads.id AND (m.flags & 1) = 0)
               WHERE id IN (SELECT thread_id FROM messages
                             WHERE id IN ({list}) AND thread_id IS NOT NULL)"
        ),
        [],
    )?;
    Ok(n)
}

/// Remove expunged messages from this mailbox — 04 §2.3's `VANISHED`.
///
/// See the module docs for why this UNFILES rather than deletes.
///
/// ⚠⚠ **ORDER IS LOAD-BEARING.** `message_mailboxes` is reached *through*
/// `message_remote_ids` (the UID is only in the latter), so the memberships
/// must go first. Deleting the remote-id rows first leaves the subquery
/// matching nothing and the memberships behind — a mailbox that keeps showing
/// mail the server expunged, with the UID mapping already gone so the next pass
/// cannot notice either.
pub fn apply_vanished(
    conn: &Connection,
    mailbox_id: i64,
    vanished: &UidSet,
) -> Result<Reconciled, crate::SyncError> {
    let mut out = Reconciled::default();
    if vanished.is_empty() {
        return Ok(out);
    }
    let span: u64 = vanished
        .ranges()
        .iter()
        .map(|&(lo, hi)| (hi as u64) - (lo as u64) + 1)
        .sum();
    if span > MAX_VANISHED_SPAN {
        return Err(crate::SyncError::Store(format!(
            "VANISHED named {span} UIDs, above the {MAX_VANISHED_SPAN} bound"
        )));
    }

    let mut unfile = conn.prepare(
        "DELETE FROM message_mailboxes
           WHERE mailbox_id = ?1
             AND message_id IN (SELECT message_id FROM message_remote_ids
                                 WHERE mailbox_id = ?1 AND uid BETWEEN ?2 AND ?3)",
    )?;
    let mut forget = conn.prepare(
        "DELETE FROM message_remote_ids
           WHERE mailbox_id = ?1 AND uid BETWEEN ?2 AND ?3",
    )?;

    for &(lo, hi) in vanished.ranges() {
        let p = rusqlite::params![mailbox_id, lo as i64, hi as i64];
        out.unfiled += unfile.execute(p)?;
        forget.execute(p)?;
    }
    // ⚠ Reported, not inferred from a failure: a VANISHED for a UID outside our
    // sync window is ordinary, but a pass where NONE of them matched means the
    // UID mapping is wrong and nothing else would say so.
    out.vanished_unknown = (span as usize).saturating_sub(out.unfiled);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flags;

    fn store() -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        (dir, s)
    }

    /// One account, one mailbox, `n` messages in it with UIDs 1..=n.
    ///
    /// ⚠ Written against the REAL migrations rather than a hand-rolled fixture
    /// schema, for the reason `lm-ingest` gives: a second copy of 06 §3 drifts.
    fn seed(conn: &Connection, n: u32) {
        conn.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1,'u','A','a@example.test','imap','{}','h','{}','{}',0,0);
             INSERT INTO mailboxes (id, account_id, name, path) VALUES (1,1,'INBOX','INBOX');
             INSERT INTO threads (id, base_subject, message_count, unread_count, has_flagged, last_date)
             VALUES (1,'s',0,0,0,0);",
        )
        .expect("seed account");
        for uid in 1..=n {
            conn.execute(
                "INSERT INTO messages (id, account_id, thread_id, subject, sender_display,
                                       date_received, flags, body_state, created_at, updated_at)
                 VALUES (?1, 1, 1, 's', 'd', 100, 0, 'full', 0, 0)",
                [uid as i64],
            )
            .expect("message");
            conn.execute(
                "INSERT INTO message_mailboxes (message_id, mailbox_id, date_received)
                 VALUES (?1, 1, 100)",
                [uid as i64],
            )
            .expect("membership");
            conn.execute(
                "INSERT INTO message_remote_ids (message_id, mailbox_id, uid)
                 VALUES (?1, 1, ?1)",
                [uid as i64],
            )
            .expect("remote id");
        }
        conn.execute(
            "UPDATE threads SET message_count = ?1, unread_count = ?1 WHERE id = 1",
            [n as i64],
        )
        .expect("rollup");
    }

    fn update(uid: u32, names: &[&str]) -> FlagUpdate {
        FlagUpdate {
            uid: Some(uid),
            seq: uid,
            flags: names.iter().map(|s| s.to_string()).collect(),
            modseq: None,
        }
    }

    fn flags_of(conn: &Connection, id: i64) -> i64 {
        conn.query_row("SELECT flags FROM messages WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .expect("flags")
    }

    #[test]
    fn a_seen_flag_from_the_server_reaches_the_stored_row() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 3);

        let out = apply_flags(conn, 1, &[update(2, &["\\Seen"])]).expect("apply");
        assert_eq!(out.flags_updated, 1);
        assert_eq!(flags_of(conn, 2), flags::SEEN, "UID 2 must become seen");
        // ⚠ The neighbours are the test. A write keyed on the sequence number
        // instead of the UID passes the assertion above and fails these.
        assert_eq!(flags_of(conn, 1), 0);
        assert_eq!(flags_of(conn, 3), 0);
    }

    /// ⚠⚠ The direction an OR cannot express. FR-2.8 makes the server
    /// authoritative for flags, so a message un-read elsewhere must go back to
    /// unread here — which an `|=` can never do.
    #[test]
    fn clearing_a_flag_server_side_clears_it_locally() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 1);
        conn.execute("UPDATE messages SET flags = ?1 WHERE id = 1", [flags::SEEN])
            .expect("pre-set");

        apply_flags(conn, 1, &[update(1, &[])]).expect("apply");
        assert_eq!(flags_of(conn, 1), 0, "an empty FLAGS list means no flags");
    }

    /// ⚠⚠ 06 §3.2's `idx_msg_unread` is `WHERE (flags & 1) = 0`, and this is
    /// the SECOND place that expression appears. A thread rollup left at its
    /// threading-time value shows a read message beside a bold thread.
    #[test]
    fn the_thread_unread_rollup_follows_a_flag_change() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 3);
        let unread = |c: &Connection| -> i64 {
            c.query_row("SELECT unread_count FROM threads WHERE id = 1", [], |r| {
                r.get(0)
            })
            .expect("unread")
        };
        assert_eq!(unread(conn), 3);

        let out =
            apply_flags(conn, 1, &[update(1, &["\\Seen"]), update(2, &["\\Seen"])]).expect("apply");
        assert_eq!(out.threads_recounted, 1, "one thread must be recounted");
        assert_eq!(unread(conn), 1, "two of three read leaves one unread");
    }

    #[test]
    fn a_flag_update_for_a_uid_this_mailbox_does_not_have_is_counted_not_an_error() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 2);

        let out = apply_flags(conn, 1, &[update(99, &["\\Seen"])]).expect("apply");
        assert_eq!(out.flags_updated, 0);
        assert_eq!(out.flags_unknown, 1);
        assert_eq!(out.threads_recounted, 0);
    }

    /// ⚠ The UID space is per mailbox. A second mailbox holding UID 1 must not
    /// be touched by a pass over the first.
    #[test]
    fn flags_do_not_cross_mailboxes() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 1);
        conn.execute_batch(
            "INSERT INTO mailboxes (id, account_id, name, path) VALUES (2,1,'Sent','Sent');
             INSERT INTO messages (id, account_id, thread_id, subject, sender_display,
                                   date_received, flags, body_state, created_at, updated_at)
             VALUES (50, 1, 1, 's', 'd', 100, 0, 'full', 0, 0);
             INSERT INTO message_remote_ids (message_id, mailbox_id, uid) VALUES (50, 2, 1);",
        )
        .expect("second mailbox");

        apply_flags(conn, 2, &[update(1, &["\\Seen"])]).expect("apply");
        assert_eq!(
            flags_of(conn, 50),
            flags::SEEN,
            "the UID must resolve inside its own mailbox"
        );
        assert_eq!(
            flags_of(conn, 1),
            0,
            "mailbox one UID 1 is a different message"
        );
    }

    #[test]
    fn a_vanished_uid_leaves_the_mailbox_and_takes_its_uid_mapping_with_it() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 3);

        let out = apply_vanished(conn, 1, &UidSet::from_uids(&[2])).expect("vanish");
        assert_eq!(out.unfiled, 1, "one membership must be removed");
        assert_eq!(out.vanished_unknown, 0);

        let members: Vec<i64> = conn
            .prepare("SELECT message_id FROM message_mailboxes WHERE mailbox_id = 1 ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            members,
            vec![1, 3],
            "the expunged message must leave the mailbox"
        );
        let uids: Vec<i64> = conn
            .prepare("SELECT uid FROM message_remote_ids WHERE mailbox_id = 1 ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(uids, vec![1, 3], "and its UID mapping must go with it");
    }

    /// The policy, asserted so that changing it is a decision rather than a
    /// diff. See the module docs.
    #[test]
    fn a_vanished_message_is_unfiled_and_not_deleted() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 1);

        apply_vanished(conn, 1, &UidSet::from_uids(&[1])).expect("vanish");
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .expect("count");
        assert_eq!(rows, 1, "the message row survives losing its last mailbox");
    }

    /// ⚠⚠ **THIS TEST USED TO REQUIRE THE OPPOSITE, AND IT WENT RED ON PURPOSE.**
    ///
    /// Until migration 0005 it was `a_contentless_fts_row_cannot_be_deleted`,
    /// and it RAN the `DELETE` and required the refusal — so that the day the
    /// migration landed it would fail and point a reader at this policy rather
    /// than letting a prose claim rot. That happened on 2026-08-21. It is kept,
    /// inverted, for the half of the job it still does: the blocker is gone,
    /// and `apply_vanished` below STILL does not delete.
    ///
    /// ⚠ So the assertion is now two-sided. The `DELETE` must work — otherwise
    /// `lm_store::retention` cannot remove the indexed text of deleted mail and
    /// the whole sweep is incomplete — and this module must still leave the
    /// message in place, which is the test immediately below.
    #[test]
    fn a_contentless_fts_row_can_be_deleted_but_this_module_still_does_not() {
        let (_d, s) = store();
        let conn = s.conn();
        conn.execute(
            "INSERT INTO messages_fts
               (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
             VALUES (1, 'hello', 's', 'r', '', 'b', '')",
            [],
        )
        .expect("fts insert");
        conn.execute("DELETE FROM messages_fts WHERE rowid = 1", [])
            .expect("0005 added contentless_delete=1 so that retention can do this");

        // And the policy: reconciling still unfiles rather than deletes.
        seed(conn, 1);
        apply_vanished(conn, 1, &UidSet::from_uids(&[1])).expect("vanish");
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .expect("count");
        assert_eq!(
            rows, 1,
            "the FTS blocker lifting is not a licence to delete inline —              04 §2.3 step 2 leaves a whole mailbox orphaned mid-reset"
        );
    }

    /// ⚠ Ranges, not an expansion. `VANISHED (EARLIER) 1:400` is one line on
    /// the wire and 400 rows here.
    #[test]
    fn a_vanished_range_unfiles_every_uid_in_it() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 10);

        let out = apply_vanished(conn, 1, &UidSet::parse("3:7")).expect("vanish");
        assert_eq!(out.unfiled, 5, "a range unfiles every UID in it");
        let left: i64 = conn
            .query_row(
                "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(left, 5);
    }

    #[test]
    fn a_vanished_uid_this_mailbox_never_had_is_counted() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 2);

        let out = apply_vanished(conn, 1, &UidSet::from_uids(&[7, 8])).expect("vanish");
        assert_eq!(out.unfiled, 0);
        assert_eq!(out.vanished_unknown, 2);
    }

    /// ⚠ `VANISHED 1:*` is legal. Expanding it would allocate four billion
    /// entries; the arithmetic that reports `vanished_unknown` would also
    /// overflow into nonsense. Refused by name.
    #[test]
    fn an_unbounded_vanished_set_is_refused_rather_than_expanded() {
        let (_d, s) = store();
        let conn = s.conn();
        seed(conn, 2);

        let err = apply_vanished(conn, 1, &UidSet::parse("1:*")).expect_err("must refuse");
        assert!(
            err.to_string().contains("above the"),
            "expected the bound to be named, got: {err}"
        );
        let left: i64 = conn
            .query_row(
                "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(left, 2, "refusing must not have deleted anything first");
    }
}
