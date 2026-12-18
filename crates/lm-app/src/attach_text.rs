//! 04 §172's attachment-text queue — "extracted lazily on a low-priority queue
//! rather than during sync".
//!
//! One pass takes a bounded batch of messages whose attachments have not been
//! looked at, extracts what text it can, and rewrites their FTS row to carry it.
//!
//! ⚠⚠ THE REWRITE IS THE DANGEROUS PART, NOT THE EXTRACTION. A contentless FTS5
//! row cannot be part-updated and cannot be read back — measured against the
//! bundled SQLite 3.50.2, see migration 0008 — so adding attachment text means
//! DELETE plus a six-column INSERT. Every other column has to be reproduced
//! exactly, and a column reproduced *wrongly* does not error: the message stays
//! in the list, opens normally, and quietly stops matching searches it used to.
//! That is why `fts_body` exists and why the address columns come from
//! `lm_ingest`'s own derivation rather than a second one written here.

use lm_extract::Kind;

/// What one pass did. ⚠ Counted rather than logged per message: a mailbox
/// migration can queue 200k of these and a line each is not a log, it is a
/// denial of service against whoever reads it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pass {
    pub examined: usize,
    pub extracted: usize,
    pub empty: usize,
    pub failed: usize,
}

/// How many messages one pass will take.
///
/// ⚠ Bounded so the pass is interruptible and the writer is not held for the
/// length of a mailbox. The queue is "low-priority" in 04 §172's words, which
/// is a statement about not competing with sync — a batch that never ends
/// competes with everything.
pub const BATCH: usize = 32;

/// One message's worth of work, read before any blob I/O.
struct Job {
    id: i64,
    parts: Vec<(Option<String>, Option<String>, Option<String>)>,
}

