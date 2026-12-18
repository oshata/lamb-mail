//! Local draft persistence — FR-3.5.

use rusqlite::{params, Connection, OptionalExtension};

use crate::StoreError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftRecord {
    pub id: i64,
    pub account_id: i64,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub bcc_addrs: String,
    pub subject: String,
    pub body_plain: String,
    pub body_html: Option<String>,
    pub rich_text: bool,
    pub in_reply_to: Option<String>,
    pub references_hdr: String,
    pub remote_synced_at: Option<i64>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOrUpdateDraft {
    pub id: Option<i64>,
    pub account_id: i64,
    pub to_addrs: String,
    pub cc_addrs: String,
    pub bcc_addrs: String,
    pub subject: String,
    pub body_plain: String,
    pub body_html: Option<String>,
    pub rich_text: bool,
    pub in_reply_to: Option<String>,
    pub references_hdr: String,
}

fn read_draft(r: &rusqlite::Row<'_>) -> rusqlite::Result<DraftRecord> {
    Ok(DraftRecord {
        id: r.get(0)?,
        account_id: r.get(1)?,
        to_addrs: r.get(2)?,
        cc_addrs: r.get(3)?,
        bcc_addrs: r.get(4)?,
        subject: r.get(5)?,
        body_plain: r.get(6)?,
        body_html: r.get(7)?,
        rich_text: r.get::<_, i64>(8)? != 0,
        in_reply_to: r.get(9)?,
        references_hdr: r.get(10)?,
        remote_synced_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

/// Insert a new draft or update an existing one by id, returning the row id.
pub fn upsert(conn: &Connection, d: &NewOrUpdateDraft, now: i64) -> Result<i64, StoreError> {
    let rich_flag = i64::from(d.rich_text);
    if let Some(id) = d.id {
        let changed = conn.execute(
            "UPDATE drafts
                SET account_id = ?2,
                    to_addrs = ?3,
                    cc_addrs = ?4,
                    bcc_addrs = ?5,
                    subject = ?6,
                    body_plain = ?7,
                    body_html = ?8,
                    rich_text = ?9,
                    in_reply_to = ?10,
                    references_hdr = ?11,
                    updated_at = ?12
              WHERE id = ?1",
            params![
                id,
                d.account_id,
                d.to_addrs,
                d.cc_addrs,
                d.bcc_addrs,
                d.subject,
                d.body_plain,
                d.body_html,
                rich_flag,
                d.in_reply_to,
                d.references_hdr,
                now,
            ],
        )?;
        if changed == 1 {
            return Ok(id);
        }
    }

    conn.execute(
        "INSERT INTO drafts
           (account_id, to_addrs, cc_addrs, bcc_addrs, subject, body_plain,
            body_html, rich_text, in_reply_to, references_hdr, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            d.account_id,
            d.to_addrs,
            d.cc_addrs,
            d.bcc_addrs,
            d.subject,
            d.body_plain,
            d.body_html,
            rich_flag,
            d.in_reply_to,
            d.references_hdr,
            now,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<DraftRecord>, StoreError> {
    Ok(conn
        .query_row(
            "SELECT id, account_id, to_addrs, cc_addrs, bcc_addrs, subject,
                    body_plain, body_html, rich_text, in_reply_to,
                    references_hdr, remote_synced_at, updated_at
               FROM drafts
              WHERE id = ?1",
            params![id],
            read_draft,
        )
        .optional()?)
}

pub fn list(conn: &Connection, limit: i64) -> Result<Vec<DraftRecord>, StoreError> {
    let clamped = limit.clamp(1, 50);
    let mut stmt = conn.prepare(
        "SELECT id, account_id, to_addrs, cc_addrs, bcc_addrs, subject,
                body_plain, body_html, rich_text, in_reply_to,
                references_hdr, remote_synced_at, updated_at
           FROM drafts
          ORDER BY updated_at DESC, id DESC
          LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![clamped], read_draft)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn mark_remote_synced(conn: &Connection, id: i64, now: i64) -> Result<(), StoreError> {
    conn.execute(
        "UPDATE drafts SET remote_synced_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

pub fn delete(conn: &Connection, id: i64) -> Result<bool, StoreError> {
    let n = conn.execute("DELETE FROM drafts WHERE id = ?1", params![id])?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use tempfile::TempDir;

    const NOW: i64 = 1_788_000_000;

    fn seed_account(conn: &Connection, id: i64) {
        conn.execute(
            "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                secret_handle, sync_policy, state, created_at, updated_at)
             VALUES (?1, ?2, 'Test', 'test@e.test', 'imap', '{}', 'h', '{}', '{}', 0, 0)",
            params![id, format!("uuid-{id}")],
        )
        .expect("seed account");
    }

    fn draft_input(id: Option<i64>, account_id: i64, subject: &str) -> NewOrUpdateDraft {
        NewOrUpdateDraft {
            id,
            account_id,
            to_addrs: r#"["to@e.test"]"#.into(),
            cc_addrs: "[]".into(),
            bcc_addrs: "[]".into(),
            subject: subject.into(),
            body_plain: "Hello".into(),
            body_html: Some("<p>Hello</p>".into()),
            rich_text: true,
            in_reply_to: None,
            references_hdr: "[]".into(),
        }
    }

    #[test]
    fn upsert_creates_then_updates_draft_and_delete_removes_it() {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        let conn = store.conn();
        seed_account(conn, 1);

        let id = upsert(conn, &draft_input(None, 1, "First"), NOW).expect("insert");
        let got = get(conn, id).expect("get").expect("present");
        assert_eq!(got.subject, "First");
        assert_eq!(got.updated_at, NOW);
        assert!(got.remote_synced_at.is_none());

        let updated_id =
            upsert(conn, &draft_input(Some(id), 1, "Second"), NOW + 5).expect("update");
        assert_eq!(updated_id, id);
        let got2 = get(conn, id).expect("get").expect("present");
        assert_eq!(got2.subject, "Second");
        assert_eq!(got2.updated_at, NOW + 5);

        mark_remote_synced(conn, id, NOW + 30).expect("mark synced");
        assert_eq!(
            get(conn, id)
                .expect("get")
                .expect("present")
                .remote_synced_at,
            Some(NOW + 30)
        );

        assert!(delete(conn, id).expect("delete"));
        assert!(!delete(conn, id).expect("second delete"));
        assert!(get(conn, id).expect("get").is_none());
    }

    #[test]
    fn list_orders_newest_first_and_cascades_on_account_delete() {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        let conn = store.conn();
        seed_account(conn, 1);
        seed_account(conn, 2);

        let older = upsert(conn, &draft_input(None, 1, "Older"), NOW).expect("insert older");
        let newer = upsert(conn, &draft_input(None, 2, "Newer"), NOW + 10).expect("insert newer");

        let rows = list(conn, 20).expect("list");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, newer);
        assert_eq!(rows[1].id, older);

        conn.execute("DELETE FROM accounts WHERE id = 2", [])
            .expect("delete account 2");
        let after = list(conn, 20).expect("list");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, older);
    }
}
