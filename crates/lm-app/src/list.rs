//! The message list, read from the real store — [06 §3](../../../docs/06-data-model.md)
//! and [03 §5](../../../docs/03-ui-spec.md#5-message-list).
//!
//! ⚠ **This is the reader pool's first real caller**, and that is the point.
//! `lm-store` grew a pool, cancellation and a bounded queue in session 4, and
//! HANDOFF has recorded ever since that nothing calls it — *"decided, not
//! deferred"*, because a synthetic `SELECT 1` would only have protected a
//! synthetic call site. This is the call site.
//!
//! ⚠⚠ And it is the hazard that decision named. HANDOFF:
//!
//! > *"The one perturbation that WOULD go red on the matrix and green under
//! > `cargo test` is in the wiring, not the pool: `read_blocking` instead of
//! > `read` at the call site panics inside a runtime."*
//!
//! A `#[tauri::command]` runs on tokio. `read_blocking` here would panic, and
//! it would panic **in the packaged app on a user's machine** rather than in a
//! test — which is precisely why the store's own tests assert that panic
//! happens rather than papering over it.
//!
//! # Two orderings, and the column is chosen at runtime
//!
//! 06 §3 gives `message_mailboxes` two sort-key slots, `_a` and `_b`, with
//! `collation_state.active_key` naming the live one. A recompute fills the
//! inactive slot and publishes with a one-row flip.
//!
//! ⚠ So the ORDER BY column is a runtime choice, not a constant — and HANDOFF
//! flagged exactly this as *"the sort of thing that gets forgotten in one code
//! path"*. There is one function that builds the clause, and it is the only
//! place either slot name appears.

use serde::Serialize;

/// How 03 §5 lets the list be ordered.
#[derive(serde::Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub enum Sort {
    /// Newest first — the default, and what `idx_mm_mailbox_date` serves.
    DateReceived,
    /// By display name under the user's collation.
    Sender,
}

/// One row of the list.
///
/// ⚠ Deliberately NOT the whole message. 03 §5 virtualises to ~30 visible rows
/// over a 200k mailbox; sending bodies would move megabytes per scroll for
/// content nothing is displaying.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ListRow {
    pub id: i64,
    /// 06 §3 sub-decision 1: name, or address when there was no name.
    pub sender_display: String,
    /// ⚠ Kept separate and nullable because 03 §272 makes *"was there a display
    /// name at all?"* a security fact. Collapsing the two at read time would
    /// destroy the same distinction ingest was careful to preserve.
    pub sender_name: Option<String>,
    pub sender_addr: Option<String>,
    pub subject: Option<String>,
    pub preview: Option<String>,
    /// Epoch seconds. **The server's clock** — 04 §2.3.
    pub date_received: i64,
    pub flags: i64,
    pub has_attachments: bool,
    pub thread_id: Option<i64>,
    /// How many messages this row stands for **in the mailbox being viewed** —
    /// 03 §5's count chevron. `None` on the flat path.
    ///
    /// ⚠⚠ `Option`, not `1`, and the distinction is the same one `rowToMessage`
    /// makes about `parent`: a `1` on every flat row would claim we had counted
    /// a thread and found one message, when what is true is that nothing
    /// counted. The UI draws a chevron only where there is a number.
    ///
    /// ⚠ Counted WITHIN THE MAILBOX, not across the store. A thread row in
    /// INBOX saying `12` when only 3 of them are in INBOX describes a set the
    /// user cannot open — `threads.message_count` is the store-wide figure and
    /// is deliberately NOT what this is.
    pub thread_count: Option<i64>,
}

/// A page of rows, and enough context for the UI to size a scrollbar.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ListPage {
    pub rows: Vec<ListRow>,
    /// Rows in the mailbox, for 03 §5's proportional scrollbar.
    ///
    /// ⚠ 03 §5's fixed row heights mean the scrollbar is proportional, which
    /// is why keyset pagination cannot serve this UI and `LIMIT`/`OFFSET` is
    /// the shape — measured at 1.7–3.2 ms for a deep page in
    /// `offset-mailbox-2026-08-13.md`.
    pub total: i64,
    pub offset: i64,
    /// Which slot the sender ordering used, or `None` when ordering by date or
    /// when no collation has been published. Surfaced so a wrong-order bug can
    /// be diagnosed from the UI rather than from the database.
    pub sort_key_slot: Option<String>,
}

/// One mailbox in the sidebar — 03 §4.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct MailboxRow {
    pub id: i64,
    pub account_id: i64,
    pub account_name: String,
    /// Leaf name, decoded.
    pub name: String,
    /// Full server path, which is what makes a nested mailbox identifiable.
    pub path: String,
    /// 04 §2.2's special-use role: `inbox`, `sent`, `drafts`, `trash`, `junk`,
    /// `archive`, `all`. `None` for an ordinary folder.
    ///
    /// ⚠ Carried rather than re-derived. 04 §2.2 puts the SERVER's `SPECIAL-USE`
    /// attribute first in the precedence order and the user's own assignment
    /// above everything; re-guessing from the name here would silently outrank
    /// both.
    pub role: Option<String>,
    /// Messages in the mailbox.
    pub total: i64,
    /// ⚠ `(flags & 1) = 0` — 06 §3.2's `idx_msg_unread`, which is why `\Seen`
    /// has to be bit 0.
    pub unread: i64,
}