/// Selects up to `BATCH` messages that still need looking at.
///
/// ⚠⚠ `attach_text_state = 'pending'` AND NOTHING ELSE. In particular NOT
/// `has_attachments = 1`: 0008 sets `'blocked'` on every pre-0008 row precisely
/// because those rows have no `fts_body` and their FTS row therefore cannot be
/// rebuilt without erasing the indexed body. Selecting on `has_attachments`
/// would pick them straight back up and do exactly the damage the migration
/// exists to prevent.
fn take_batch(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<Job>> {
    let mut st = conn.prepare(
        "SELECT id FROM messages
          WHERE attach_text_state = 'pending'
          ORDER BY id
          LIMIT ?1",
    )?;
    let ids: Vec<i64> = st
        .query_map([BATCH as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    let mut jobs = Vec::with_capacity(ids.len());
    for id in ids {
        let mut ps = conn.prepare(
            "SELECT mime_type, filename, blob_hash
               FROM message_parts
              WHERE message_id = ?1 AND blob_hash IS NOT NULL",
        )?;
        let parts = ps
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        jobs.push(Job { id, parts });
    }
    Ok(jobs)
}

/// Rewrites one message's FTS row so it carries `text` as its attachment text.
///
/// ⚠⚠ REFUSES WHEN `fts_body` IS NULL, and the refusal is the whole safety
/// property. A NULL body means the row predates 0008 and its indexed text is
/// unrecoverable; rewriting anyway would substitute an empty body and destroy
/// the message's own body indexing with no error anywhere. `take_batch` should
/// never hand one over — this is the second lock on the same door, because the
/// cost of being wrong is silent and permanent.
fn rewrite_fts(conn: &rusqlite::Connection, id: i64, text: &str) -> Result<bool, rusqlite::Error> {
    // ⚠ Named because clippy is right that the tuple is unreadable — and
    // because the ORDER of these columns is the thing that must not drift from
    // the SELECT below. A mis-ordered pair of `Option<String>`s type-checks
    // perfectly and silently swaps two FTS columns.
    type FtsSource = (
        i64,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Option<FtsSource> = conn
        .query_row(
            "SELECT f.rowid, m.subject, m.fts_body, m.sender_display, m.sender_addr,
                    m.to_addrs, m.cc_addrs
               FROM messages m JOIN fts_map f ON f.message_id = m.id
              WHERE m.id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .ok();

    let Some((rowid, subject, fts_body, display, sender_addr, to_addrs, cc_addrs)) = row else {
        return Ok(false);
    };
    let Some(body) = fts_body else {
        return Ok(false);
    };

    conn.execute("DELETE FROM messages_fts WHERE rowid = ?1", [rowid])?;
    conn.execute(
        "INSERT INTO messages_fts
           (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            rowid,
            subject.unwrap_or_default(),
            // ⚠ `lm_ingest`'s derivations, not copies of them. See the note on
            // `addresses_fts`: a second answer to "what does this match" would
            // diverge silently.
            lm_ingest::sender_fts(&display, sender_addr.as_deref()),
            lm_ingest::addresses_fts(to_addrs.as_deref()),
            lm_ingest::addresses_fts(cc_addrs.as_deref()),
            body,
            text,
        ],
    )?;
    Ok(true)
}

/// Runs one bounded pass.
///
/// `read_blob` is injected so this is testable without a blob store — and
/// because the queue must work the same whether a blob is present or was swept
/// by 06 §5's retention.
pub fn run_pass(
    conn: &rusqlite::Connection,
    read_blob: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> rusqlite::Result<Pass> {
    let jobs = take_batch(conn)?;
    let mut pass = Pass::default();

    for job in jobs {
        pass.examined += 1;
        let mut texts: Vec<String> = Vec::new();
        let mut any_failed = false;
        let mut any_kind = false;

        for (mime, filename, hash) in &job.parts {
            // ⚠⚠ THE FILENAME IS INDEXED WHETHER OR NOT ITS CONTENT CAN BE.
            // "the figures are in q3-results.xlsx" is a thing people search
            // for, and this build cannot read a spreadsheet — but it can make
            // the NAME findable, and a name is often all the user remembers.
            // ⚠ It also means an image attachment contributes something: a
            // JPEG has no text and `holiday-invoice.jpg` is still a search
            // term. That is why `none` below means "not even a filename".
            if let Some(n) = filename.as_deref() {
                let n = n.trim();
                if !n.is_empty() {
                    texts.push(n.to_string());
                }
            }
            let Some(kind) = Kind::of(mime.as_deref().unwrap_or(""), filename.as_deref()) else {
                continue;
            };
            any_kind = true;
            let Some(hash) = hash.as_deref() else {
                continue;
            };
            // ⚠ A missing blob is not a failure. 06 §5's sweep removes bodies
            // of mail the user deleted, and a message whose blob is gone has
            // nothing to extract and nothing wrong with it.
            let Some(bytes) = read_blob(hash) else {
                continue;
            };
            match lm_extract::extract(kind, &bytes) {
                Ok(t) if !t.is_empty() => texts.push(t),
                Ok(_) => {}
                // ⚠ Recorded, not propagated. One unreadable PDF must not stop
                // the other attachments on the same message being indexed.
                Err(_) => any_failed = true,
            }
        }

        let joined = texts.join(" ");
        // ⚠⚠ `failed` OUTRANKS `done`, AND THAT ORDERING IS NOT COSMETIC.
        // Since filenames are indexed whether or not their content can be read,
        // a message whose only PDF was malformed still produces non-empty text
        // — so a `!joined.is_empty()` test first would mark it `done` and the
        // fact that a document could not be READ would vanish from the state
        // and from the counts. Caught by the terminal-failure test, which
        // started reporting `extracted: 1, failed: 0` the moment filenames went
        // in. Both are true; the state records the worse one.
        let state = if any_failed {
            pass.failed += 1;
            // ⚠⚠ TERMINAL. A malformed PDF fails identically every pass, and a
            // queue that retries it is a background loop that never drains.
            "failed"
        } else if !joined.is_empty() {
            pass.extracted += 1;
            "done"
        } else if any_kind {
            pass.empty += 1;
            "done"
        } else {
            pass.empty += 1;
            "none"
        };

        // ⚠ The row is rewritten only when there is text to add. A message with
        // no extractable attachment has nothing to change, and rewriting it
        // anyway would be a delete-and-reinsert of an index row for no reason —
        // the one operation in this file that can lose data.
        if !joined.is_empty() && !rewrite_fts(conn, job.id, &joined)? {
            // The refusal above fired: no `fts_body`, so this row cannot be
            // rebuilt. Say so in the state rather than marking it done.
            conn.execute(
                "UPDATE messages SET attach_text_state = 'blocked' WHERE id = ?1",
                [job.id],
            )?;
            continue;
        }
        conn.execute(
            "UPDATE messages SET attach_text_state = ?2 WHERE id = ?1",
            rusqlite::params![job.id, state],
        )?;
    }
    Ok(pass)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::tests_support::store;

    /// Seeds one message with one attachment part, ready for the queue.
    fn seed(c: &rusqlite::Connection, id: i64, body: Option<&str>, mime: &str, name: &str) {
        c.execute_batch(
            "INSERT OR IGNORE INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1,'u','A','a@e.test','imap','{}','h','{}','{}',0,0);",
        )
        .expect("account");
        c.execute(
            "INSERT INTO messages
               (id, account_id, subject, sender_display, sender_addr, to_addrs,
                date_received, body_state, has_attachments, fts_body,
                attach_text_state, created_at, updated_at)
             VALUES (?1, 1, 'Quarterly figures', 'Alex <alex@e.test>', 'alex@e.test',
                     '[]', 100, 'full', 1, ?2, 'pending', 0, 0)",
            rusqlite::params![id, body],
        )
        .expect("message");
        c.execute(
            "INSERT INTO message_parts
               (message_id, part_path, mime_type, filename, size_bytes, blob_hash)
             VALUES (?1, '2', ?2, ?3, 10, 'HASH')",
            rusqlite::params![id, mime, name],
        )
        .expect("part");
        c.execute("INSERT INTO fts_map (message_id) VALUES (?1)", [id])
            .expect("map");
        let rowid = c.last_insert_rowid();
        c.execute(
            "INSERT INTO messages_fts
               (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
             VALUES (?1, 'Quarterly figures', 'Alex <alex@e.test> alex@e.test', '', '', ?2, '')",
            rusqlite::params![rowid, body.unwrap_or_default()],
        )
        .expect("fts");
    }

    fn matches(c: &rusqlite::Connection, term: &str) -> i64 {
        c.query_row(
            "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?1",
            [term],
            |r| r.get(0),
        )
        .unwrap_or(-1)
    }

    fn state_of(c: &rusqlite::Connection, id: i64) -> String {
        c.query_row(
            "SELECT attach_text_state FROM messages WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .expect("state")
    }

    #[test]
    fn a_text_attachment_becomes_searchable() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, 1, Some("the body text"), "text/plain", "notes.txt");
        let p = run_pass(c, &|_| Some(b"aardvark ledger".to_vec())).expect("pass");
        assert_eq!(p.extracted, 1, "{p:?}");
        assert_eq!(state_of(c, 1), "done");
        assert_eq!(matches(c, "aardvark"), 1, "attachment text not indexed");
    }

    /// ⚠⚠ THE REGRESSION THAT MATTERS. The rewrite replaces all six columns, so
    /// a body column supplied wrongly makes the message stop matching its own
    /// text — with nothing thrown, nothing logged, and the message still in the
    /// list. This is the assertion that migration 0008 exists to make possible.
    #[test]
    fn the_body_is_still_searchable_after_the_rewrite() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, 1, Some("pangolin invoice"), "text/plain", "notes.txt");
        assert_eq!(matches(c, "pangolin"), 1, "fixture is wrong");
        run_pass(c, &|_| Some(b"aardvark".to_vec())).expect("pass");
        assert_eq!(
            matches(c, "pangolin"),
            1,
            "the rewrite destroyed the body index"
        );
        assert_eq!(matches(c, "aardvark"), 1, "and did not add the attachment");
    }

    /// ⚠⚠ A ROW WITH NO `fts_body` MUST NOT BE REWRITTEN. Its body text is
    /// unrecoverable, so a rewrite would substitute nothing for it. The queue
    /// marks it `blocked` and leaves the index alone.
    #[test]
    fn a_row_without_a_stored_body_is_refused_not_rewritten() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, 1, None, "text/plain", "notes.txt");
        // The fixture put real text in the index even though the column is NULL
        // — which is exactly a pre-0008 row.
        c.execute(
            "UPDATE messages_fts SET attachment_text='' WHERE rowid=1",
            [],
        )
        .ok();
        c.execute("DELETE FROM messages_fts WHERE rowid = 1", [])
            .expect("clear");
        c.execute(
            "INSERT INTO messages_fts
               (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
             VALUES (1,'Quarterly figures','Alex',' ',' ','pangolin invoice','')",
            [],
        )
        .expect("reinsert");

        run_pass(c, &|_| Some(b"aardvark".to_vec())).expect("pass");
        assert_eq!(
            state_of(c, 1),
            "blocked",
            "a row with no fts_body must not be marked done"
        );
        assert_eq!(
            matches(c, "pangolin"),
            1,
            "the refusal did not hold — body index destroyed"
        );
    }

    /// ⚠ Terminal. A malformed PDF fails the same way every pass; retrying it
    /// forever is a queue that never drains.
    #[test]
    fn an_unreadable_attachment_is_failed_and_not_retried() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, 1, Some("body"), "application/pdf", "broken.pdf");
        let p = run_pass(c, &|_| Some(b"not a pdf at all".to_vec())).expect("pass");
        assert_eq!(p.failed, 1, "{p:?}");
        assert_eq!(state_of(c, 1), "failed");
        // ⚠ And the FILENAME still made it in. An unreadable document is not an
        // unfindable one — "broken.pdf" is exactly what the user will type.
        assert_eq!(matches(c, "broken"), 1, "filename lost with the failure");
        // The next pass must not pick it up again.
        let p2 = run_pass(c, &|_| Some(b"not a pdf at all".to_vec())).expect("pass2");
        assert_eq!(p2.examined, 0, "a failed message was retried");
    }

    /// An attachment this build cannot read text from is not a defect — and its
    /// NAME is still worth having.
    ///
    /// ⚠ A JPEG contributes no extracted text but does contribute
    /// `holiday-invoice.jpg`, which is frequently the only thing the user
    /// remembers. So this is `done` with the filename indexed, not `failed`.
    #[test]
    fn an_image_attachment_contributes_its_filename_and_is_not_a_failure() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, 1, Some("body"), "image/jpeg", "holiday-invoice.jpg");
        let p = run_pass(c, &|_| Some(vec![0xFF, 0xD8])).expect("pass");
        assert_eq!(p.failed, 0, "{p:?}");
        assert_eq!(state_of(c, 1), "done");
        assert_eq!(
            matches(c, "holiday"),
            1,
            "the filename of an unreadable attachment was not indexed"
        );
    }

    /// ⚠ The filename is indexed for readable attachments too, alongside the
    /// text — a user searching "q3-results" should find it whether or not the
    /// words inside matched.
    #[test]
    fn a_filename_is_searchable_alongside_the_extracted_text() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, 1, Some("body"), "text/plain", "q3-results.txt");
        run_pass(c, &|_| Some(b"aardvark".to_vec())).expect("pass");
        assert_eq!(matches(c, "aardvark"), 1, "text not indexed");
        assert_eq!(matches(c, "q3"), 1, "filename not indexed");
    }

    /// ⚠ A swept blob is not a failure — 06 §5 removes bodies of deleted mail.
    #[test]
    fn a_missing_blob_is_not_a_failure() {
        let (_d, s) = store();
        let c = s.conn();
        seed(c, 1, Some("body"), "text/plain", "notes.txt");
        let p = run_pass(c, &|_| None).expect("pass");
        assert_eq!(p.failed, 0, "{p:?}");
        assert_eq!(state_of(c, 1), "done");
    }
}
