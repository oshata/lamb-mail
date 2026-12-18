//! 04 §2.3 step 2 — a mailbox that was recreated server-side.
//!
//! > *"If `UIDVALIDITY` changed from stored, the mailbox has been recreated
//! > server-side: drop local UIDs for it and resync from scratch, **preserving
//! > message bodies keyed by `Message-ID`** to avoid re-downloading."*
//!
//! ❗ Until this existed, `PassStatus::RefusedUidValidityChange`
//! refused the pass **and refused it again on every later pass, forever** — the
//! account stopped syncing that mailbox and said so once per poll. Refusing was
//! right when there was no way to drop the rows safely; it was never a
//! destination.
//!
//! # ⚠⚠ The dedupe key is NOT `Message-ID` alone, and the spec's wording is why
//! this needed thinking about rather than transcribing
//!
//! A `Message-ID` is chosen by the **sender**, and 10 §1 puts the sender in the
//! threat model. Keyed on it alone, an attacker who knows a `Message-ID` that a
//! legitimate message *will* carry — mailing lists and automated senders
//! generate predictable ones — can deliver a message with that id first, and
//! after the next reset the legitimate message is deduped away and **never
//! shown**. A suppression, silent, on a message the user was supposed to read.
//!
//! ✅ So the key is **`Message-ID` + `INTERNALDATE` + `RFC822.SIZE`**, all three
//! of which the envelope pass already carries, so the optimisation still
//! happens before any body is fetched — which is the whole point of the clause.
//! ⚠⚠ **`INTERNALDATE` is the SERVER's clock**, set when *that* message was
//! delivered. An attacker cannot make their message's delivery time equal a
//! future message's, which is what turns a guessable key into an unguessable
//! one. This is the same property 04 §2.3 relies on for `date_received`, used
//! for a second purpose.
//!
//! ⚠ And the failure direction is safe. A server that recreated a mailbox may
//! well have reset every `INTERNALDATE` — in which case **nothing matches and
//! everything is re-downloaded**, which is correct and merely slow. The
//! optimisation can only be lost, never wrongly applied.
//!
//! # ⚠ Dedupe is RESET-ONLY, deliberately
//!
//! On an ordinary incremental pass every UID is above `uidnext` and a matching
//! triple would mean a genuinely duplicated delivery — the same message sent
//! twice, which a user is entitled to see twice. Deduping there would suppress
//! a real message. [`Dedupe`] makes that a parameter rather than a mode the
//! code drifts into.

use rusqlite::Connection;

/// Whether [`crate::apply`] may collapse a message onto one already stored.
///
/// ⚠ Defaults to `Never`: the safe value is the one that stores what the server
/// sent, and the optimisation has to be asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dedupe {
    #[default]
    Never,
    /// After a `UIDVALIDITY` reset — see the module docs for the key.
    AfterReset,
}

/// What dropping a mailbox's local UIDs removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dropped {
    pub remote_ids: usize,
    pub memberships: usize,
}

/// 04 §2.3 step 2's *"drop local UIDs for it"*.
///
/// ⚠⚠ **UNFILES; DOES NOT DELETE.** The `messages` rows stay, which is what
/// makes the re-sync able to link back to them and is the same policy
/// [`crate::reconcile`] records for `VANISHED`. Deleting here would throw away
/// exactly the bodies the clause asks to preserve.
///
/// ⚠⚠ **ORDER, for the reason `apply_vanished` gives**: `message_mailboxes` is
/// reached *through* `message_remote_ids`, so the memberships must go first —
/// except here the membership delete is by `mailbox_id` alone and does not need
/// the UID mapping, so both are direct. Stated because the two functions look
/// alike and only one of them has the dependency.
pub fn drop_local_uids(conn: &Connection, mailbox_id: i64) -> Result<Dropped, crate::SyncError> {
    let memberships = conn.execute(
        "DELETE FROM message_mailboxes WHERE mailbox_id = ?1",
        [mailbox_id],
    )?;
    let remote_ids = conn.execute(
        "DELETE FROM message_remote_ids WHERE mailbox_id = ?1",
        [mailbox_id],
    )?;
    Ok(Dropped {
        remote_ids,
        memberships,
    })
}

