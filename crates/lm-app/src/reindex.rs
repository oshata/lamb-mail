//! (d) The reindex path — recovering `fts_body` for rows migration 0008 blocked.
//!
//! # What was blocked, and why it is recoverable after all
//!
//! `0008_fts_body.sql` added `fts_body` and marked **every existing row**
//! `attach_text_state = 'blocked'`, because those rows have no `fts_body` and
//! [`crate::attach_text`] refuses to rewrite an FTS row without one — rewriting
//! with an empty body would destroy that message's own body indexing, silently.
//!
//! ⚠⚠ **0008 ALSO SAID THEIR BODY TEXT WAS "UNRECOVERABLE", AND THAT WAS TOO
//! STRONG.** It is unrecoverable *from a migration*, which is SQL and cannot
//! reach the blob store. But `message_parts.blob_hash` dates from migration
//! **0001**, so a pre-0008 store already holds every part's TRANSFER-DECODED
//! bytes on disk. Measured before this module was written: 12 of 12 blocked
//! rows recovered, each verified to be that message's OWN body rather than
//! merely readable bytes — `docs/spike/reindex-feasibility-2026-08-29-s24.log`.
//!
//! # Why this sets `'pending'` rather than rewriting the index itself
//!
//! ⚠⚠ The FTS rewrite is a `DELETE` plus a six-column `INSERT`, and
//! `attach_text.rs` already does it with the refuse-on-NULL-`fts_body` guard
//! that exists **because getting it wrong destroys body indexing with nothing
//! thrown**. Duplicating that here would be a second place for the same
//! dangerous edit to be wrong. So this pass does the one thing only it can do —
//! recover `fts_body` — and hands the row to the queue that already knows how
//! to rewrite the index.
//!
//! # The derivation, and where it is faithful
//!
//! `lm_ingest::from_mime` sets `fts_body` from `msg.part_text(raw, text_part)`,
//! which is `decode_body` (transfer decoding) followed by `decode_text`
//! (charset → UTF-8). **The blob is the output of `decode_body`**, so only
//! `decode_text` is left to redo, and `message_parts.charset` holds what the
//! part declared.
//!
//! ⚠ `Content-Language` is NOT stored per part, so it is passed as `None`. It
//! is a tiebreak hint inside `decode_text`'s charset heuristics, so a message
//! whose charset was ambiguous AND which declared a language could recover text
//! that differs from what the original ingest produced. Named rather than
//! hidden; it cannot be fixed without a schema change.

use rusqlite::Connection;

/// What one reindex pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reindexed {
    /// Rows that had a recoverable body and are now `'pending'`.
    pub recovered: u64,
    /// Rows left `'blocked'` — no text part with a downloaded blob.
    ///
    /// ⚠ NOT a failure. A message whose body was never downloaded has no body
    /// text to index, and never had: leaving it blocked is the honest state.
    pub unrecoverable: u64,
    /// Rows whose blob is named but missing or unreadable.
    ///
    /// ⚠⚠ ITS OWN COUNT, not folded into `unrecoverable`. A row naming a blob
    /// that is gone means the store and the blob directory disagree, which is a
    /// different problem from a body that was never fetched — and one nobody
    /// would investigate if the two were summed.
    pub missing_blob: u64,
}

/// The text part of a blocked message, chosen the way `lm_mime::text_part` does.
///
/// ⚠ MIRRORS THAT RULE RATHER THAN INVENTING ONE: skip anything dispositioned
/// `attachment`, prefer `text/plain`, else any `text/*`. A different rule here
/// would index a different part than the original ingest did, so the same
/// message would match different searches depending on when it was indexed.
const PICK_TEXT_PART: &str = "\
    SELECT p.blob_hash, p.charset
      FROM message_parts p
     WHERE p.message_id = ?1
       AND p.blob_hash IS NOT NULL
       AND (p.disposition IS NULL OR p.disposition != 'attachment')
       AND p.mime_type LIKE 'text/%'
     ORDER BY CASE WHEN p.mime_type = 'text/plain' THEN 0 ELSE 1 END,
              p.part_path
     LIMIT 1";

