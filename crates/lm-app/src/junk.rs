//! Two-layer local junk classifier — 04 §10.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};

use crate::imap_ops::{self, ActionOutcome};

pub const TRAINING_MIN_CORRECTIONS: i64 = 200;

#[derive(Debug, Clone, PartialEq)]
pub enum JunkVerdict {
    ServerSpam,
    LocalSpam { training_mode: bool, score: f64 },
    Ham { score: f64 },
}

#[derive(Debug, Clone, Copy)]
struct JunkStats {
    spam_docs: i64,
    ham_docs: i64,
    corrections: i64,
}

fn read_stats(conn: &Connection) -> Result<JunkStats, lm_store::StoreError> {
    let row = conn
        .query_row(
            "SELECT spam_docs, ham_docs, corrections FROM junk_stats WHERE id = 1",
            [],
            |r| {
                Ok(JunkStats {
                    spam_docs: r.get(0)?,
                    ham_docs: r.get(1)?,
                    corrections: r.get(2)?,
                })
            },
        )
        .optional()?;
    Ok(row.unwrap_or(JunkStats {
        spam_docs: 0,
        ham_docs: 0,
        corrections: 0,
    }))
}

pub fn server_verdict(conn: &Connection, blobs: &lm_blob::Blobs, message_id: i64) -> bool {
    let raw_hash: Option<String> = conn
        .query_row(
            "SELECT raw_blob FROM messages WHERE id = ?1",
            [message_id],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    let Some(hash) = raw_hash else {
        return false;
    };
    let Ok(bytes) = blobs.get(&hash) else {
        return false;
    };
    let headers = lm_mime::parse_headers(&bytes, lm_mime::Limits::default());
    let flag_yes = headers
        .decoded("X-Spam-Flag")
        .is_some_and(|(v, _)| v.trim().to_ascii_uppercase().starts_with("YES"));
    let status_yes = headers
        .decoded("X-Spam-Status")
        .is_some_and(|(v, _)| v.trim().to_ascii_uppercase().starts_with("YES"));
    flag_yes || status_yes
}

pub fn tokenize(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        let tok = raw.to_ascii_lowercase();
        let len = tok.len();
        if !(3..=40).contains(&len) {
            continue;
        }
        if seen.insert(tok.clone()) {
            out.push(tok);
            if out.len() >= 500 {
                break;
            }
        }
    }
    out
}

fn message_tokens(conn: &Connection, message_id: i64) -> Result<Vec<String>, lm_store::StoreError> {
    let row = conn
        .query_row(
            "SELECT COALESCE(subject, ''), COALESCE(sender_name, ''), COALESCE(sender_addr, ''),
                    COALESCE(fts_body, preview, '')
               FROM messages
              WHERE id = ?1",
            [message_id],
            |r| {
                Ok(format!(
                    "{} {} {} {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?
                ))
            },
        )
        .optional()?;
    Ok(row.map(|s| tokenize(&s)).unwrap_or_default())
}