/// Find a stored message this envelope is certainly a copy of.
///
/// ⚠⚠ All three fields must match, and `message_id_hdr` must be present — a
/// message with no `Message-ID` has no identity to match on and is always
/// stored fresh. A `NULL = NULL` comparison in SQL is not true anyway, but
/// relying on that would be relying on a subtlety instead of stating the rule.
///
/// ⚠ Scoped to the ACCOUNT. The same message delivered to two accounts is two
/// messages: they have different flags, different mailboxes, and deleting one
/// must not affect the other.
pub fn find_existing(
    conn: &Connection,
    account_id: i64,
    message_id_hdr: Option<&str>,
    date_received: i64,
    size_bytes: i64,
) -> Result<Option<i64>, crate::SyncError> {
    let Some(mid) = message_id_hdr.filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    match conn.query_row(
        "SELECT id FROM messages
          WHERE account_id = ?1 AND message_id_hdr = ?2
            AND date_received = ?3 AND size_bytes = ?4
          ORDER BY id LIMIT 1",
        rusqlite::params![account_id, mid, date_received, size_bytes],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(id) => Ok(Some(id)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(crate::SyncError::Sqlite(e)),
    }
}

/// Re-file an existing message into a mailbox under a new UID.
///
/// ⚠ `INSERT OR REPLACE` on both: the reset dropped these rows moments ago, but
/// a pass that is retried after a partial failure must not fail on a row it
/// already wrote. The primary keys make the replace exact.
pub fn relink(
    conn: &Connection,
    message_id: i64,
    mailbox_id: i64,
    uid: u32,
    date_received: i64,
) -> Result<(), crate::SyncError> {
    conn.execute(
        "INSERT OR REPLACE INTO message_remote_ids (message_id, mailbox_id, uid)
         VALUES (?1, ?2, ?3)",
        rusqlite::params![message_id, mailbox_id, uid as i64],
    )?;
    // ⚠ The ordering columns are copied from `messages`, which is what
    // `lm-ingest` does on insert and what the list query reads. Leaving them
    // NULL puts the message at one end of every sort with nothing to say why.
    conn.execute(
        "INSERT OR REPLACE INTO message_mailboxes
           (message_id, mailbox_id, sender_sort_key_a, sender_sort_key_b,
            sender_display, date_received)
         SELECT ?1, ?2, sender_sort_key_a, sender_sort_key_b, sender_display, ?3
           FROM messages WHERE id = ?1",
        rusqlite::params![message_id, mailbox_id, date_received],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, lm_store::Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let s = lm_store::Store::open(dir.path().join("s.db")).expect("store");
        s.conn()
            .execute_batch(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1,'u','A','a@e.test','imap','{}','h','{}','{}',0,0);
                 INSERT INTO mailboxes (id, account_id, name, path) VALUES (1,1,'INBOX','INBOX');
                 INSERT INTO mailboxes (id, account_id, name, path) VALUES (2,1,'Sent','Sent');",
            )
            .expect("seed");
        (dir, s)
    }

    fn msg(conn: &Connection, id: i64, mid: Option<&str>, date: i64, size: i64) {
        conn.execute(
            "INSERT INTO messages (id, account_id, message_id_hdr, subject, sender_display,
                                   date_received, size_bytes, body_state, created_at, updated_at)
             VALUES (?1, 1, ?2, 's', 'd', ?3, ?4, 'full', 0, 0)",
            rusqlite::params![id, mid, date, size],
        )
        .expect("message");
        conn.execute(
            "INSERT INTO message_mailboxes (message_id, mailbox_id, date_received)
             VALUES (?1, 1, ?2)",
            rusqlite::params![id, date],
        )
        .expect("membership");
        conn.execute(
            "INSERT INTO message_remote_ids (message_id, mailbox_id, uid) VALUES (?1, 1, ?1)",
            [id],
        )
        .expect("remote id");
    }

    #[test]
    fn dropping_local_uids_clears_one_mailbox_and_leaves_the_other() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        msg(c, 2, Some("<b@x>"), 200, 20);
        c.execute(
            "INSERT INTO message_remote_ids (message_id, mailbox_id, uid) VALUES (1, 2, 77)",
            [],
        )
        .expect("other mailbox");

        let dropped = drop_local_uids(c, 1).expect("drop");
        assert_eq!(dropped.remote_ids, 2, "only this mailbox may be dropped");
        assert_eq!(dropped.memberships, 2);
        let left: i64 = c
            .query_row(
                "SELECT count(*) FROM message_remote_ids WHERE mailbox_id = 2",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(left, 1, "another mailbox's UIDs must survive");
    }

    /// ⚠⚠ The whole point of the clause: the BODIES stay, so the re-sync can
    /// link back to them instead of downloading the mailbox again.
    #[test]
    fn dropping_local_uids_keeps_the_messages_themselves() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        drop_local_uids(c, 1).expect("drop");
        let rows: i64 = c
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .expect("count");
        assert_eq!(
            rows, 1,
            "deleting here would throw away what step 2 preserves"
        );
    }

    #[test]
    fn an_identical_envelope_finds_the_stored_message() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        assert_eq!(
            find_existing(c, 1, Some("<a@x>"), 100, 10).expect("find"),
            Some(1)
        );
    }

    /// ⚠⚠ **THE SECURITY ROW.** A `Message-ID` is chosen by the SENDER. Keyed on
    /// it alone, an attacker who knows an id a legitimate message will carry can
    /// deliver one first and have the real message deduped away — silently, on
    /// a message the user was supposed to read. `INTERNALDATE` is the SERVER's
    /// clock and cannot be made to equal a future delivery's.
    #[test]
    fn a_matching_message_id_with_a_different_date_or_size_is_not_a_match() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        assert_eq!(
            find_existing(c, 1, Some("<a@x>"), 101, 10).expect("find"),
            None,
            "a different INTERNALDATE is a different message"
        );
        assert_eq!(
            find_existing(c, 1, Some("<a@x>"), 100, 11).expect("find"),
            None,
            "a different size is a different message"
        );
    }

    /// ⚠ No `Message-ID` means no identity to match on, so it is always stored
    /// fresh. Matching those together would collapse every anonymous message in
    /// a mailbox that shared a date and size onto one row.
    #[test]
    fn a_message_with_no_message_id_never_matches() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, None, 100, 10);
        assert_eq!(find_existing(c, 1, None, 100, 10).expect("find"), None);
        assert_eq!(find_existing(c, 1, Some(""), 100, 10).expect("find"), None);

        // ⚠⚠ AND THE CASE SQL DOES NOT PROTECT. Against a stored NULL, `= ''`
        // is NULL and matches nothing — so a missing guard is invisible. A
        // message whose header is literally `Message-ID: <>` stores an EMPTY
        // STRING, and then `'' = ''` matches every other one of them. That is a
        // real shape: mailing-list digests and some appliances emit it.
        msg(c, 2, Some(""), 200, 20);
        assert_eq!(
            find_existing(c, 1, Some(""), 200, 20).expect("find"),
            None,
            "an empty Message-ID is not an identity"
        );
    }

    /// ⚠ The same message delivered to two accounts is two messages: different
    /// flags, different mailboxes, and deleting one must not affect the other.
    #[test]
    fn a_match_does_not_cross_accounts() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        assert_eq!(
            find_existing(c, 2, Some("<a@x>"), 100, 10).expect("find"),
            None
        );
    }

    #[test]
    fn relinking_restores_a_message_to_a_mailbox_under_a_new_uid() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        drop_local_uids(c, 1).expect("drop");
        relink(c, 1, 1, 9001, 100).expect("relink");

        let uid: i64 = c
            .query_row(
                "SELECT uid FROM message_remote_ids WHERE mailbox_id = 1 AND message_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("uid");
        assert_eq!(uid, 9001, "the NEW uidvalidity's uid, not the old one");
        let filed: i64 = c
            .query_row(
                "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1 AND message_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("filed");
        assert_eq!(filed, 1, "and it is back in the mailbox");
    }

    /// ⚠ A retried pass must not fail on a row it already wrote.
    #[test]
    fn relinking_twice_is_not_an_error() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        drop_local_uids(c, 1).expect("drop");
        relink(c, 1, 1, 9001, 100).expect("first");
        relink(c, 1, 1, 9001, 100).expect("second must not fail");
    }

    /// ⚠ The ordering columns are copied from `messages`. Left NULL, the message
    /// sorts at one end of every list with nothing to say why.
    #[test]
    fn relinking_copies_the_ordering_columns() {
        let (_d, s) = store();
        let c = s.conn();
        msg(c, 1, Some("<a@x>"), 100, 10);
        c.execute(
            "UPDATE messages SET sender_display = 'Ada' WHERE id = 1",
            [],
        )
        .expect("display");
        drop_local_uids(c, 1).expect("drop");
        relink(c, 1, 1, 9001, 100).expect("relink");
        let (disp, date): (Option<String>, Option<i64>) = c
            .query_row(
                "SELECT sender_display, date_received FROM message_mailboxes
                  WHERE mailbox_id = 1 AND message_id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("row");
        assert_eq!(disp.as_deref(), Some("Ada"));
        assert_eq!(date, Some(100));
    }
}