/// Every mailbox, with live counts.
///
/// ⚠ Counts are computed rather than read from `mailboxes.total_count` /
/// `unread_count`. Those columns exist and nothing maintains them yet; reading
/// them would show zeroes beside a mailbox full of mail, which is worse than a
/// slightly more expensive query. When something does maintain them this should
/// switch, and the reason to switch is cost, not correctness.
pub fn mailboxes(conn: &rusqlite::Connection) -> Result<Vec<MailboxRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT mb.id, mb.account_id,
                COALESCE(a.display_name, a.email, 'Account'),
                mb.name, mb.path, mb.role,
                (SELECT count(*) FROM message_mailboxes mm WHERE mm.mailbox_id = mb.id),
                (SELECT count(*) FROM message_mailboxes mm
                   JOIN messages m ON m.id = mm.message_id
                  WHERE mm.mailbox_id = mb.id AND (m.flags & 1) = 0)
           FROM mailboxes mb
           JOIN accounts a ON a.id = mb.account_id
          ORDER BY mb.account_id,
            CASE COALESCE(NULLIF(mb.role, ''),
              CASE LOWER(mb.name)
                WHEN 'inbox' THEN 'inbox'
                WHEN 'drafts' THEN 'drafts'
                WHEN 'sent' THEN 'sent'
                WHEN 'sent messages' THEN 'sent'
                WHEN 'archive' THEN 'archive'
                WHEN 'junk' THEN 'junk'
                WHEN 'spam' THEN 'junk'
                WHEN 'trash' THEN 'trash'
                WHEN 'deleted messages' THEN 'trash'
                ELSE ''
              END)
              WHEN 'inbox' THEN 0
              WHEN 'drafts' THEN 1
              WHEN 'sent' THEN 2
              WHEN 'archive' THEN 3
              WHEN 'junk' THEN 4
              WHEN 'trash' THEN 5
              ELSE 6
            END,
            mb.sort_order,
            LOWER(mb.name),
            mb.path",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(MailboxRow {
                id: r.get(0)?,
                account_id: r.get(1)?,
                account_name: r.get(2)?,
                name: r.get(3)?,
                path: r.get(4)?,
                role: r.get(5)?,
                total: r.get(6)?,
                unread: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The `ORDER BY` clause, and the only place a slot name appears.