pub fn classify_bayes(
    conn: &Connection,
    message_id: i64,
) -> Result<JunkVerdict, lm_store::StoreError> {
    let stats = read_stats(conn)?;
    if stats.spam_docs == 0 || stats.ham_docs == 0 {
        return Ok(JunkVerdict::Ham { score: 0.0 });
    }
    let tokens = message_tokens(conn, message_id)?;
    if tokens.is_empty() {
        return Ok(JunkVerdict::Ham { score: 0.0 });
    }

    let spam_total = (stats.spam_docs as f64) + 2.0;
    let ham_total = (stats.ham_docs as f64) + 2.0;
    let mut log_odds = (stats.spam_docs as f64 / stats.ham_docs as f64).ln();

    let mut stmt =
        conn.prepare("SELECT spam_count, ham_count FROM junk_tokens WHERE token = ?1")?;
    for tok in &tokens {
        let (sc, hc): (i64, i64) = stmt
            .query_row([tok], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .unwrap_or((0, 0));
        if sc == 0 && hc == 0 {
            continue;
        }
        let p_spam = (sc as f64 + 1.0) / spam_total;
        let p_ham = (hc as f64 + 1.0) / ham_total;
        log_odds += p_spam.ln() - p_ham.ln();
    }

    if log_odds > 1.5 {
        Ok(JunkVerdict::LocalSpam {
            training_mode: stats.corrections < TRAINING_MIN_CORRECTIONS,
            score: log_odds,
        })
    } else {
        Ok(JunkVerdict::Ham { score: log_odds })
    }
}

pub fn train(
    conn: &Connection,
    _blobs: &lm_blob::Blobs,
    message_id: i64,
    is_junk: bool,
) -> Result<(), lm_store::StoreError> {
    let tokens = message_tokens(conn, message_id)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT OR IGNORE INTO junk_stats (id, spam_docs, ham_docs, corrections) VALUES (1, 0, 0, 0)",
        [],
    )?;
    if is_junk {
        tx.execute(
            "UPDATE junk_stats SET spam_docs = spam_docs + 1, corrections = corrections + 1 WHERE id = 1",
            [],
        )?;
    } else {
        tx.execute(
            "UPDATE junk_stats SET ham_docs = ham_docs + 1, corrections = corrections + 1 WHERE id = 1",
            [],
        )?;
    }
    let sql = if is_junk {
        "INSERT INTO junk_tokens (token, spam_count, ham_count) VALUES (?1, 1, 0)
         ON CONFLICT(token) DO UPDATE SET spam_count = spam_count + 1"
    } else {
        "INSERT INTO junk_tokens (token, spam_count, ham_count) VALUES (?1, 0, 1)
         ON CONFLICT(token) DO UPDATE SET ham_count = ham_count + 1"
    };
    {
        let mut stmt = tx.prepare(sql)?;
        for tok in tokens {
            stmt.execute(params![tok])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Evaluate newly arrived mail: Layer 1 server headers move unconditionally; Layer 2 Bayes moves only once past training threshold.
pub fn evaluate_on_arrival(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    mailbox_id: i64,
    now: i64,
) -> Result<Option<(i64, i64)>, String> {
    let verdict = if server_verdict(conn, blobs, message_id) {
        JunkVerdict::ServerSpam
    } else {
        classify_bayes(conn, message_id).map_err(|e| e.to_string())?
    };

    let should_move = matches!(
        verdict,
        JunkVerdict::ServerSpam
            | JunkVerdict::LocalSpam {
                training_mode: false,
                ..
            }
    );
    if !should_move {
        return Ok(None);
    }

    match imap_ops::mark_junk_message(conn, message_id, Some(mailbox_id), true, now) {
        Ok(ActionOutcome::Queued {
            account_id,
            mailbox_id,
            ..
        }) => Ok(Some((account_id, mailbox_id))),
        Ok(_) => Ok(None),
        Err(imap_ops::ActionError::NoTargetMailbox(_)) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::Store;
    use tempfile::TempDir;

    const NOW: i64 = 1_788_500_000;

    fn seed() -> (TempDir, Store, lm_blob::Blobs) {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        store
            .conn()
            .execute_batch(
                "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                    secret_handle, sync_policy, state, created_at, updated_at)
                 VALUES (1, 'u1', 'Me', 'me@e.test', 'imap', '{}', 'h', '{}', '{}', 0, 0);
                 INSERT INTO mailboxes (id, account_id, name, path, role, delimiter) VALUES
                   (1, 1, 'INBOX', 'INBOX', 'inbox', '/'),
                   (4, 1, 'Junk', 'Junk', 'junk', '/');
                 INSERT INTO threads (id, root_message_id, base_subject, message_count, unread_count, has_flagged, participants, last_date)
                 VALUES (1, 1, 'offer', 1, 1, 0, '[]', 100);",
            )
            .expect("seed");
        (dir, store, blobs)
    }

    fn insert_message(
        conn: &Connection,
        blobs: &lm_blob::Blobs,
        id: i64,
        subject: &str,
        body: &str,
        raw: Option<&[u8]>,
    ) {
        let raw_hash = raw.map(|b| blobs.put(b).expect("put raw"));
        conn.execute(
            "INSERT INTO messages
               (id, account_id, thread_id, subject, base_subject, sender_display, sender_name, sender_addr,
                to_addrs, date_received, size_bytes, flags, has_attachments, preview, body_state,
                raw_blob, created_at, updated_at, fts_body)
             VALUES (?1, 1, 1, ?2, ?2, 'Sender', 'Sender', 's@e.test', '[]', 100, 100, 0, 0, ?3, 'full', ?4, 0, 0, ?3)",
            params![id, subject, body, raw_hash],
        )
        .expect("insert msg");
        conn.execute(
            "INSERT INTO message_mailboxes (message_id, mailbox_id, date_received, sender_display)
             VALUES (?1, 1, 100, 'Sender')",
            [id],
        )
        .expect("insert mm");
        conn.execute(
            "INSERT INTO message_remote_ids (message_id, mailbox_id, uid) VALUES (?1, 1, ?2)",
            params![id, (id + 10) as u32],
        )
        .expect("insert remote id");
    }

    #[test]
    fn server_spam_header_verdict_moves_to_junk() {
        let (_d, store, blobs) = seed();
        let conn = store.conn();
        insert_message(
            conn,
            &blobs,
            1,
            "Hello",
            "Regular body",
            Some(b"From: a@b.test\r\nX-Spam-Flag: YES\r\nSubject: Hello\r\n\r\nRegular body\r\n"),
        );

        let notify = evaluate_on_arrival(conn, &blobs, 1, 1, NOW).expect("evaluate");
        assert!(notify.is_some());
        let mb: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("mailbox");
        assert_eq!(mb, 4);
    }

    #[test]
    fn bayes_training_mode_does_not_auto_move_below_200_corrections() {
        let (_d, store, blobs) = seed();
        let conn = store.conn();
        insert_message(
            conn,
            &blobs,
            1,
            "Cheap lottery winner",
            "claim prize casino",
            None,
        );
        insert_message(
            conn,
            &blobs,
            2,
            "Project sprint notes",
            "design review tomorrow",
            None,
        );
        insert_message(
            conn,
            &blobs,
            3,
            "Lottery winner urgent",
            "claim casino prize",
            None,
        );

        for _ in 0..20 {
            train(conn, &blobs, 1, true).expect("train spam");
            train(conn, &blobs, 2, false).expect("train ham");
        }

        let verdict = classify_bayes(conn, 3).expect("classify");
        assert!(
            matches!(
                verdict,
                JunkVerdict::LocalSpam {
                    training_mode: true,
                    ..
                }
            ),
            "training mode must not auto-move mail below 200 corrections: {verdict:?}"
        );

        let moved = evaluate_on_arrival(conn, &blobs, 3, 1, NOW).expect("eval");
        assert!(
            moved.is_none(),
            "training mode must not auto-move mail below 200 corrections"
        );
        let mb: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 3",
                [],
                |r| r.get(0),
            )
            .expect("still in inbox");
        assert_eq!(mb, 1);
    }

    #[test]
    fn bayes_auto_moves_after_200_corrections_on_spam_tokens() {
        let (_d, store, blobs) = seed();
        let conn = store.conn();
        insert_message(
            conn,
            &blobs,
            1,
            "Cheap lottery winner",
            "claim prize casino",
            None,
        );
        insert_message(
            conn,
            &blobs,
            2,
            "Project sprint notes",
            "design review tomorrow",
            None,
        );
        insert_message(
            conn,
            &blobs,
            3,
            "Lottery winner urgent",
            "claim casino prize",
            None,
        );

        for _ in 0..100 {
            train(conn, &blobs, 1, true).expect("train spam");
            train(conn, &blobs, 2, false).expect("train ham");
        }

        let verdict = classify_bayes(conn, 3).expect("classify");
        assert!(matches!(
            verdict,
            JunkVerdict::LocalSpam {
                training_mode: false,
                ..
            }
        ));

        let moved = evaluate_on_arrival(conn, &blobs, 3, 1, NOW).expect("eval");
        assert!(moved.is_some());
        let mb: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 3",
                [],
                |r| r.get(0),
            )
            .expect("moved to junk");
        assert_eq!(mb, 4);
    }
}
