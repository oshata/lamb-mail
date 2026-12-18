//! 04 §6's search, wired to the store — the caller `lm-search` did not have.
//!
//! # ⚠⚠ What a caller must tell the user, and what this cannot
//!
//! **Migration 0005 emptied `messages_fts`.** Every store that existed before
//! 2026-08-21 has its mail and no index, so a full-text query returns nothing
//! for old mail. [`Page::used_index`] carries that distinction outward, because
//! it is invisible in the result set — "no rows" looks the same whether the
//! query matched nothing or the index was empty. 06 §4 records the backfill as
//! a named prerequisite.
//!
//! # Why this returns `list::ListPage`
//!
//! 03 §9: *"Results replace the message list."* Returning the same rows the
//! list already renders means the UI needs no second row type and no second
//! renderer — and 03 §9's warning about a filtered list keeping each message's
//! original index applies to whatever the list shows, however it was selected.

use crate::list::{ListPage, ListRow};

/// A page of results, plus the one fact the rows cannot carry.
pub struct Page {
    pub page: ListPage,
    /// False when the query never touched `messages_fts` — see the module docs.
    pub used_index: bool,
}

/// The wire form — 02 §5's typed IPC.
///
/// ⚠ Flattened rather than nesting `ListPage`, so the UI can hand the result
/// straight to the same renderer 03 §9 says search results replace.
#[derive(serde::Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SearchPage {
    pub rows: Vec<ListRow>,
    pub total: i64,
    pub offset: i64,
    /// ⚠⚠ False means the answer came from `messages` alone. On a store older
    /// than 2026-08-21 a `true` here with zero rows may mean the index is
    /// empty rather than that nothing matched — see the module docs.
    pub used_index: bool,
}

impl From<Page> for SearchPage {
    fn from(p: Page) -> Self {
        SearchPage {
            rows: p.page.rows,
            total: p.page.total,
            offset: p.page.offset,
            used_index: p.used_index,
        }
    }
}

/// Run a query string against the store.
///
/// ⚠ `limit` is clamped exactly as `list::page` clamps it: the value arrives
/// from the webview, and an unbounded one would serialise an entire mailbox
/// into a single IPC message.
pub fn page(
    conn: &rusqlite::Connection,
    query: &str,
    limit: i64,
    offset: i64,
) -> Result<Page, rusqlite::Error> {
    let limit = limit.clamp(1, 500);
    let offset = offset.max(0);
    // ⚠ The wall clock is read HERE and passed down, so nothing under
    // `lm-search` keeps one — the rule `sync_once` follows and the reason
    // `date:today` is testable at all.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let compiled = lm_search::compile(&lm_search::parse(query), now);

    // ⚠⚠ IDS FIRST, THEN ROWS, AND THE ORDER IS CARRIED IN RUST. A single
    // statement would be fewer round trips, but the rank lives in the id query
    // — `WHERE id IN (…)` discards it, and BM25 order silently becoming rowid
    // order is the failure that reads as "the ranking does nothing".
    let params: Vec<&dyn rusqlite::ToSql> = compiled
        .params
        .iter()
        .map(|p| p as &dyn rusqlite::ToSql)
        .collect();
    let sql = format!("{} LIMIT {limit} OFFSET {offset}", compiled.sql);
    let ids: Vec<i64> = conn
        .prepare(&sql)?
        .query_map(params.as_slice(), |r| r.get(0))?
        .collect::<Result<_, _>>()?;

    let rows = load_rows(conn, &ids)?;
    Ok(Page {
        page: ListPage {
            // ⚠ `total` is the size of THIS page, not of the whole result set.
            // Counting every match needs a second full scan, and 03 §9 shows no
            // total. Named rather than approximated with a wrong number.
            total: rows.len() as i64,
            rows,
            offset,
            // ⚠ `None` is the honest value: 03 §5's slot describes the SENDER
            // collation, and these rows are ordered by BM25 rank or by date.
            // Naming a slot here would let a wrong-order bug be diagnosed
            // against a collation that was never consulted.
            sort_key_slot: None,
        },
        used_index: compiled.uses_index,
    })
}