///
/// ⚠ `active_key` is read from `collation_state` on every query rather than
/// cached. A recompute publishes by flipping that one row, and a cached slot
/// name would keep ordering by the column the recompute is about to overwrite —
/// which does not error, it just sorts by a collation the user no longer has.
fn order_by(conn: &rusqlite::Connection, sort: Sort) -> (String, Option<String>) {
    if sort == Sort::DateReceived {
        // ⚠ DESC with the id as a tiebreak: two messages can share a second,
        // and an unstable order makes a virtualised list flicker rows as it
        // pages.
        return (
            "mm.date_received DESC, mm.message_id DESC".to_string(),
            None,
        );
    }

    let slot: Option<String> = conn
        .query_row(
            "SELECT active_key FROM collation_state WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .ok();

    match slot.as_deref() {
        Some("a") | Some("b") => {
            let s = slot.clone().unwrap_or_default();
            (
                format!(
                    "mm.sender_sort_key_{s} IS NULL, mm.sender_sort_key_{s}, \
                     mm.sender_display, mm.message_id"
                ),
                slot,
            )
        }
        // ⚠ No stamp means no keys, and ordering by a NULL column would put the
        // mailbox in an arbitrary order that LOOKS sorted. Fall back to the
        // date, and say so by returning no slot.
        _ => (
            "mm.date_received DESC, mm.message_id DESC".to_string(),
            None,
        ),
    }
}

/// One page across a unified favourite view: `"all_inboxes"`, `"flagged"`, or `"unread"`.
pub fn unified_page(
    conn: &rusqlite::Connection,
    kind: &str,
    sort: Sort,
    offset: i64,
    limit: i64,
) -> Result<ListPage, rusqlite::Error> {
    let limit = limit.clamp(1, 500);
    let offset = offset.max(0);
    let where_clause = match kind {
        "all_inboxes" => {
            "EXISTS (SELECT 1 FROM message_mailboxes mm JOIN mailboxes mb ON mb.id = mm.mailbox_id \
             WHERE mm.message_id = m.id AND (mb.role = 'inbox' OR LOWER(mb.name) = 'inbox'))"
        }
        "flagged" => "(m.flags & 4) != 0",
        "unread" => "(m.flags & 1) = 0",
        _ => "0 = 1",
    };
    let order = match sort {
        Sort::DateReceived => "m.date_received DESC, m.id DESC",
        Sort::Sender => "LOWER(COALESCE(m.sender_display, '')), m.date_received DESC, m.id DESC",
    };

    let count_sql = format!("SELECT count(*) FROM messages m WHERE {where_clause}");
    let total: i64 = conn.query_row(&count_sql, [], |r| r.get(0))?;

    let sql = format!(
        "SELECT m.id, m.sender_display, m.sender_name, m.sender_addr, m.subject,
                m.preview, m.date_received, m.flags, m.has_attachments, m.thread_id
           FROM messages m
          WHERE {where_clause}
          ORDER BY {order}
          LIMIT ?1 OFFSET ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params![limit, offset], |r| {
            Ok(ListRow {
                id: r.get(0)?,
                sender_display: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                sender_name: r.get(2)?,
                sender_addr: r.get(3)?,
                subject: r.get(4)?,
                preview: r.get(5)?,
                date_received: r.get::<_, Option<i64>>(6)?.unwrap_or(0),
                flags: r.get(7)?,
                has_attachments: r.get::<_, i64>(8)? != 0,
                thread_id: r.get(9)?,
                thread_count: None,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ListPage {
        rows,
        total,
        offset,
        sort_key_slot: None,
    })
}

/// One page of a mailbox.
pub fn page(
    conn: &rusqlite::Connection,
    mailbox_id: i64,
    sort: Sort,
    offset: i64,
    limit: i64,
) -> Result<ListPage, rusqlite::Error> {
    // ⚠ Clamped rather than trusted. `limit` arrives from the webview, and 03
    // §5 shows ~30 rows; an unbounded value would serialise a whole mailbox
    // into a JSON string in one IPC message.
    let limit = limit.clamp(1, 500);
    let offset = offset.max(0);

    let (clause, slot) = order_by(conn, sort);

    let total: i64 = conn.query_row(
        "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = ?1",
        [mailbox_id],
        |r| r.get(0),
    )?;

    let sql = format!(
        "SELECT m.id, mm.sender_display, m.sender_name, m.sender_addr, m.subject,
                m.preview, mm.date_received, m.flags, m.has_attachments, m.thread_id
           FROM message_mailboxes mm
           JOIN messages m ON m.id = mm.message_id
          WHERE mm.mailbox_id = ?1
          ORDER BY {clause}
          LIMIT ?2 OFFSET ?3"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params![mailbox_id, limit, offset], |r| {
            Ok(ListRow {
                id: r.get(0)?,
                sender_display: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                sender_name: r.get(2)?,
                sender_addr: r.get(3)?,
                subject: r.get(4)?,
                preview: r.get(5)?,
                date_received: r.get::<_, Option<i64>>(6)?.unwrap_or(0),
                flags: r.get(7)?,
                has_attachments: r.get::<_, i64>(8)? != 0,
                thread_id: r.get(9)?,
                // ⚠ Nothing counted on this path. See the field.
                thread_count: None,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ListPage {
        rows,
        total,
        offset,
        sort_key_slot: slot,
    })
}

/// One page of a mailbox, **collapsed to one row per thread** — 03 §5.
///
/// # ✅ NOW SERVED BY MIGRATION 0010'S INDEX
///
/// This read the collapse out of a window function until 2026-09-01 and cost
/// **344–359 ms a page** on a 200k store — the numbers below, kept because they
/// are why `mailbox_threads` exists. It is now a join against that table, which
/// is one row per (mailbox, thread) maintained by triggers.
///
/// **Measured 2026-09-01 on a 200,000-message store: 344–359 ms per 30-row
/// page**, against 0–4 ms for the flat page beside it, and FLAT ACROSS OFFSETS
/// because the cost is not the offset — the window function scans and sorts the
/// whole mailbox before anything can be limited, then discards all but 30 rows.
/// `EXPLAIN QUERY PLAN` shows two `USE TEMP B-TREE FOR ORDER BY`. The total is
/// 123 ms against 7 ms for the same reason.
///
/// ⚠⚠ **350 ms is twenty-one frames of NFR-2's 16.67 ms budget, per page fetch,
/// while the user is scrolling.** So this cannot drive the virtualised list, and
/// wiring it up would trade "the default view fetches one page" for "the default
/// view stutters", which is worse and harder to see.
///
/// **What it would take:** a materialised per-mailbox thread index (migration
/// 0010) maintained by TRIGGERS — `message_mailboxes` is written from
/// `lm-ingest`, `lm-sync`'s `reconcile`, `reset` and `mailbox`, and
/// `lm-store`'s `retention`, and a hand-maintained index that one of those five
/// forgets is corrupt in a way nothing would notice. ⚠ Triggers fire on every
/// ingest insert, so ingest linearity — which session 26 spent a whole session
/// establishing — has to be re-measured as part of that change, not assumed.
///
/// ⚠ It is kept rather than deleted because it is the EVIDENCE, and because the
/// estate spent three sessions believing this was "a query that exists to be
/// written". It is a query, it is written, and it is not enough.
/// ❗ `lm_blob::Blobs::sweep` sat proven and callerless for two sessions and
/// nothing noticed. This one is callerless ON PURPOSE, and the reason is on it.
///
/// Evidence: `docs/spike/threadpage-cost-2026-09-01-s31.log`,
/// `packaging/measure-thread-page.sh`.
///
/// # ⚠⚠ WHY THIS HAD TO EXIST BEFORE THE DEFAULT VIEW COULD VIRTUALISE
///
/// `page` above pages MESSAGES. The UI's *Group by Thread* — which is **on by
/// default** — showed a row per thread, so the row set the user saw was not the
/// row set the store could page, and the virtualiser was switched off for it.
/// That left the default view fetching one page of a 200,000-message mailbox.
///
/// ❗❗ AND THE CLIENT-SIDE GROUPING IT REPLACES WAS INERT ON REAL DATA.
/// `rowToMessage` deliberately omits `parent` — 06 §3.2 stores a flat
/// `thread_id` and the parent/child shape does not exist — so every stored row
/// had `parent === undefined`, the grouping branch skipped nothing and appended
/// nothing, and it rendered EXACTLY the flat list. The toggle was on by
/// default, disabled virtualisation, and changed nothing the user could see.
///
/// # ⚠ What a "thread" is here
///
/// `COALESCE(thread_id, -id)`. A message that was never threaded is its own
/// thread of one, rather than being dropped or bucketed with every other
/// `NULL`. Thread ids are positive (`INTEGER PRIMARY KEY`), so negating a
/// message id cannot collide with one.
///
/// # ⚠⚠ The representative row, and the ordering
///
/// One row per thread, and it is the **latest message of that thread inside
/// this mailbox** — not `threads.last_date`, which is the thread's newest
/// message ANYWHERE. Ordering INBOX by a date belonging to a message in Archive
/// would sort the list by something the user cannot see. That is also why
/// `threads` is not joined at all here: it has no mailbox column, so every
/// figure on it is store-wide.
///
/// ⚠ The derived table is aliased `mm` and its columns are named to match
/// `message_mailboxes`, so [`order_by`]'s clause is reused VERBATIM. A second
/// ordering expression for the grouped path is two copies that drift, and the
/// collation slot is exactly the thing that must not be got subtly different.
pub fn thread_page(
    conn: &rusqlite::Connection,
    mailbox_id: i64,
    sort: Sort,
    offset: i64,
    limit: i64,
) -> Result<ListPage, rusqlite::Error> {
    let limit = limit.clamp(1, 500);
    let offset = offset.max(0);

    let (clause, slot) = order_by(conn, sort);

    // ⚠ A row count over an index, not a GROUP BY over the mailbox. This is the
    // scrollbar's total and the virtualiser's row count.
    let total: i64 = conn.query_row(
        "SELECT count(*) FROM mailbox_threads WHERE mailbox_id = ?1",
        [mailbox_id],
        |r| r.get(0),
    )?;

    // ⚠⚠ The derived table is aliased `mm` and its columns named to match
    // `message_mailboxes`, so [`order_by`]'s clause is reused VERBATIM. A second
    // ordering expression for the grouped path is two copies that drift, and the
    // collation slot is exactly the thing that must not be got subtly different.
    //
    // ⚠ `last_date`/`last_message` are surfaced as `date_received`/`message_id`
    // for that reason and no other.
    let sql = format!(
        "SELECT mm.id, mm.sender_display, mm.sender_name, mm.sender_addr, mm.subject,
                mm.preview, mm.date_received, mm.flags, mm.has_attachments,
                mm.thread_id, mm.n
           FROM (
             SELECT m.id                AS id,
                    -- ⚠⚠ FROM `t`, NOT FROM `m`, AND THE PLAN CHANGES ON IT.
                    -- `m.id = t.last_message`, so the value is identical — but
                    -- `order_by`'s tiebreak sorts on this column, and taking it
                    -- from the joined `messages` row hides from SQLite that it
                    -- is the second column of `idx_mbt_page`. Measured: `m.id`
                    -- gives `USE TEMP B-TREE FOR RIGHT PART OF ORDER BY` and a
                    -- 28-49 ms page; `t.last_message` lets the index serve the
                    -- whole ORDER BY.
                    t.last_message      AS message_id,
                    mmx.sender_display  AS sender_display,
                    m.sender_name       AS sender_name,
                    m.sender_addr       AS sender_addr,
                    m.subject           AS subject,
                    m.preview           AS preview,
                    t.last_date         AS date_received,
                    m.flags             AS flags,
                    m.has_attachments   AS has_attachments,
                    m.thread_id         AS thread_id,
                    mmx.sender_sort_key_a AS sender_sort_key_a,
                    mmx.sender_sort_key_b AS sender_sort_key_b,
                    t.message_count     AS n
               FROM mailbox_threads t
               JOIN messages m ON m.id = t.last_message
               JOIN message_mailboxes mmx
                 ON mmx.message_id = t.last_message AND mmx.mailbox_id = t.mailbox_id
              WHERE t.mailbox_id = ?1
           ) AS mm
          ORDER BY {clause}
          LIMIT ?2 OFFSET ?3"
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params![mailbox_id, limit, offset], |r| {
            Ok(ListRow {
                id: r.get(0)?,
                sender_display: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                sender_name: r.get(2)?,
                sender_addr: r.get(3)?,
                subject: r.get(4)?,
                preview: r.get(5)?,
                date_received: r.get::<_, Option<i64>>(6)?.unwrap_or(0),
                flags: r.get(7)?,
                has_attachments: r.get::<_, i64>(8)? != 0,
                thread_id: r.get(9)?,
                thread_count: Some(r.get(10)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ListPage {
        rows,
        total,
        offset,
        sort_key_slot: slot,
    })
}

#[cfg(test)]
pub(crate) mod tests_support {
    use lm_store::Store;
    use rusqlite::Connection;
    use tempfile::TempDir;

    /// A real store, with the real migrations and two mailboxes.
    ///
    /// ⚠ Shared by both test modules deliberately: two copies of the fixture
    /// would be two schemas drifting apart, which is the same reason the tests
    /// run against the real migrations rather than a hand-rolled one.
    pub fn store() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let s = Store::open(dir.path().join("store.db")).unwrap();
        s.conn()
            .execute(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1, 'u-1', 'Test', 'me@example.com', 'imap', '{}', 'h', '{}', '{}', 0, 0)",
                [],
            )
            .unwrap();
        for (id, name) in [(1i64, "INBOX"), (2, "Archive")] {
            s.conn()
                .execute(
                    "INSERT INTO mailboxes (id, account_id, name, path, role, delimiter)
                     VALUES (?1, 1, ?2, ?2, 'inbox', '/')",
                    rusqlite::params![id, name],
                )
                .unwrap();
        }
        (dir, s)
    }

    /// Insert straight through `lm-ingest`, so the rows under test are the rows
    /// the real path produces — including the sort keys, which are the whole
    /// point of the sender ordering.
    pub fn add(conn: &Connection, mailbox: i64, sender: &str, subject: &str, received: i64) {
        let ing = lm_ingest::Ingestor::from_store(conn).unwrap();
        let msg = lm_ingest::IngestMessage {
            account_id: 1,
            sender_name: Some(sender.to_string()),
            sender_addr: Some(format!("{}@example.com", sender.to_lowercase())),
            subject: Some(subject.to_string()),
            date_received: received,
            ..Default::default()
        };
        let ids = ing.ingest(conn, &[msg], 0).unwrap();
        for id in ids {
            ing.add_to_mailbox(conn, id, mailbox).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;

    #[test]
    fn the_default_ordering_is_newest_first() {
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "Alex", "one", 100);
        add(c, 1, "Bea", "two", 300);
        add(c, 1, "Carol", "three", 200);

        let p = page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(p.total, 3);
        assert_eq!(
            p.rows.iter().map(|r| r.date_received).collect::<Vec<_>>(),
            vec![300, 200, 100],
            "03 §5's default is newest first"
        );
        assert_eq!(p.sort_key_slot, None, "date ordering uses no slot");
    }

    #[test]
    fn a_page_only_contains_the_mailbox_it_asked_for() {
        // ⚠ The check that `message_mailboxes` is being filtered rather than
        // joined loosely. Getting this wrong shows every account's mail in
        // every mailbox, which looks like a sync bug.
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "Alex", "inbox one", 100);
        add(c, 2, "Bea", "archive one", 200);

        let inbox = page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(inbox.total, 1);
        assert_eq!(inbox.rows[0].subject.as_deref(), Some("inbox one"));

        let archive = page(c, 2, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(archive.total, 1);
        assert_eq!(archive.rows[0].subject.as_deref(), Some("archive one"));
    }

    #[test]
    fn paging_walks_the_mailbox_without_repeating_or_skipping() {
        let (_d, s) = store();
        let c = s.conn();
        for i in 0..10 {
            add(c, 1, "Alex", &format!("m{i}"), i);
        }
        let mut seen = Vec::new();
        for off in (0..10).step_by(3) {
            let p = page(c, 1, Sort::DateReceived, off, 3).unwrap();
            assert_eq!(p.total, 10, "total is the mailbox, not the page");
            assert_eq!(p.offset, off);
            seen.extend(p.rows.iter().map(|r| r.id));
        }
        let mut uniq = seen.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(seen.len(), 10, "every row appeared once");
        assert_eq!(uniq.len(), 10, "and no row appeared twice");
    }

    #[test]
    fn the_limit_is_clamped_rather_than_trusted() {
        // ⚠ `limit` arrives from the webview. An unbounded value serialises a
        // whole mailbox into one IPC message.
        let (_d, s) = store();
        let c = s.conn();
        for i in 0..20 {
            add(c, 1, "Alex", &format!("m{i}"), i);
        }
        assert_eq!(
            page(c, 1, Sort::DateReceived, 0, 1_000_000)
                .unwrap()
                .rows
                .len(),
            20
        );
        assert_eq!(page(c, 1, Sort::DateReceived, 0, 0).unwrap().rows.len(), 1);
        assert_eq!(page(c, 1, Sort::DateReceived, 0, -5).unwrap().rows.len(), 1);
        // A negative offset is the start, not an error.
        assert_eq!(page(c, 1, Sort::DateReceived, -10, 5).unwrap().offset, 0);
    }

    #[test]
    fn sender_ordering_uses_the_published_slot() {
        let (_d, s) = store();
        let c = s.conn();
        // ⚠ The stamp must exist BEFORE ingest, or the keys are NULL — 06 §3's
        // named residual, and the reason `sort_key_slot` is reported at all.
        let icu = lm_collate::icu_version();
        lm_ingest::Ingestor::publish_first_stamp(c, "en-US", &icu, 2, 0).unwrap();
        add(c, 1, "Carol", "c", 300);
        add(c, 1, "alex", "a", 200);
        add(c, 1, "Bea", "b", 100);

        let p = page(c, 1, Sort::Sender, 0, 50).unwrap();
        assert_eq!(
            p.sort_key_slot.as_deref(),
            Some("a"),
            "first stamp publishes slot a"
        );
        assert_eq!(
            p.rows
                .iter()
                .map(|r| r.sender_display.clone())
                .collect::<Vec<_>>(),
            vec!["alex", "Bea", "Carol"],
            "ICU order, which is case-insensitive at the primary level — NOT \
             the byte order that would put `Carol` before `alex`"
        );
    }

    #[test]
    fn sender_ordering_follows_the_slot_across_a_recompute() {
        // ⚠⚠ The runtime column choice. A recompute fills the inactive slot and
        // flips `collation_state.active_key`; a query that cached the slot name
        // would keep ordering by the column the recompute just abandoned. That
        // does not error — it silently sorts by the old collation.
        let (_d, s) = store();
        let c = s.conn();
        let icu = lm_collate::icu_version();
        lm_ingest::Ingestor::publish_first_stamp(c, "en-US", &icu, 2, 0).unwrap();
        add(c, 1, "Carol", "c", 300);
        add(c, 1, "alex", "a", 200);

        let before = page(c, 1, Sort::Sender, 0, 50).unwrap();
        assert_eq!(before.sort_key_slot.as_deref(), Some("a"));

        lm_ingest::Ingestor::recompute(c, "en-US", &icu, 2, 1).unwrap();

        let after = page(c, 1, Sort::Sender, 0, 50).unwrap();
        assert_eq!(
            after.sort_key_slot.as_deref(),
            Some("b"),
            "the query must follow the flip, not remember the old slot"
        );
        assert_eq!(
            after
                .rows
                .iter()
                .map(|r| r.sender_display.clone())
                .collect::<Vec<_>>(),
            before
                .rows
                .iter()
                .map(|r| r.sender_display.clone())
                .collect::<Vec<_>>(),
            "the same locale recomputed gives the same order"
        );
    }

    #[test]
    fn sender_ordering_with_no_stamp_falls_back_and_says_so() {
        // 06 §3's residual: ingest with no stamp writes NULL keys. Ordering by
        // a NULL column would produce an arbitrary order that LOOKS sorted,
        // which is the worst available outcome.
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "Carol", "c", 100);
        add(c, 1, "alex", "a", 300);

        let p = page(c, 1, Sort::Sender, 0, 50).unwrap();
        assert_eq!(p.sort_key_slot, None, "no slot means the fallback fired");
        assert_eq!(
            p.rows.iter().map(|r| r.date_received).collect::<Vec<_>>(),
            vec![300, 100],
            "and the fallback is the date, which is a real order"
        );
    }

    #[test]
    fn a_sender_with_no_display_name_still_has_something_to_show() {
        // 06 §3 sub-decision 1: `sender_display` is the name, or the address
        // when there is no name — and `sender_name` stays NULL, because 03 §272
        // makes "was there a display name at all?" a security fact.
        let (_d, s) = store();
        let c = s.conn();
        let ing = lm_ingest::Ingestor::from_store(c).unwrap();
        let ids = ing
            .ingest(
                c,
                &[lm_ingest::IngestMessage {
                    account_id: 1,
                    sender_name: None,
                    sender_addr: Some("ops@example.com".into()),
                    subject: Some("nightly".into()),
                    date_received: 10,
                    ..Default::default()
                }],
                0,
            )
            .unwrap();
        for id in ids {
            ing.add_to_mailbox(c, id, 1).unwrap();
        }

        let p = page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(p.rows[0].sender_display, "ops@example.com");
        assert_eq!(p.rows[0].sender_name, None, "the absence is preserved");
        assert_eq!(p.rows[0].sender_addr.as_deref(), Some("ops@example.com"));
    }

    #[test]
    fn an_empty_mailbox_is_an_empty_page_not_an_error() {
        // 03 §5: an empty mailbox and a search that matched nothing are
        // different situations, so this has to be representable.
        let (_d, s) = store();
        let p = page(s.conn(), 1, Sort::DateReceived, 0, 50).unwrap();
        assert!(p.rows.is_empty());
        assert_eq!(p.total, 0);
    }
}

#[cfg(test)]
mod mailbox_tests {
    use super::*;
    use crate::list::tests_support::*;

    #[test]
    fn mailboxes_come_back_with_live_counts() {
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "Alex", "one", 100);
        add(c, 1, "Bea", "two", 200);
        add(c, 2, "Carol", "three", 300);

        let boxes = mailboxes(c).expect("mailboxes");
        assert_eq!(boxes.len(), 2, "the fixture has INBOX and Archive");

        let inbox = boxes.iter().find(|m| m.name == "INBOX").expect("no INBOX");
        assert_eq!(inbox.total, 2);
        // ⚠ Nothing set \Seen, so everything is unread — and `unread` counts
        // `(flags & 1) = 0`, which is why \Seen has to be bit 0.
        assert_eq!(inbox.unread, 2);
        assert_eq!(inbox.role.as_deref(), Some("inbox"));
        assert_eq!(inbox.account_name, "Test");

        let archive = boxes
            .iter()
            .find(|m| m.name == "Archive")
            .expect("no Archive");
        assert_eq!(archive.total, 1);
    }

    #[test]
    fn a_seen_message_stops_counting_as_unread() {
        let (_d, s) = store();
        let c = s.conn();
        add(c, 1, "Alex", "one", 100);
        add(c, 1, "Bea", "two", 200);
        c.execute("UPDATE messages SET flags = flags | 1 WHERE id = 1", [])
            .unwrap();

        let boxes = mailboxes(c).unwrap();
        let inbox = boxes.iter().find(|m| m.name == "INBOX").unwrap();
        assert_eq!(inbox.total, 2, "still two messages");
        assert_eq!(inbox.unread, 1, "one of them is read now");
    }

    #[test]
    fn an_empty_mailbox_is_listed_with_zero_rather_than_omitted() {
        // ⚠ A JOIN that dropped empty mailboxes would hide every folder the
        // user has not received mail in — including, on a new account, all of
        // them.
        let (_d, s) = store();
        let boxes = mailboxes(s.conn()).unwrap();
        assert_eq!(boxes.len(), 2);
        assert!(boxes.iter().all(|m| m.total == 0 && m.unread == 0));
    }

    // --- 03 §5's thread-collapsed page -------------------------------------

    /// Put the named messages in one thread. Done with SQL rather than through
    /// the threader on purpose: what is under test is the PAGE QUERY, and
    /// driving it through `References` parsing would make a threading
    /// regression look like a paging bug.
    fn thread_together(conn: &rusqlite::Connection, thread_id: i64, ids: &[i64]) {
        conn.execute(
            "INSERT INTO threads (id, message_count, last_date) VALUES (?1, ?2, 0)",
            rusqlite::params![thread_id, ids.len() as i64],
        )
        .unwrap();
        for id in ids {
            conn.execute(
                "UPDATE messages SET thread_id = ?1 WHERE id = ?2",
                rusqlite::params![thread_id, id],
            )
            .unwrap();
        }
    }

    #[test]
    fn a_thread_collapses_to_one_row_that_says_how_many() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        tests_support::add(c, 1, "Ann", "first", 100);
        tests_support::add(c, 1, "Bob", "reply", 200);
        tests_support::add(c, 1, "Cid", "later reply", 300);
        thread_together(c, 7, &[1, 2, 3]);

        let p = thread_page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(p.rows.len(), 1, "the thread did not collapse");
        assert_eq!(p.total, 1, "the total counted messages, not threads");
        assert_eq!(p.rows[0].thread_count, Some(3));
        // ⚠ The LATEST is the representative — 03 §5.
        assert_eq!(p.rows[0].date_received, 300);
    }

    /// ⚠ A message the threader never joined to anything is a thread of ONE,
    /// not a row that disappears and not one bucketed with every other NULL.
    #[test]
    fn an_unthreaded_message_is_its_own_thread_of_one() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        tests_support::add(c, 1, "Ann", "alone", 100);
        tests_support::add(c, 1, "Bob", "also alone", 200);

        let p = thread_page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(p.rows.len(), 2);
        assert_eq!(p.total, 2);
        for r in &p.rows {
            assert_eq!(r.thread_count, Some(1), "a lone message reported a thread");
        }
    }

    /// ❗❗ THE LOAD-BEARING ONE. `threads.last_date` is the thread's newest
    /// message ANYWHERE, and using it would order INBOX by a date belonging to a
    /// message in Archive — a sort key the user cannot see. The representative
    /// and the ordering must both come from THIS mailbox.
    #[test]
    fn the_representative_is_the_latest_in_this_mailbox_not_the_thread() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        tests_support::add(c, 1, "Ann", "in inbox, older", 100);
        tests_support::add(c, 2, "Bob", "in archive, NEWEST", 900);
        thread_together(c, 7, &[1, 2]);
        // The thread's newest message is id 2 at t=900, and it is in Archive.
        c.execute("UPDATE threads SET last_date = 900 WHERE id = 7", [])
            .unwrap();

        let p = thread_page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(p.rows.len(), 1);
        assert_eq!(
            p.rows[0].id, 1,
            "a message from another mailbox represented this row"
        );
        assert_eq!(
            p.rows[0].date_received, 100,
            "the row is dated by a message the user cannot see here"
        );
    }

    /// ⚠ And the COUNT is scoped the same way, for the same reason: a chevron
    /// saying 2 that opens to show 1 is a promise the view cannot keep.
    #[test]
    fn the_count_is_scoped_to_the_mailbox_being_viewed() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        tests_support::add(c, 1, "Ann", "inbox one", 100);
        tests_support::add(c, 1, "Bob", "inbox two", 200);
        tests_support::add(c, 2, "Cid", "archive", 300);
        thread_together(c, 7, &[1, 2, 3]);

        let inbox = thread_page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(
            inbox.rows[0].thread_count,
            Some(2),
            "counted outside the mailbox"
        );
        let archive = thread_page(c, 2, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(archive.rows[0].thread_count, Some(1));
    }

    #[test]
    fn the_total_counts_threads_and_the_scrollbar_can_trust_it() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        for i in 0..10 {
            tests_support::add(c, 1, "Ann", "m", 100 + i);
        }
        // Two threads of three, four messages left alone -> 6 rows.
        thread_together(c, 1, &[1, 2, 3]);
        thread_together(c, 2, &[4, 5, 6]);

        let p = thread_page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(p.total, 6);
        assert_eq!(p.rows.len() as i64, p.total, "total and rows disagree");
    }

    /// ⚠⚠ Paging has to be a PARTITION of the rows: every thread once, none
    /// twice. An unstable ORDER BY inside a window function is the classic way
    /// to get a virtualised list that duplicates a row on one page and drops it
    /// from the next, and it looks like a rendering bug.
    #[test]
    fn paging_the_thread_list_neither_repeats_nor_drops_a_row() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        for i in 0..20 {
            tests_support::add(c, 1, "Ann", "m", 100 + i);
        }
        thread_together(c, 1, &[1, 2, 3]);
        thread_together(c, 2, &[4, 5]);

        let total = thread_page(c, 1, Sort::DateReceived, 0, 1).unwrap().total;
        let mut seen = Vec::new();
        let mut off = 0;
        while off < total {
            let p = thread_page(c, 1, Sort::DateReceived, off, 4).unwrap();
            seen.extend(p.rows.iter().map(|r| r.id));
            off += 4;
        }
        let mut uniq = seen.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(
            seen.len() as i64,
            total,
            "paging returned the wrong number of rows"
        );
        assert_eq!(uniq.len(), seen.len(), "a row appeared on two pages");
    }

    /// ⚠ The flat path must keep saying "nothing counted" rather than 1.
    #[test]
    fn the_flat_page_reports_no_thread_count_at_all() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        tests_support::add(c, 1, "Ann", "m", 100);
        let p = page(c, 1, Sort::DateReceived, 0, 50).unwrap();
        assert_eq!(p.rows[0].thread_count, None);
    }

    // --- migration 0010's materialised thread index --------------------------

    /// ❗❗ THE LOAD-BEARING TEST FOR THE WHOLE MIGRATION.
    ///
    /// Compares `mailbox_threads` against the same thing computed from scratch.
    /// Any trigger that misses a case shows up here as a differing row, whatever
    /// the case was — which is the only kind of test worth having for a
    /// denormalised index, because the failure mode is not an error but a
    /// QUIETLY WRONG count or a thread missing from the list.
    ///
    /// ⚠ Deliberately NOT a test per trigger. Per-trigger tests assert what I
    /// thought of; this asserts the invariant.
    fn drift(conn: &rusqlite::Connection) -> i64 {
        conn.query_row(
            "WITH truth AS (
               SELECT mailbox_id, thread_key, last_date, last_message, message_count FROM (
                 SELECT mm.mailbox_id AS mailbox_id,
                        COALESCE(m.thread_id, -m.id) AS thread_key,
                        COALESCE(mm.date_received,0) AS last_date,
                        mm.message_id AS last_message,
                        COUNT(*) OVER (PARTITION BY mm.mailbox_id, COALESCE(m.thread_id,-m.id)) AS message_count,
                        ROW_NUMBER() OVER (PARTITION BY mm.mailbox_id, COALESCE(m.thread_id,-m.id)
                                           ORDER BY COALESCE(mm.date_received,0) DESC, mm.message_id DESC) AS rn
                   FROM message_mailboxes mm JOIN messages m ON m.id = mm.message_id)
                WHERE rn = 1)
             SELECT (SELECT count(*) FROM (SELECT * FROM truth EXCEPT SELECT * FROM mailbox_threads))
                  + (SELECT count(*) FROM (SELECT * FROM mailbox_threads EXCEPT SELECT * FROM truth))",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn the_thread_index_survives_joining_leaving_deleting_and_rethreading() {
        let (_d, s) = tests_support::store();
        let c = s.conn();

        tests_support::add(c, 1, "Ann", "one", 100);
        tests_support::add(c, 1, "Bob", "two", 200);
        tests_support::add(c, 1, "Cid", "three", 300);
        assert_eq!(drift(c), 0, "drifted after three plain inserts");

        thread_together(c, 7, &[1, 2, 3]);
        assert_eq!(
            drift(c),
            0,
            "drifted after threading three messages together"
        );

        // The same message in a second mailbox — counts are per-mailbox.
        tests_support::add(c, 2, "Dee", "archived", 150);
        assert_eq!(drift(c), 0, "drifted after a second mailbox");

        // Leave a mailbox directly.
        c.execute(
            "DELETE FROM message_mailboxes WHERE message_id = 3 AND mailbox_id = 1",
            [],
        )
        .unwrap();
        assert_eq!(drift(c), 0, "drifted after a message left a mailbox");

        // Re-thread: pull one message out into a thread of its own.
        c.execute("UPDATE messages SET thread_id = NULL WHERE id = 2", [])
            .unwrap();
        assert_eq!(drift(c), 0, "drifted after a re-thread");

        // ⚠ Writing the SAME value must change nothing — `lm-ingest` rewrites
        // `thread_id` during threading whether or not it differs.
        c.execute("UPDATE messages SET thread_id = 7 WHERE id = 1", [])
            .unwrap();
        assert_eq!(drift(c), 0, "drifted after a no-op thread_id write");

        // Delete a message outright, so the cascade removes its memberships.
        c.execute("DELETE FROM messages WHERE id = 1", []).unwrap();
        assert_eq!(drift(c), 0, "drifted after a message was deleted");

        // And empty a mailbox entirely.
        c.execute("DELETE FROM message_mailboxes WHERE mailbox_id = 2", [])
            .unwrap();
        assert_eq!(drift(c), 0, "drifted after a mailbox was emptied");
    }

    /// ⚠ The representative must be the NEWEST in this mailbox, and must fall
    /// back correctly when that one goes — the property `thread_page` reads.
    #[test]
    fn the_index_names_the_newest_message_in_this_mailbox() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        tests_support::add(c, 1, "Ann", "older", 100);
        tests_support::add(c, 2, "Bob", "NEWEST but in Archive", 900);
        thread_together(c, 7, &[1, 2]);

        let (msg, date): (i64, i64) = c
            .query_row(
                "SELECT last_message, last_date FROM mailbox_threads WHERE mailbox_id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            msg, 1,
            "a message from another mailbox represented this one"
        );
        assert_eq!(date, 100, "dated by a message the user cannot see here");
        assert_eq!(drift(c), 0);
    }

    /// ⚠ A message the threader never joined is a thread of one, keyed by its
    /// negated id so it cannot collide with a real thread id.
    #[test]
    fn an_unthreaded_message_gets_its_own_negative_key() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        tests_support::add(c, 1, "Ann", "alone", 100);
        let key: i64 = c
            .query_row("SELECT thread_key FROM mailbox_threads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            key, -1,
            "an unthreaded message was not keyed by its negated id"
        );
        assert_eq!(drift(c), 0);
    }

    #[test]
    fn mailboxes_sort_by_semantic_role_and_unified_views_filter_correctly() {
        let (_d, s) = tests_support::store();
        let c = s.conn();
        c.execute("UPDATE mailboxes SET role = NULL WHERE id = 2", [])
            .unwrap();
        c.execute(
            "INSERT INTO mailboxes (id, account_id, name, path, role, delimiter)
             VALUES (3, 1, 'Sent', 'Sent', 'sent', '/'),
                    (4, 1, 'Trash', 'Trash', 'trash', '/'),
                    (5, 1, 'Drafts', 'Drafts', 'drafts', '/')",
            [],
        )
        .unwrap();
        let ordered = mailboxes(c).unwrap();
        let names: Vec<&str> = ordered.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["INBOX", "Drafts", "Sent", "Archive", "Trash"]);

        tests_support::add(c, 1, "Ann", "in inbox", 100);
        tests_support::add(c, 2, "Bob", "in archive", 200);
        c.execute(
            "UPDATE messages SET flags = 4 WHERE subject = 'in inbox'",
            [],
        )
        .unwrap();
        c.execute(
            "UPDATE messages SET flags = 1 WHERE subject = 'in archive'",
            [],
        )
        .unwrap();

        let all_in = unified_page(c, "all_inboxes", Sort::DateReceived, 0, 20).unwrap();
        assert_eq!(all_in.total, 1);
        assert_eq!(all_in.rows[0].subject.as_deref(), Some("in inbox"));

        let flagged = unified_page(c, "flagged", Sort::DateReceived, 0, 20).unwrap();
        assert_eq!(flagged.total, 1);
        assert_eq!(flagged.rows[0].subject.as_deref(), Some("in inbox"));

        let unread = unified_page(c, "unread", Sort::DateReceived, 0, 20).unwrap();
        assert_eq!(unread.total, 1);
        assert_eq!(unread.rows[0].subject.as_deref(), Some("in inbox"));
    }
}