/// Recover `fts_body` for up to `limit` blocked rows and hand them to the queue.
///
/// ⚠ Bounded per call. A store can hold 200k rows and this decodes each body;
/// an unbounded pass would be a maintenance step that blocks the app for
/// minutes on first launch after an upgrade.
pub fn reindex_blocked(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    limit: usize,
) -> Result<Reindexed, rusqlite::Error> {
    let mut out = Reindexed::default();

    let ids: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM messages WHERE attach_text_state = 'blocked' ORDER BY id LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| r.get::<_, i64>(0))?;
        rows.collect::<Result<_, _>>()?
    };

    for id in ids {
        let part: Option<(String, Option<String>)> = conn
            .query_row(PICK_TEXT_PART, [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok();
        let Some((hash, charset)) = part else {
            // No downloaded text part. Nothing was ever indexed for this body
            // and nothing can be — it stays blocked.
            out.unrecoverable += 1;
            continue;
        };
        let Ok(bytes) = blobs.get(&hash) else {
            out.missing_blob += 1;
            continue;
        };
        // ⚠ `decode_text` ONLY. The blob already holds `decode_body`'s output —
        // running the transfer decode again would mangle text that is no longer
        // base64 or quoted-printable.
        // ⚠ Through `lm-ingest`, NOT by calling `lm_mime` here. The canonical
        //   `fts_body` derivation is `from_mime`'s, and the helper sits beside
        //   it so the two cannot drift into indexing the same message
        //   differently depending on when it was indexed.
        let text = lm_ingest::fts_body_from_decoded(&bytes, charset.as_deref());
        conn.execute(
            "UPDATE messages SET fts_body = ?1, attach_text_state = 'pending' WHERE id = ?2",
            rusqlite::params![text, id],
        )?;
        out.recovered += 1;
    }
    Ok(out)
}

/// How many rows are still blocked — what a caller reports before and after.
pub fn blocked_count(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row(
        "SELECT count(*) FROM messages WHERE attach_text_state = 'blocked'",
        [],
        |r| r.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::tests_support::store;

    /// A blocked message with one part, as an upgraded pre-0008 store holds it:
    /// `fts_body` NULL, state `'blocked'`, and the part's blob already on disk.
    fn seed(c: &Connection, id: i64, mime: &str, disp: Option<&str>, hash: Option<&str>) {
        c.execute_batch(
            "INSERT OR IGNORE INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1,'u','A','a@e.test','imap','{}','h','{}','{}',0,0);",
        )
        .expect("account");
        c.execute(
            "INSERT OR IGNORE INTO messages
               (id, account_id, subject, sender_display, sender_addr, to_addrs,
                date_received, body_state, has_attachments, fts_body,
                attach_text_state, created_at, updated_at)
             VALUES (?1, 1, 's', 'A <a@e.test>', 'a@e.test', '[]', 100, 'full', 0,
                     NULL, 'blocked', 0, 0)",
            [id],
        )
        .expect("message");
        c.execute(
            "INSERT INTO message_parts
               (message_id, part_path, mime_type, charset, disposition, size_bytes, blob_hash)
             VALUES (?1, ?2, ?3, 'utf-8', ?4, 10, ?5)",
            rusqlite::params![
                id,
                format!("{mime}-{}", hash.unwrap_or("x")),
                mime,
                disp,
                hash
            ],
        )
        .expect("part");
    }

    fn blobs_with(pairs: &[(&str, &[u8])]) -> (tempfile::TempDir, lm_blob::Blobs) {
        let dir = tempfile::tempdir().expect("tmp");
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        for (_, bytes) in pairs {
            blobs.put(bytes).expect("put");
        }
        (dir, blobs)
    }

    /// The whole point: a row 0008 blocked comes back, with its real body.
    #[test]
    fn a_blocked_row_with_a_downloaded_text_part_is_recovered_and_queued() {
        let (_sd, s) = store();
        let c = s.conn();
        let body = b"the body that migration 0008 could not reach";
        let (_d, blobs) = blobs_with(&[("h", body)]);
        let hash = blobs.put(body).expect("put");
        seed(c, 1, "text/plain", None, Some(&hash));

        let r = reindex_blocked(c, &blobs, 10).expect("reindex");
        assert_eq!(r.recovered, 1, "{r:?}");
        let (fts, state): (Option<String>, String) = c
            .query_row(
                "SELECT fts_body, attach_text_state FROM messages WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            fts.as_deref(),
            Some("the body that migration 0008 could not reach")
        );
        // ⚠ 'pending', NOT 'done'. This pass recovers the body; the queue that
        // already knows how to rewrite an FTS row does that half.
        assert_eq!(state, "pending");
    }

    /// ⚠ NOT a failure, and counted separately. A body that was never
    /// downloaded has no text to index and never had.
    #[test]
    fn a_row_with_no_downloaded_part_stays_blocked() {
        let (_sd, s) = store();
        let c = s.conn();
        let (_d, blobs) = blobs_with(&[]);
        seed(c, 1, "text/plain", None, None);
        let r = reindex_blocked(c, &blobs, 10).expect("reindex");
        assert_eq!((r.recovered, r.unrecoverable), (0, 1), "{r:?}");
        let state: String = c
            .query_row(
                "SELECT attach_text_state FROM messages WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            state, "blocked",
            "a row with nothing to recover was queued anyway"
        );
    }

    /// ⚠⚠ ITS OWN COUNT. A named blob that is gone means the store and the blob
    /// directory disagree — a different problem from a body never fetched, and
    /// one nobody would investigate if the two were summed.
    #[test]
    fn a_named_blob_that_is_missing_is_counted_apart_from_never_downloaded() {
        let (_sd, s) = store();
        let c = s.conn();
        let (_d, blobs) = blobs_with(&[]);
        seed(c, 1, "text/plain", None, Some("deadbeefdeadbeef"));
        let r = reindex_blocked(c, &blobs, 10).expect("reindex");
        assert_eq!(
            (r.recovered, r.unrecoverable, r.missing_blob),
            (0, 0, 1),
            "{r:?}"
        );
    }

    /// Mirrors `lm_mime::text_part`: prefer `text/plain`, else any `text/*`.
    /// ❗ A different rule here would index a different part than delivery did,
    /// so the same message would match different searches depending on WHEN it
    /// was indexed.
    #[test]
    fn text_plain_is_preferred_over_text_html_as_lm_mime_does() {
        let (_sd, s) = store();
        let c = s.conn();
        let (_d, blobs) = blobs_with(&[]);
        let html = blobs.put(b"<p>html body</p>").expect("put");
        let plain = blobs.put(b"plain body").expect("put");
        seed(c, 1, "text/html", None, Some(&html));
        seed(c, 1, "text/plain", None, Some(&plain));
        reindex_blocked(c, &blobs, 10).expect("reindex");
        let fts: Option<String> = c
            .query_row("SELECT fts_body FROM messages WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            fts.as_deref(),
            Some("plain body"),
            "the html part was indexed instead"
        );
    }

    /// `lm_mime::text_part` skips `disposition = 'attachment'`, so this must.
    #[test]
    fn an_attachment_dispositioned_text_part_is_not_the_body() {
        let (_sd, s) = store();
        let c = s.conn();
        let (_d, blobs) = blobs_with(&[]);
        let att = blobs.put(b"attached notes.txt").expect("put");
        seed(c, 1, "text/plain", Some("attachment"), Some(&att));
        let r = reindex_blocked(c, &blobs, 10).expect("reindex");
        assert_eq!(
            (r.recovered, r.unrecoverable),
            (0, 1),
            "an attachment was indexed as the body"
        );
    }

    /// ⚠⚠ THE DRIFT GUARD, and the invariant the whole design rests on: the
    /// text recovered from a blob must equal what `from_mime` puts in
    /// `fts_body` at delivery. If these two ever disagree, the same message
    /// matches different searches depending on when it was indexed.
    #[test]
    fn the_recovered_text_matches_what_from_mime_would_have_indexed() {
        let raw = b"From: a@e.test\r\nSubject: s\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nbody text here\r\n";
        let msg = lm_mime::parse_message(raw, lm_mime::Limits::default());
        let mut budget = 1 << 20;
        let part = msg.text_part().expect("a text part");
        let at_delivery = msg.part_text(raw, part, &mut budget).0.text;

        // what the blob holds: `decode_body`'s output, per 06 §1
        let mut b2 = 1 << 20;
        let (decoded_bytes, _) = lm_mime::decode_body(raw, part, &mut b2);
        let recovered = lm_ingest::fts_body_from_decoded(&decoded_bytes, Some("utf-8"));

        assert_eq!(recovered, at_delivery, "the two derivations disagree");
    }

    #[test]
    fn the_pass_is_bounded_by_its_limit() {
        let (_sd, s) = store();
        let c = s.conn();
        let (_d, blobs) = blobs_with(&[]);
        for id in 1..=5 {
            let h = blobs.put(format!("body {id}").as_bytes()).expect("put");
            seed(c, id, "text/plain", None, Some(&h));
        }
        let r = reindex_blocked(c, &blobs, 2).expect("reindex");
        assert_eq!(r.recovered, 2, "the limit was not honoured: {r:?}");
        assert_eq!(blocked_count(c).unwrap(), 3);
    }
}