/// Load list rows for ids, **preserving the order of `ids`**.
fn load_rows(conn: &rusqlite::Connection, ids: &[i64]) -> Result<Vec<ListRow>, rusqlite::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    // ⚠⚠ `sender_display` and `date_received` come from `messages`, NOT from
    // `message_mailboxes` as `list::page` takes them. A search spans mailboxes
    // and a message can be in several, so there is no single `mm` row to read —
    // picking one arbitrarily would make the same message render differently
    // depending on which mailbox happened to sort first.
    let sql = format!(
        "SELECT m.id, m.sender_name, m.sender_addr, m.subject, m.preview,
                m.date_received, m.flags, m.has_attachments, m.thread_id
           FROM messages m WHERE m.id IN ({placeholders})"
    );
    let params: Vec<&dyn rusqlite::ToSql> = ids.iter().map(|i| i as &dyn rusqlite::ToSql).collect();
    let mut found: std::collections::HashMap<i64, ListRow> = conn
        .prepare(&sql)?
        .query_map(params.as_slice(), |r| {
            let name: Option<String> = r.get(1)?;
            let addr: Option<String> = r.get(2)?;
            Ok((
                r.get::<_, i64>(0)?,
                ListRow {
                    id: r.get(0)?,
                    sender_display: name.clone().or_else(|| addr.clone()).unwrap_or_default(),
                    sender_name: name,
                    sender_addr: addr,
                    subject: r.get(3)?,
                    preview: r.get(4)?,
                    date_received: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    flags: r.get(6)?,
                    has_attachments: r.get::<_, i64>(7)? != 0,
                    thread_id: r.get(8)?,
                    // ⚠ Search results are never collapsed — a search that
                    // hid replies inside a thread would be a search that
                    // cannot be trusted, which `MessageList` says too. So
                    // nothing counted here, and the field says so.
                    thread_count: None,
                },
            ))
        })?
        .collect::<Result<_, _>>()?;
    // ⚠ Rebuilt in `ids` order — the rank order the compiled query produced.
    Ok(ids.iter().filter_map(|i| found.remove(i)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::tests_support::{add, store};

    /// ⚠⚠ **THE ORDER THE WHOLE RANKING DEPENDS ON.** `load_rows` fetches with
    /// `IN (…)`, which SQLite is free to return in any order — so if the result
    /// were not rebuilt in id order, BM25 rank would silently become rowid
    /// order and the ranking would appear to do nothing.
    #[test]
    fn rows_come_back_in_the_order_the_query_ranked_them() {
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "alex@example.test", "quarterly figures", 100);
        add(c, 1, "bea@example.test", "other", 200);
        add(c, 1, "carol@example.test", "third", 300);
        let ids: Vec<i64> = c
            .prepare("SELECT id FROM messages ORDER BY id DESC")
            .expect("prepare")
            .query_map([], |r| r.get(0))
            .expect("q")
            .map(|r| r.expect("row"))
            .collect();
        let rows = load_rows(c, &ids).expect("rows");
        assert_eq!(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            ids,
            "load_rows must preserve the ranked order it was given"
        );
    }

    /// ⚠⚠ **THE WHOLE POINT OF MIGRATION 0006, PROVED END TO END.** Before it,
    /// `lm-ingest` joined To and Cc into one indexed column, so this test could
    /// not have been written: `to:bob` and `cc:bob` returned the same message.
    ///
    /// ❗ This runs against a store built by `lm-store`'s REAL migrations and a
    /// row written by `lm-ingest`'s REAL insert. `lm-search`'s own tests assert
    /// on generated SQL against a hand-copied schema; only this one can tell a
    /// compiler that names `cc_addrs` from a database that has such a column.
    #[test]
    fn a_cc_is_not_found_by_to_and_a_to_is_not_found_by_cc() {
        let (_d, s) = store();
        let c = s.conn();
        let ing = lm_ingest::Ingestor::from_store(c).expect("ingestor");
        let ids = ing
            .ingest(
                c,
                &[lm_ingest::IngestMessage {
                    account_id: 1,
                    sender_addr: Some("alex@example.test".into()),
                    subject: Some("quarterly figures".into()),
                    to_addrs: Some(r#"[{"name":"Ada","addr":"ada@example.test"}]"#.into()),
                    cc_addrs: Some(r#"[{"name":"Bob","addr":"bob@example.test"}]"#.into()),
                    date_received: 100,
                    ..Default::default()
                }],
                0,
            )
            .expect("ingest");
        for id in ids {
            ing.add_to_mailbox(c, id, 1).expect("file");
        }

        let hits = |q: &str| page(c, q, 30, 0).expect("search").page.rows.len();
        assert_eq!(hits("to:ada"), 1, "Ada was in To");
        assert_eq!(hits("cc:bob"), 1, "Bob was in Cc");
        assert_eq!(hits("to:bob"), 0, "Bob was NOT in To — this is the defect");
        assert_eq!(hits("cc:ada"), 0, "Ada was NOT in Cc — this is the defect");
    }

    /// ⚠⚠ **THE INDEX MUST NOT HOLD THE JSON.** `messages.to_addrs` is a JSON
    /// array of `{name, addr}`, and the FTS row was given that string
    /// literally. `unicode61` tokenises the punctuation away and keeps the
    /// words, so EVERY message with any recipient matched `to:name` and
    /// `to:addr`, and a recipient with no display name published the token
    /// `null` — which 03 §272 makes a security fact about the message.
    #[test]
    fn the_json_keys_are_not_searchable_tokens() {
        let (_d, s) = store();
        let c = s.conn();
        let ing = lm_ingest::Ingestor::from_store(c).expect("ingestor");
        let ids = ing
            .ingest(
                c,
                &[lm_ingest::IngestMessage {
                    account_id: 1,
                    sender_addr: Some("alex@example.test".into()),
                    subject: Some("quarterly figures".into()),
                    // ⚠ No display name, so the old column indexed `null`.
                    to_addrs: Some(r#"[{"name":null,"addr":"ada@example.test"}]"#.into()),
                    date_received: 100,
                    ..Default::default()
                }],
                0,
            )
            .expect("ingest");
        for id in ids {
            ing.add_to_mailbox(c, id, 1).expect("file");
        }

        let hits = |q: &str| page(c, q, 30, 0).expect("search").page.rows.len();
        assert_eq!(hits("to:ada"), 1, "the address itself must still be found");
        assert_eq!(hits("to:name"), 0, "`name` is a JSON key, not a recipient");
        assert_eq!(hits("to:addr"), 0, "`addr` is a JSON key, not a recipient");
        assert_eq!(hits("to:null"), 0, "an absent display name is not a token");
    }

    /// ⚠ A structured-only query works on every store. This is the case that
    /// still returns mail when the index is empty.
    #[test]
    fn a_structured_query_finds_mail_without_the_index() {
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "alex@example.test", "quarterly figures", 100);
        let p = page(c, "is:unread", 30, 0).expect("search");
        assert!(!p.used_index, "is:unread must not touch messages_fts");
        assert_eq!(p.page.rows.len(), 1, "the unread message must be found");
    }

    /// ⚠⚠ `used_index` is the flag a UI needs to tell "matched nothing" from
    /// "the index is empty on this store". Both are zero rows.
    #[test]
    fn a_text_query_reports_that_it_used_the_index() {
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "alex@example.test", "quarterly figures", 100);
        let p = page(c, "quarterly", 30, 0).expect("search");
        assert!(p.used_index, "a text query must go through the index");
    }

    /// ⚠ An empty query must not reach `MATCH`, which refuses an empty pattern.
    /// It selects everything instead.
    #[test]
    fn an_empty_query_returns_mail_rather_than_an_error() {
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "alex@example.test", "quarterly figures", 100);
        let p = page(c, "", 30, 0).expect("an empty query must not be an error");
        assert!(!p.used_index);
        assert_eq!(p.page.rows.len(), 1);
    }

    #[test]
    fn the_limit_is_clamped_like_the_lists() {
        let (_d, s) = store();
        let c = s.conn();
        for i in 0..3 {
            add(c, 1, "a@b.test", "s", 100 + i);
        }
        let p = page(c, "", 1, 0).expect("search");
        assert_eq!(p.page.rows.len(), 1, "limit 1 must return one row");
    }
}
