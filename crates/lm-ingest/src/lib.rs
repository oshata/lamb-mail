//! Message ingest — the code that writes a message, and the three invariants
//! it owns because [06 §3](../../../docs/06-data-model.md) put key generation
//! here rather than in the store.
//!
//! # What this crate is for
//!
//! [03 §5](../../../docs/03-ui-spec.md) virtualises the message list to ~30 DOM
//! rows over a 200k-row mailbox, so **ordering happens in the query**. That
//! needs a byte-comparable sort key in SQL that produces the order
//! `Intl.Collator` produces in the webview, and the key has to be written by
//! whoever writes the message. `lm-store` takes bytes and stays
//! `#![forbid(unsafe_code)]`; ICU's `unsafe` lives in `lm-collate`; the
//! decision to put them together lives here.
//!
//! # The three invariants nothing else can enforce
//!
//! 1. **`messages.sender_sort_key_<active> == ICU(sender_display)`.** The store
//!    cannot check this — it has no ICU, deliberately.
//! 2. **`message_mailboxes` agrees with its parent row.** The list-query table
//!    is a pure denormalisation of `messages`: both key slots, the display name
//!    and the date are copies, and a copy that has drifted orders the list
//!    differently depending on whether a mailbox filter is applied.
//! 3. **Ingest writes the slot `collation_state.active_key` names.** Writing
//!    the other one produces rows that are invisible to the ordering and look
//!    like missing mail.
//!
//! [`verify`] checks all three and is wired into the packaged self-test, so the
//! nine-image matrix runs it against the real bundled SQLite and the real
//! bundled ICU rather than against a fixture.
//!
//! # The residual 06 §3 named: ingest before the UI has ever run
//!
//! The locale in the stamp is *"whatever the UI resolved"*, and Rust must never
//! derive its own — ICU's `uloc_getDefault` reads the POSIX environment while
//! WebKitGTK feeds JSC from GLib's language list, so a key generated from
//! Rust's idea of the default would order by a rule the UI does not display
//! (spike Finding 15). But mail can arrive before a window has ever opened.
//!
//! So ingest without a stamp writes **NULL** into both key slots. That is the
//! honest value: NULL means *"no key under any collation"*, where a
//! Rust-derived key would mean *"a key under a collation the UI does not use"*
//! — indistinguishable from a correct one, and wrong. NULL rows sort together
//! and the date ordering is unaffected; [`Ingestor::publish_first_stamp`] fills
//! them when the UI finally says what the locale is.
//!
//! ⚠ **The first fill is not a recompute, and the difference is load-bearing.**
//! A recompute must be invisible to readers, which is why it fills the
//! *inactive* slot and publishes with a flip. The first fill has no readers to
//! be invisible to — nothing could have been ordering by sender, because there
//! was no stamp naming a slot — so it fills the **active** slot directly and
//! costs one pass instead of two.

#![forbid(unsafe_code)]

use std::fmt;

use lm_collate::{CollateError, Collator};
use rusqlite::{params, Connection};

/// A transaction when there isn't one, and nothing when there is.
///
/// # ⚠⚠ Why this exists — measured 2026-08-29, by the error it produced
///
/// Every batching function below opened its own `unchecked_transaction`, which
/// is right when it is the outermost thing running and **fatal** when it is
/// not: SQLite answers a nested `BEGIN` with *"cannot start a transaction
/// within a transaction"*. `lm_sync::driver::apply_pass` needs one transaction
/// around a whole pass — its inserts, its reconciliation and its `uid_next`
/// advance — because committing the messages and then failing to advance
/// `uid_next` makes the engine's retry store every message a second time. The
/// first attempt at that wrapper failed seven end-to-end tests with exactly
/// that SQLite error.
///
/// ⚠ `Inherited` deliberately does **nothing** on commit. The outer transaction
/// owns the boundary; committing here would end it early, and rolling back
/// would discard work the caller did not know it had lost. Nesting is expressed
/// as "somebody else already did this" rather than as a savepoint, because none
/// of these functions wants to survive its caller's failure — a caller that
/// took a transaction did so precisely to make the whole thing one outcome.
///
/// ⚠ `is_autocommit()` rather than a flag threaded through every signature: the
/// connection already knows, and a parameter is something a caller can get
/// wrong.
enum Scope<'c> {
    Owned(rusqlite::Transaction<'c>),
    Inherited(&'c Connection),
}

impl<'c> Scope<'c> {
    fn open(conn: &'c Connection) -> Result<Self, rusqlite::Error> {
        if conn.is_autocommit() {
            Ok(Scope::Owned(conn.unchecked_transaction()?))
        } else {
            Ok(Scope::Inherited(conn))
        }
    }

    fn commit(self) -> Result<(), rusqlite::Error> {
        match self {
            Scope::Owned(tx) => tx.commit(),
            Scope::Inherited(_) => Ok(()),
        }
    }
}

impl std::ops::Deref for Scope<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match self {
            Scope::Owned(tx) => tx,
            Scope::Inherited(conn) => conn,
        }
    }
}

// ---------------------------------------------------------------------------
// Slots
// ---------------------------------------------------------------------------

/// Which of the two key columns is meant.
///
/// An enum rather than a `&str` because these names are interpolated into SQL.
/// There is no user input on this path today and this is what keeps it that
/// way: the set of legal column names is closed at compile time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    /// The slot a recompute targets: the one nobody is reading.
    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }

    /// The `active_key` value, as stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Slot::A => "a",
            Slot::B => "b",
        }
    }

    /// The column name in both tables.
    fn column(self) -> &'static str {
        match self {
            Slot::A => "sender_sort_key_a",
            Slot::B => "sender_sort_key_b",
        }
    }

    fn parse(s: &str) -> Option<Slot> {
        match s {
            "a" => Some(Slot::A),
            "b" => Some(Slot::B),
            _ => None,
        }
    }
}

/// The one row of `collation_state`: what the stored keys are valid under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    /// The tag the **UI** resolved. Never one Rust derived.
    pub locale: String,
    /// ⚠ Part of the invalidation key, not decoration. ICU sort keys are not
    /// stable across CLDR versions, and nothing in the stored bytes announces
    /// it — so a WebKit bundle upgrade invalidates every key silently.
    pub icu_version: String,
    /// Which slot the list orders by.
    pub active_key: Slot,
}

impl Stamp {
    /// Whether keys written under `self` are still valid for `other`.
    ///
    /// Both halves, because locale alone is the mistake 06 §3 rule 3 exists to
    /// prevent.
    pub fn covers(&self, locale: &str, icu_version: &str) -> bool {
        self.locale == locale && self.icu_version == icu_version
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum IngestError {
    Sql(rusqlite::Error),
    Collate(CollateError),
    /// `collation_state` holds a slot name that names no column. Only
    /// reachable if something wrote past the CHECK constraint.
    BadSlot(String),
    /// A publish was asked to make rows live that carry no key. Refused rather
    /// than performed — see [`crate::publish`].
    WouldPublishNullKeys {
        messages: i64,
        mailboxes: i64,
    },
    /// A body could not be written to, or read from, the blob store.
    Blob(lm_blob::BlobError),
    /// [`store_bodies`] found a leaf in the MIME tree with no matching row in
    /// the `IngestMessage` it was given.
    ///
    /// ⚠ Refused rather than skipped. The two walks are over the same tree and
    /// are matched by `part_path`, precisely so a divergence is an error
    /// instead of a blob hash landing on the wrong part — which is the same
    /// failure mode 04 §2.4's positional section paths have, and it fetches a
    /// real part of the same message rather than failing.
    PartNotInMessage(String),
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IngestError::Sql(e) => write!(f, "store: {e}"),
            IngestError::Blob(e) => write!(f, "blob store: {e}"),
            IngestError::PartNotInMessage(p) => write!(
                f,
                "the MIME tree has a leaf at part {p:?} that the ingest message \
                 has no row for; blob hashes would land on the wrong parts"
            ),
            IngestError::Collate(e) => write!(f, "collation: {e}"),
            IngestError::BadSlot(s) => write!(
                f,
                "collation_state.active_key is {s:?}, which names no key column"
            ),
            IngestError::WouldPublishNullKeys {
                messages,
                mailboxes,
            } => write!(
                f,
                "refusing to publish: {messages} message(s) and {mailboxes} membership \
                 row(s) still have no key in the slot about to go live. Publishing \
                 would order those rows as NULL, which reads as missing mail rather \
                 than as an error"
            ),
        }
    }
}

impl std::error::Error for IngestError {}

impl From<rusqlite::Error> for IngestError {
    fn from(e: rusqlite::Error) -> Self {
        IngestError::Sql(e)
    }
}

impl From<CollateError> for IngestError {
    fn from(e: CollateError) -> Self {
        IngestError::Collate(e)
    }
}

// ---------------------------------------------------------------------------
// sender_display — 06 §3 sub-decision 1
// ---------------------------------------------------------------------------

/// What the UI shows for a sender: the display name, or the address when there
/// is no display name.
///
/// ⚠ **This is a collapse, and the uncollapsed fields stay.** `sender_name`
/// remains nullable and faithful to the header because
/// [03 §272](../../../docs/03-ui-spec.md) makes *"was there a display name at
/// all?"* a **security** fact — the address is omitted from the list when it
/// merely repeats the name — and a header field the threat model treats as
/// attacker-controlled must not have that distinction destroyed at ingest,
/// where it cannot be recovered.
///
/// Empty and whitespace-only names count as absent. A header of
/// `From: "   " <a@b.example>` is not a display name, and treating it as one
/// produces a list row that renders as blank.
pub fn sender_display(sender_name: Option<&str>, sender_addr: Option<&str>) -> String {
    match sender_name.map(str::trim) {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => sender_addr.map(str::trim).unwrap_or("").to_string(),
    }
}

// ---------------------------------------------------------------------------
// The message shape ingest accepts
// ---------------------------------------------------------------------------

/// One message, already parsed.
///
/// ⚠ **Deliberately not RFC822 bytes.** `lm-mime` is its own M1 bullet with a
/// 4,000-message corpus behind it ([04 §4](../../../docs/04-mail-engine.md)),
/// and inventing half of it here would be the guessed-requirements failure this
/// project keeps avoiding. This is the boundary that parser will produce, and
/// it is an in-process Rust type precisely so it stays cheap to change — unlike
/// the migration underneath it, which is forward-only.
#[derive(Debug, Clone, Default)]
pub struct IngestMessage {
    pub account_id: i64,
    pub thread_id: Option<i64>,
    pub message_id_hdr: Option<String>,
    pub in_reply_to: Option<String>,
    pub references_hdr: Option<String>,
    pub subject: Option<String>,
    pub base_subject: Option<String>,
    /// Faithful to the header. `None` when the header carried no display name.
    pub sender_name: Option<String>,
    pub sender_addr: Option<String>,
    /// JSON arrays of `{name, addr}`, as 06 §3.2 stores them.
    pub to_addrs: Option<String>,
    pub cc_addrs: Option<String>,
    pub bcc_addrs: Option<String>,
    pub reply_to_addrs: Option<String>,
    pub date_sent: Option<i64>,
    pub date_received: i64,
    pub size_bytes: i64,
    pub flags: i64,
    pub flag_colours: i64,
    pub has_attachments: bool,
    pub preview: Option<String>,
    /// `none` | `partial` | `full`.
    pub body_state: String,
    pub quirks: i64,
    /// Every mailbox this message is in. Gmail labels and JMAP `mailboxIds`
    /// mean this is routinely more than one.
    pub mailbox_ids: Vec<i64>,
    pub remote_ids: Vec<RemoteId>,
    pub parts: Vec<Part>,
    /// 06 §3.2's `raw_blob` — BLAKE3 of the full RFC822 source, "if retained".
    ///
    /// ⚠ `None` from [`from_mime`], which does no I/O. [`store_bodies`] is what
    /// fills it, and only when asked: retention is a policy, not a default that
    /// happens to be on. See [`RawRetention`].
    pub raw_blob: Option<String>,
    /// Body text for the FTS row, written in the same transaction as the
    /// message (06 §3.3). Attachment text arrives later on its own queue.
    pub fts_body: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RemoteId {
    pub mailbox_id: i64,
    pub uid: Option<i64>,
    pub remote_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Part {
    pub part_path: String,
    pub mime_type: String,
    pub charset: Option<String>,
    pub encoding: Option<String>,
    pub filename: Option<String>,
    pub content_id: Option<String>,
    pub disposition: Option<String>,
    pub size_bytes: i64,
    pub blob_hash: Option<String>,
}

// ---------------------------------------------------------------------------
// Reading and writing the stamp
// ---------------------------------------------------------------------------

/// The stamp, or `None` when the UI has never written one.
pub fn read_stamp(conn: &Connection) -> Result<Option<Stamp>, IngestError> {
    let row = conn
        .query_row(
            "SELECT locale, icu_version, active_key FROM collation_state WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .ok();
    match row {
        None => Ok(None),
        Some((locale, icu_version, slot)) => {
            let active_key = Slot::parse(&slot).ok_or(IngestError::BadSlot(slot))?;
            Ok(Some(Stamp {
                locale,
                icu_version,
                active_key,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// Ingestor
// ---------------------------------------------------------------------------

/// Writes messages, carrying the ordering columns 06 §3 specifies.
///
/// Holds a [`Collator`] rather than opening one per message: `ucol_open` reads
/// and caches CLDR tailoring data, and doing it per row would make the
/// per-message cost the ICU setup rather than the key.
pub struct Ingestor {
    collator: Option<Collator>,
    /// `None` until the UI has written a stamp — see the crate docs.
    slot: Option<Slot>,
}

impl Ingestor {
    /// An ingestor for the collation currently stamped in the store.
    ///
    /// With no stamp, this produces one that writes NULL keys, which is the
    /// documented behaviour rather than an error: refusing to store arriving
    /// mail because a window has not opened yet would be the worse failure.
    pub fn from_store(conn: &Connection) -> Result<Self, IngestError> {
        match read_stamp(conn)? {
            None => Ok(Ingestor {
                collator: None,
                slot: None,
            }),
            Some(stamp) => Ok(Ingestor {
                collator: Some(Collator::open(&stamp.locale)?),
                slot: Some(stamp.active_key),
            }),
        }
    }

    /// Whether this ingestor can produce keys at all.
    pub fn has_collation(&self) -> bool {
        self.collator.is_some()
    }

    /// The slot being written, if there is one.
    pub fn slot(&self) -> Option<Slot> {
        self.slot
    }

    fn key(&self, display: &str) -> Option<Vec<u8>> {
        self.collator.as_ref().map(|c| c.sort_key(display))
    }

    /// Writes messages, their mailbox memberships, remote ids, parts and FTS
    /// rows — **one transaction for the batch**.
    ///
    /// The batch is the unit deliberately: 02 §4's single-writer discipline
    /// exists so a sync pass touching 5,000 messages is one transaction rather
    /// than 5,000 racing writes, and an ingest API that took one message would
    /// make the batching case the awkward one.
    ///
    /// Returns the assigned `messages.id`s, in input order.
    pub fn ingest(
        &self,
        conn: &Connection,
        messages: &[IngestMessage],
        now: i64,
    ) -> Result<Vec<i64>, IngestError> {
        let tx = Scope::open(conn)?;
        let mut ids = Vec::with_capacity(messages.len());

        for m in messages {
            let display = sender_display(m.sender_name.as_deref(), m.sender_addr.as_deref());
            let key = self.key(&display);
            // The inactive slot stays NULL. Writing a key there would be
            // writing under a collation nothing has declared, and a recompute
            // would overwrite it anyway.
            let (key_a, key_b) = match self.slot {
                Some(Slot::A) => (key, None),
                Some(Slot::B) => (None, key),
                None => (None, None),
            };

            tx.execute(
                "INSERT INTO messages
                   (account_id, thread_id, message_id_hdr, in_reply_to, references_hdr,
                    subject, base_subject, sender_name, sender_addr, sender_display,
                    sender_sort_key_a, sender_sort_key_b,
                    to_addrs, cc_addrs, bcc_addrs, reply_to_addrs,
                    date_sent, date_received, size_bytes, flags, flag_colours,
                    has_attachments, preview, body_state, quirks, raw_blob,
                    created_at, updated_at,
                    -- 0008. ⚠⚠ `fts_body` IS THE SAME TEXT THAT GOES INTO THE
                    -- INDEX BELOW, stored so the contentless FTS row can be
                    -- rebuilt. A contentless table cannot be part-updated and
                    -- cannot be read back (measured, SQLite 3.50.2), so without
                    -- this column adding attachment text later would mean
                    -- rewriting the row with an empty body and silently
                    -- destroying the message's own body indexing.
                    -- ⚠ Written from the SAME expression as the index, not
                    -- recomputed — two derivations of one string are two things
                    -- that can disagree, and the disagreement would show up as
                    -- a message that stops matching its own body.
                    fts_body,
                    -- 04 §172's queue state. `pending` only when there is
                    -- actually an attachment to look at; a message with none
                    -- must never enter the queue, or the queue never drains.
                    attach_text_state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28,
                         ?29, ?30)",
                params![
                    m.account_id,
                    m.thread_id,
                    m.message_id_hdr,
                    m.in_reply_to,
                    m.references_hdr,
                    m.subject,
                    m.base_subject,
                    m.sender_name,
                    m.sender_addr,
                    display,
                    key_a,
                    key_b,
                    m.to_addrs,
                    m.cc_addrs,
                    m.bcc_addrs,
                    m.reply_to_addrs,
                    m.date_sent,
                    m.date_received,
                    m.size_bytes,
                    m.flags,
                    m.flag_colours,
                    i64::from(m.has_attachments),
                    m.preview,
                    m.body_state,
                    m.quirks,
                    m.raw_blob,
                    now,
                    now,
                    m.fts_body.clone().unwrap_or_default(),
                    if m.has_attachments { "pending" } else { "none" },
                ],
            )?;
            let id = tx.last_insert_rowid();
            ids.push(id);

            // 0009. ⚠⚠ THE REFERENCES GRAPH, NORMALISED AT WRITE TIME. Step 1
            // of `threading_closure` used to ask this question with a
            // double-wildcard LIKE over the whole table — 85.7% of ingest at
            // N=5000, measured, one call per pass. An index can serve it only
            // if the tokens are rows.
            // ⚠ `OR IGNORE` rather than a dedup here: `split_refs` already
            // dedupes, and the primary key is what makes that guarantee hold
            // even if it stops.
            for r in split_refs(m.references_hdr.as_deref(), m.in_reply_to.as_deref()) {
                tx.execute(
                    "INSERT OR IGNORE INTO message_refs (message_id, ref_msgid)
                     VALUES (?1, ?2)",
                    params![id, r],
                )?;
            }

            for mailbox_id in &m.mailbox_ids {
                insert_membership(&tx, id, *mailbox_id)?;
            }

            for r in &m.remote_ids {
                tx.execute(
                    "INSERT INTO message_remote_ids (message_id, mailbox_id, uid, remote_id)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![id, r.mailbox_id, r.uid, r.remote_id],
                )?;
            }

            for p in &m.parts {
                tx.execute(
                    "INSERT INTO message_parts
                       (message_id, part_path, mime_type, charset, encoding, filename,
                        content_id, disposition, size_bytes, blob_hash)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        id,
                        p.part_path,
                        p.mime_type,
                        p.charset,
                        p.encoding,
                        p.filename,
                        p.content_id,
                        p.disposition,
                        p.size_bytes,
                        p.blob_hash
                    ],
                )?;
            }

            // 06 §3.3: the FTS row goes in with the message, so a message is
            // searchable by header and body the moment it is stored.
            tx.execute("INSERT INTO fts_map (message_id) VALUES (?1)", params![id])?;
            let fts_rowid = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO messages_fts
                   (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, '')",
                params![
                    fts_rowid,
                    m.subject.clone().unwrap_or_default(),
                    sender_fts(&display, m.sender_addr.as_deref()),
                    addresses_fts(m.to_addrs.as_deref()),
                    addresses_fts(m.cc_addrs.as_deref()),
                    m.fts_body.clone().unwrap_or_default(),
                ],
            )?;
        }

        tx.commit()?;
        Ok(ids)
    }

    /// Adds an existing message to a mailbox — the "move" the churn spike
    /// measured at 8 µs → 111 µs once both ordering indexes exist
    /// ([mm-churn-2026-08-13.md](../../../docs/spike/mm-churn-2026-08-13.md)).
    ///
    /// It exists as its own operation because this is where invariant 2 gets
    /// broken in practice: a plain `INSERT INTO message_mailboxes
    /// (message_id, mailbox_id)` is the obvious thing to write, it succeeds,
    /// and it produces a row the mailbox-filtered list orders as NULL.
    pub fn add_to_mailbox(
        &self,
        conn: &Connection,
        message_id: i64,
        mailbox_id: i64,
    ) -> Result<(), IngestError> {
        let tx = Scope::open(conn)?;
        insert_membership(&tx, message_id, mailbox_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Removes a message from a mailbox.
    pub fn remove_from_mailbox(
        &self,
        conn: &Connection,
        message_id: i64,
        mailbox_id: i64,
    ) -> Result<(), IngestError> {
        conn.execute(
            "DELETE FROM message_mailboxes WHERE message_id = ?1 AND mailbox_id = ?2",
            params![message_id, mailbox_id],
        )?;
        Ok(())
    }
}

/// Inserts one membership row, copying **both** key slots from the parent.
///
/// ⚠ Copying rather than recomputing is what makes the recompute's concurrency
/// argument work, and it is not merely an optimisation. `message_mailboxes` is
/// a pure denormalisation of `messages`; if a membership row is added while a
/// recompute is filling the inactive slot, copying gives it whatever the parent
/// currently has — which is exactly what the recompute would have written — so
/// a row inserted *behind* the recompute's cursor is still correct. Recomputing
/// the key here instead would produce a row keyed under the live collation in a
/// slot the recompute has already passed.
fn insert_membership(tx: &Connection, message_id: i64, mailbox_id: i64) -> Result<(), IngestError> {
    let n = tx.execute(
        "INSERT INTO message_mailboxes
           (message_id, mailbox_id, sender_sort_key_a, sender_sort_key_b,
            sender_display, date_received)
         SELECT ?1, ?2, m.sender_sort_key_a, m.sender_sort_key_b,
                m.sender_display, m.date_received
           FROM messages m WHERE m.id = ?1",
        params![message_id, mailbox_id],
    )?;
    if n == 0 {
        // The SELECT found no parent. A plain INSERT would have failed on the
        // foreign key; this shape would silently insert nothing, which is the
        // one way it is worse than what it replaces.
        return Err(IngestError::Sql(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(787), // SQLITE_CONSTRAINT_FOREIGNKEY
            Some(format!(
                "no message {message_id} to add to mailbox {mailbox_id}"
            )),
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Filling and publishing key slots
// ---------------------------------------------------------------------------

/// What a fill actually did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FillReport {
    /// Rows rewritten in `messages`.
    pub messages: i64,
    /// Rows rewritten in `message_mailboxes`.
    pub mailboxes: i64,
    /// How many chunks it took. The exclusive window is one chunk, not the
    /// whole operation — that is the entire point of the design.
    pub chunks: u32,
    /// Rows the final publish transaction had to sweep up because they were
    /// written after the chunked pass had gone by. Small by construction, and
    /// reported because "small by construction" is a claim, not a measurement.
    pub swept: i64,
    /// The longest single chunk transaction, in milliseconds.
    ///
    /// ⚠ **This is the number the whole design is judged on**, and it is
    /// reported rather than assumed for a specific reason: 06 §3 rule 4 promises
    /// *"never blocks writes for long"*, the single-writer discipline makes a
    /// chunk's duration a **queued-write window** for every other writer, and
    /// the 215 ms behind that promise was measured on a C fixture rather than on
    /// this code. Inheriting it would be the habit that put an unmeasured
    /// `"~0.8-1 s"` into three documents.
    pub worst_chunk_ms: f64,
}

/// How many rows one chunk rewrites.
///
/// ⚠ A default, not a tuned number. The measurement behind this design is the
/// *shape* — 215 ms worst exclusive window against 1311 ms for a single
/// transaction over 436,696 rows
/// ([recompute-schedule-2026-08-13.md](../../../docs/spike/recompute-schedule-2026-08-13.md))
/// — and the chunk size that produced it. Treating it as tuned would be the
/// estimate-becomes-fact failure this project has already made once.
pub const DEFAULT_CHUNK_ROWS: usize = 10_000;

impl Ingestor {
    /// The **first** fill: there has never been a stamp, so there is no reader
    /// to hide from and the active slot can be filled directly.
    ///
    /// Fills slot `a`, then writes the stamp. That order matters: the stamp is
    /// what tells a reader it may order by sender, so writing it last means no
    /// reader ever sees a list ordered by a column that is still filling.
    pub fn publish_first_stamp(
        conn: &Connection,
        locale: &str,
        icu_version: &str,
        chunk_rows: usize,
        now: i64,
    ) -> Result<FillReport, IngestError> {
        let collator = Collator::open(locale)?;
        let slot = Slot::A;
        let mut report = fill(conn, &collator, slot, chunk_rows)?;
        report.swept = publish(conn, locale, icu_version, slot, &collator, now)?;
        Ok(report)
    }

    /// A **recompute**: the locale or the ICU version changed, so every key is
    /// invalid and has to be rebuilt without the live ordering ever changing
    /// under a reader.
    ///
    /// Fills the inactive slot in chunks — safe to chunk precisely because
    /// nobody reads it — and publishes with a one-row update. An interrupted
    /// recompute costs nothing: the half-filled slot is still read by nobody,
    /// and the next attempt starts over.
    pub fn recompute(
        conn: &Connection,
        locale: &str,
        icu_version: &str,
        chunk_rows: usize,
        now: i64,
    ) -> Result<FillReport, IngestError> {
        let Some(current) = read_stamp(conn)? else {
            return Self::publish_first_stamp(conn, locale, icu_version, chunk_rows, now);
        };
        let collator = Collator::open(locale)?;
        let target = current.active_key.other();
        let mut report = fill(conn, &collator, target, chunk_rows)?;
        report.swept = publish(conn, locale, icu_version, target, &collator, now)?;
        Ok(report)
    }
}

/// Fills `slot` in both tables, in chunks, each chunk its own transaction.
///
/// Public because the state *between* this and [`publish`] — inactive slot
/// filled, nothing published — is a real one a caller may want: a scheduler can
/// run the fill in the background and publish at a quiet moment. It is also the
/// state a reader mid-recompute observes, which is how
/// `a_reader_mid_recompute_sees_the_old_order_intact` checks the design
/// deterministically instead of with a second thread.
///
///
/// The two phases are ordered, and the order is what makes the concurrency
/// argument hold:
///
/// 1. **`messages`**, chunked on the primary key. A message ingested while this
///    runs is appended above the cursor, so the loop picks it up before it
///    terminates.
/// 2. **`message_mailboxes`**, chunked on its composite key and filled by
///    copying from the parent rather than by calling ICU again. By the time
///    this phase starts, phase 1 has left every message row with a key in
///    `slot`, and `insert_membership` copies both slots — so a membership row
///    inserted *behind* this cursor is already correct rather than missed.
pub fn fill(
    conn: &Connection,
    collator: &Collator,
    slot: Slot,
    chunk_rows: usize,
) -> Result<FillReport, IngestError> {
    let col = slot.column();
    let chunk = chunk_rows.max(1);
    let mut report = FillReport::default();

    // Phase 1 — messages.
    let mut after: i64 = 0;
    loop {
        let started = std::time::Instant::now();
        let tx = Scope::open(conn)?;
        let batch: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, sender_display FROM messages
                  WHERE id > ?1 ORDER BY id LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![after, chunk as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        if batch.is_empty() {
            break;
        }
        {
            let mut upd = tx.prepare(&format!("UPDATE messages SET {col} = ?1 WHERE id = ?2"))?;
            for (id, display) in &batch {
                upd.execute(params![collator.sort_key(display), id])?;
                after = *id;
            }
        }
        report.messages += batch.len() as i64;
        report.chunks += 1;
        tx.commit()?;
        report.worst_chunk_ms = report
            .worst_chunk_ms
            .max(started.elapsed().as_secs_f64() * 1e3);
    }

    // Phase 2 — message_mailboxes, copied from the parent.
    let (mut a_msg, mut a_mbx): (i64, i64) = (0, 0);
    loop {
        let started = std::time::Instant::now();
        let tx = Scope::open(conn)?;
        let batch: Vec<(i64, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT message_id, mailbox_id FROM message_mailboxes
                  WHERE (message_id, mailbox_id) > (?1, ?2)
                  ORDER BY message_id, mailbox_id LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![a_msg, a_mbx, chunk as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })?;
            rows.collect::<Result<_, _>>()?
        };
        if batch.is_empty() {
            break;
        }
        {
            let mut upd = tx.prepare(&format!(
                "UPDATE message_mailboxes
                    SET {col} = (SELECT m.{col} FROM messages m WHERE m.id = message_id)
                  WHERE message_id = ?1 AND mailbox_id = ?2"
            ))?;
            for (mid, bid) in &batch {
                upd.execute(params![mid, bid])?;
                a_msg = *mid;
                a_mbx = *bid;
            }
        }
        report.mailboxes += batch.len() as i64;
        report.chunks += 1;
        tx.commit()?;
        report.worst_chunk_ms = report
            .worst_chunk_ms
            .max(started.elapsed().as_secs_f64() * 1e3);
    }

    Ok(report)
}

/// Refuses if any row would go live without a key in `slot`.
///
/// ⚠️ **This cannot fire through any path the crate currently has, and that is
/// deliberate rather than an oversight.** The sweep in [`publish`] repairs
/// every reachable state: `messages.sender_display` is NOT NULL so a message
/// key can always be computed, and `message_mailboxes` copies from a parent
/// that the sweep has already filled. So the guard is an assertion about the
/// sweep, not a branch the data can reach.
///
/// It is kept — and split out so it can be tested directly — because the
/// failure it prevents is **silent**: rows go live with NULL keys, sort
/// together at one end of the list, and read as missing mail rather than as an
/// error. `packaging/perturb-ingest.sh` neutralises the sweep and requires this
/// refusal, which is the only way to show that `publish` actually calls it.
/// ⚠ Takes `&Connection`, not `&Transaction`, since 2026-08-29. It never
/// needed a transaction of its own — it runs one query — and demanding the type
/// stopped the caller from being wrapped in an outer transaction at all. The
/// requirement it looked like it was enforcing is real but belongs to the
/// caller, which holds a [`Scope`]; a `&Transaction` here enforced it only for
/// callers that happened to own one directly.
fn no_null_keys(tx: &Connection, slot: Slot) -> Result<(), IngestError> {
    let col = slot.column();
    let messages: i64 = tx.query_row(
        &format!("SELECT count(*) FROM messages WHERE {col} IS NULL"),
        [],
        |r| r.get(0),
    )?;
    let mailboxes: i64 = tx.query_row(
        &format!("SELECT count(*) FROM message_mailboxes WHERE {col} IS NULL"),
        [],
        |r| r.get(0),
    )?;
    if messages > 0 || mailboxes > 0 {
        return Err(IngestError::WouldPublishNullKeys {
            messages,
            mailboxes,
        });
    }
    Ok(())
}

/// The publish: sweep up anything the chunked pass missed, refuse if that left
/// anything, then flip.
///
/// **Updating the one `collation_state` row IS the recompute becoming
/// visible** — measured at 0.8 ms over both tables. Everything expensive
/// already happened.
///
/// ⚠ The sweep exists because the chunked pass and concurrent ingest are not
/// synchronised: a message written after phase 1's cursor passed the end of the
/// table has no key in the target slot. That set is bounded by "whatever
/// arrived during phase 2", so it is swept inside the publish transaction
/// rather than being another chunked pass that could itself be raced.
///
/// ⚠⚠ **The guard after the sweep is not redundant.** If the sweep is ever
/// wrong, the failure without it is silent: rows go live with NULL keys, sort
/// together at one end of the list, and read as missing mail rather than as an
/// error. This turns that into a refusal, and the recompute can simply be run
/// again.
pub fn publish(
    conn: &Connection,
    locale: &str,
    icu_version: &str,
    slot: Slot,
    collator: &Collator,
    now: i64,
) -> Result<i64, IngestError> {
    let col = slot.column();
    let tx = Scope::open(conn)?;
    let mut swept = 0_i64;

    let stragglers: Vec<(i64, String)> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, sender_display FROM messages WHERE {col} IS NULL"
        ))?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    {
        let mut upd = tx.prepare(&format!("UPDATE messages SET {col} = ?1 WHERE id = ?2"))?;
        for (id, display) in &stragglers {
            upd.execute(params![collator.sort_key(display), id])?;
            swept += 1;
        }
    }
    swept += tx.execute(
        &format!(
            "UPDATE message_mailboxes
                SET {col} = (SELECT m.{col} FROM messages m WHERE m.id = message_id)
              WHERE {col} IS NULL"
        ),
        [],
    )? as i64;

    no_null_keys(&tx, slot)?;

    tx.execute(
        "INSERT INTO collation_state (id, locale, icu_version, active_key, updated_at)
              VALUES (1, ?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
              locale = excluded.locale,
              icu_version = excluded.icu_version,
              active_key = excluded.active_key,
              updated_at = excluded.updated_at",
        params![locale, icu_version, slot.as_str(), now],
    )?;
    tx.commit()?;
    Ok(swept)
}

// ---------------------------------------------------------------------------
// The invariants, checked
// ---------------------------------------------------------------------------

/// An invariant that does not hold, named specifically enough to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    /// Invariant 1. The key in the live slot is not the ICU key for the
    /// display name beside it.
    KeyDisagreesWithDisplay { table: &'static str, rows: i64 },
    /// Invariant 2. The list-query table has drifted from its parent.
    DenormalisationDrifted { column: &'static str, rows: i64 },
    /// Invariant 3. A stamp exists, so every row should carry a key in the slot
    /// it names.
    MissingKeyInActiveSlot { table: &'static str, rows: i64 },
    /// A membership row whose parent message is gone. Only reachable with
    /// foreign keys off, which `lm-store` sets and verifies — so finding one
    /// says the store was opened by something else.
    OrphanedMembership { rows: i64 },
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Violation::KeyDisagreesWithDisplay { table, rows } => write!(
                f,
                "{rows} row(s) in {table} carry a sort key that is not ICU(sender_display)"
            ),
            Violation::DenormalisationDrifted { column, rows } => write!(
                f,
                "{rows} row(s) in message_mailboxes disagree with their parent on {column}"
            ),
            Violation::MissingKeyInActiveSlot { table, rows } => write!(
                f,
                "{rows} row(s) in {table} have no key in the slot collation_state names"
            ),
            Violation::OrphanedMembership { rows } => {
                write!(f, "{rows} membership row(s) have no parent message")
            }
        }
    }
}

/// Checks the three invariants ingest owns.
///
/// Returns every violation found rather than the first: a drifted
/// denormalisation and a missing key have different causes, and stopping at the
/// first would hide the second behind it.
///
/// ⚠ **Invariant 1 needs ICU and therefore cannot live in `lm-store`.** That is
/// the cost 06 §3 sub-decision 4 accepted in exchange for keeping
/// `#![forbid(unsafe_code)]` meaningful at the store boundary, and this
/// function is the thing that was promised in exchange.
///
/// With no stamp, invariants 1 and 3 are vacuous by design — keys are NULL on
/// purpose — and only the denormalisation is checked.
pub fn verify(conn: &Connection) -> Result<Vec<Violation>, IngestError> {
    let mut out = Vec::new();

    // Invariant 2 — pure SQL, and checkable with or without a stamp.
    for (column, expr) in [
        (
            "sender_display",
            "mm.sender_display IS NOT m.sender_display",
        ),
        ("date_received", "mm.date_received IS NOT m.date_received"),
        (
            "sender_sort_key_a",
            "mm.sender_sort_key_a IS NOT m.sender_sort_key_a",
        ),
        (
            "sender_sort_key_b",
            "mm.sender_sort_key_b IS NOT m.sender_sort_key_b",
        ),
    ] {
        let rows: i64 = conn.query_row(
            &format!(
                "SELECT count(*) FROM message_mailboxes mm
                   JOIN messages m ON m.id = mm.message_id
                  WHERE {expr}"
            ),
            [],
            |r| r.get(0),
        )?;
        if rows > 0 {
            out.push(Violation::DenormalisationDrifted { column, rows });
        }
    }

    let orphans: i64 = conn.query_row(
        "SELECT count(*) FROM message_mailboxes mm
          WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.id = mm.message_id)",
        [],
        |r| r.get(0),
    )?;
    if orphans > 0 {
        out.push(Violation::OrphanedMembership { rows: orphans });
    }

    let Some(stamp) = read_stamp(conn)? else {
        return Ok(out);
    };
    let col = stamp.active_key.column();

    // Invariant 3 — the live slot is populated.
    for (table, name) in [
        ("messages", "messages"),
        ("message_mailboxes", "message_mailboxes"),
    ] {
        let rows: i64 = conn.query_row(
            &format!("SELECT count(*) FROM {table} WHERE {col} IS NULL"),
            [],
            |r| r.get(0),
        )?;
        if rows > 0 {
            out.push(Violation::MissingKeyInActiveSlot { table: name, rows });
        }
    }

    // Invariant 1 — the one that needs ICU. Compared in Rust because SQLite
    // has no collator; `messages` is the only table read, since invariant 2
    // has already established that the copies agree with it.
    let collator = Collator::open(&stamp.locale)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT sender_display, {col} FROM messages WHERE {col} IS NOT NULL"
    ))?;
    let mut wrong = 0_i64;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
    })?;
    for row in rows {
        let (display, key) = row?;
        if collator.sort_key(&display) != key {
            wrong += 1;
        }
    }
    if wrong > 0 {
        out.push(Violation::KeyDisagreesWithDisplay {
            table: "messages",
            rows: wrong,
        });
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::Store;
    use tempfile::TempDir;

    /// A real store: the real migrations, the real verified pragma set, a real
    /// file. A hand-rolled fixture schema would be a second copy of 06 §3 that
    /// drifts from the migration it exists to test.
    fn store() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let s = Store::open(dir.path().join("store.db")).unwrap();
        s.conn()
            .execute(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1, 'u-1', 'Test', 'me@example.com', 'imap', '{}', 'handle:1',
                         '{}', '{}', 0, 0)",
                [],
            )
            .unwrap();
        for (id, name) in [(1_i64, "INBOX"), (2, "Archive")] {
            s.conn()
                .execute(
                    "INSERT INTO mailboxes (id, account_id, name, path)
                     VALUES (?1, 1, ?2, ?2)",
                    params![id, name],
                )
                .unwrap();
        }
        (dir, s)
    }

    fn msg(name: Option<&str>, addr: &str, mailboxes: &[i64]) -> IngestMessage {
        IngestMessage {
            account_id: 1,
            sender_name: name.map(str::to_string),
            sender_addr: Some(addr.to_string()),
            subject: Some(format!("from {addr}")),
            date_received: 1_700_000_000,
            body_state: "none".into(),
            mailbox_ids: mailboxes.to_vec(),
            fts_body: Some("hello world".into()),
            ..Default::default()
        }
    }

    fn displays_in_key_order(conn: &Connection, slot: Slot) -> Vec<String> {
        let col = slot.column();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT sender_display FROM messages ORDER BY {col}, sender_display, id"
            ))
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    // --- sub-decision 1: sender_display ------------------------------------

    #[test]
    fn sender_display_prefers_the_name_and_falls_back_to_the_address() {
        assert_eq!(sender_display(Some("Ada"), Some("a@e.example")), "Ada");
        assert_eq!(
            sender_display(None, Some("a@e.example")),
            "a@e.example",
            "no display name means the address is what the UI shows"
        );
        // A header of `From: "   " <a@b>` is not a display name, and treating
        // it as one renders a blank row in the list.
        assert_eq!(
            sender_display(Some("   "), Some("a@e.example")),
            "a@e.example"
        );
        assert_eq!(sender_display(Some(""), Some("a@e.example")), "a@e.example");
        assert_eq!(sender_display(None, None), "");
    }

    /// ⚠ What the search index is actually given for To and Cc.
    #[test]
    fn addresses_render_as_display_and_address_never_as_json() {
        assert_eq!(addresses_fts(None), "");
        assert_eq!(
            addresses_fts(Some(r#"[{"name":"Ada","addr":"ada@e.example"}]"#)),
            "Ada ada@e.example"
        );
        // ⚠ No display name: `sender_display` falls back to the address, and
        // the address must not then be repeated.
        assert_eq!(
            addresses_fts(Some(r#"[{"name":null,"addr":"ada@e.example"}]"#)),
            "ada@e.example"
        );
        assert_eq!(
            addresses_fts(Some(
                r#"[{"name":"Ada","addr":"a@e.example"},{"name":"Bob","addr":"b@e.example"}]"#
            )),
            "Ada a@e.example Bob b@e.example"
        );
        // ⚠ Not the documented shape. Indexed verbatim rather than dropped:
        // the caller is wrong either way, and unfindable mail is the worse of
        // the two failures.
        assert_eq!(addresses_fts(Some("not json")), "not json");
        assert_eq!(addresses_fts(Some("[]")), "");
    }

    /// ⚠ 03 §272 makes "was there a display name at all?" a SECURITY fact.
    /// `sender_display` is a collapse; the collapse must not be destructive.
    #[test]
    fn the_collapse_does_not_overwrite_the_faithful_header_fields() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(s.conn(), &[msg(None, "nameless@e.example", &[1])], 0)
            .unwrap();

        let (name, addr, display): (Option<String>, Option<String>, String) = s
            .conn()
            .query_row(
                "SELECT sender_name, sender_addr, sender_display FROM messages",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            name, None,
            "a NULL display name was invented from the address"
        );
        assert_eq!(addr.as_deref(), Some("nameless@e.example"));
        assert_eq!(display, "nameless@e.example");
    }

    // --- ingest before the UI has ever run ---------------------------------

    #[test]
    fn ingest_without_a_stamp_writes_null_keys_rather_than_guessing_a_locale() {
        let (_d, s) = store();
        assert!(read_stamp(s.conn()).unwrap().is_none());

        let ing = Ingestor::from_store(s.conn()).unwrap();
        assert!(!ing.has_collation(), "an ingestor invented a collation");
        ing.ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();

        let (a, b): (Option<Vec<u8>>, Option<Vec<u8>>) = s
            .conn()
            .query_row(
                "SELECT sender_sort_key_a, sender_sort_key_b FROM messages",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (a, b),
            (None, None),
            "a key was written under no declared collation"
        );

        // Vacuous by design, and that is the point: NULL is honest.
        assert_eq!(verify(s.conn()).unwrap(), vec![]);
    }

    #[test]
    fn the_first_stamp_fills_the_active_slot_and_leaves_the_store_consistent() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(
            s.conn(),
            &[
                msg(Some("Zeta"), "z@e.example", &[1, 2]),
                msg(Some("Anna"), "a@e.example", &[1]),
            ],
            0,
        )
        .unwrap();

        let report =
            Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0)
                .unwrap();
        assert_eq!(report.messages, 2);
        assert_eq!(
            report.mailboxes, 3,
            "three membership rows, not two messages"
        );

        let stamp = read_stamp(s.conn()).unwrap().unwrap();
        assert_eq!(stamp.active_key, Slot::A, "the first fill takes slot a");
        assert!(stamp.covers("en-US", "70.1"));
        assert!(
            !stamp.covers("en-US", "71.1"),
            "ICU version is part of the key"
        );

        assert_eq!(verify(s.conn()).unwrap(), vec![]);
        assert_eq!(displays_in_key_order(s.conn(), Slot::A), ["Anna", "Zeta"]);
    }

    // --- invariant 3: the active slot --------------------------------------

    #[test]
    fn ingest_writes_the_slot_the_stamp_names_and_leaves_the_other_null() {
        let (_d, s) = store();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        // Move the live slot to b, so a test that hard-coded `a` would fail.
        Ingestor::recompute(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        assert_eq!(read_stamp(s.conn()).unwrap().unwrap().active_key, Slot::B);

        let ing = Ingestor::from_store(s.conn()).unwrap();
        assert_eq!(ing.slot(), Some(Slot::B));
        ing.ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();

        let (a, b): (Option<Vec<u8>>, Option<Vec<u8>>) = s
            .conn()
            .query_row(
                "SELECT sender_sort_key_a, sender_sort_key_b FROM messages",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(b.is_some(), "the live slot was left empty");
        assert_eq!(
            a, None,
            "the inactive slot was written behind the recompute's back"
        );
        assert_eq!(verify(s.conn()).unwrap(), vec![]);
    }

    // --- invariant 2: the denormalisation ----------------------------------

    /// The trap `add_to_mailbox` exists for.
    #[test]
    fn adding_a_message_to_a_mailbox_carries_the_ordering_columns() {
        let (_d, s) = store();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let ids = ing
            .ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();

        ing.add_to_mailbox(s.conn(), ids[0], 2).unwrap();
        assert_eq!(verify(s.conn()).unwrap(), vec![]);

        let (display, key, date): (Option<String>, Option<Vec<u8>>, Option<i64>) = s
            .conn()
            .query_row(
                "SELECT sender_display, sender_sort_key_a, date_received
                   FROM message_mailboxes WHERE mailbox_id = 2",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(display.as_deref(), Some("Ada"));
        assert!(key.is_some(), "the membership row would order as NULL");
        assert_eq!(date, Some(1_700_000_000));
    }

    /// ⚠ THE CONTROL FOR `verify`. Without this, every green `verify` above
    /// could be a function that returns an empty vector.
    ///
    /// This writes the membership row the obvious way — the plain INSERT a
    /// future caller will reach for, which succeeds, satisfies the foreign
    /// keys, and produces a row the mailbox-filtered list orders as NULL.
    #[test]
    fn the_obvious_wrong_membership_insert_is_caught() {
        let (_d, s) = store();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let ids = ing
            .ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();

        s.conn()
            .execute(
                "INSERT INTO message_mailboxes (message_id, mailbox_id) VALUES (?1, 2)",
                params![ids[0]],
            )
            .expect("the wrong insert is accepted by the schema — that is why it needs a check");

        let found = verify(s.conn()).unwrap();
        assert!(
            found.contains(&Violation::DenormalisationDrifted {
                column: "sender_display",
                rows: 1
            }),
            "verify missed a drifted denormalisation: {found:?}"
        );
        assert!(
            found.contains(&Violation::MissingKeyInActiveSlot {
                table: "message_mailboxes",
                rows: 1
            }),
            "verify missed a row with no key in the live slot: {found:?}"
        );
    }

    /// ⚠ THE CONTROL FOR INVARIANT 1 — the one that needs ICU and therefore
    /// cannot be checked in `lm-store` at all.
    #[test]
    fn a_key_that_is_not_icu_of_its_display_name_is_caught() {
        let (_d, s) = store();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();
        assert_eq!(verify(s.conn()).unwrap(), vec![]);

        // Rename the sender without recomputing the key — exactly what an
        // `UPDATE messages SET sender_display = ...` written by someone who did
        // not know about the key column would do.
        s.conn()
            .execute(
                "UPDATE messages SET sender_display = 'Zoe';
                 UPDATE message_mailboxes SET sender_display = 'Zoe';",
                [],
            )
            .ok();
        s.conn()
            .execute_batch(
                "UPDATE messages SET sender_display = 'Zoe';
                 UPDATE message_mailboxes SET sender_display = 'Zoe';",
            )
            .unwrap();

        let found = verify(s.conn()).unwrap();
        assert!(
            found.contains(&Violation::KeyDisagreesWithDisplay {
                table: "messages",
                rows: 1
            }),
            "verify missed a key that no longer matches its display name: {found:?}"
        );
    }

    #[test]
    fn a_message_with_no_parent_cannot_be_added_to_a_mailbox() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let e = ing.add_to_mailbox(s.conn(), 999, 1).unwrap_err();
        let msg = e.to_string();
        assert!(
            msg.contains("no message 999"),
            "an INSERT..SELECT with no parent must not silently insert nothing: {msg}"
        );
    }

    // --- the recompute -----------------------------------------------------

    /// The behaviour the whole two-slot design exists for: while the recompute
    /// runs, a reader sees the OLD order, intact.
    ///
    /// Checked deterministically rather than with a second thread — the state
    /// "inactive slot filled, not yet published" is exactly what a reader
    /// mid-flight observes, and it is reachable by calling the two halves
    /// separately.
    #[test]
    fn a_reader_mid_recompute_sees_the_old_order_intact() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(
            s.conn(),
            &[
                msg(Some("Zeta"), "z@e.example", &[1]),
                msg(Some("Ärger"), "ae@e.example", &[1]),
                msg(Some("Anna"), "a@e.example", &[1]),
            ],
            0,
        )
        .unwrap();
        Ingestor::publish_first_stamp(s.conn(), "de", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();

        let before = displays_in_key_order(s.conn(), Slot::A);
        assert_eq!(before, ["Anna", "Ärger", "Zeta"], "German sorts ä with a");

        // Fill the inactive slot, and stop short of publishing.
        let collator = Collator::open("sv").unwrap();
        fill(s.conn(), &collator, Slot::B, DEFAULT_CHUNK_ROWS).unwrap();

        let stamp = read_stamp(s.conn()).unwrap().unwrap();
        assert_eq!(
            stamp.active_key,
            Slot::A,
            "the flip happened without a publish"
        );
        assert_eq!(
            displays_in_key_order(s.conn(), stamp.active_key),
            before,
            "the live ordering changed under a reader mid-recompute"
        );

        // Now publish, and only now does the order change.
        Ingestor::recompute(s.conn(), "sv", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        let stamp = read_stamp(s.conn()).unwrap().unwrap();
        assert_eq!(stamp.active_key, Slot::B);
        assert_eq!(
            displays_in_key_order(s.conn(), stamp.active_key),
            ["Anna", "Zeta", "Ärger"],
            "Swedish sorts ä after z — if this equals the German order the \
             recompute published nothing"
        );
        assert_eq!(verify(s.conn()).unwrap(), vec![]);
    }

    /// The slots ping-pong; nothing is ever dropped.
    #[test]
    fn repeated_recomputes_alternate_slots_rather_than_dropping_a_column() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();

        let mut seen = Vec::new();
        for locale in ["de", "sv", "en-US", "da"] {
            Ingestor::recompute(s.conn(), locale, "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
            seen.push(read_stamp(s.conn()).unwrap().unwrap().active_key);
            assert_eq!(
                verify(s.conn()).unwrap(),
                vec![],
                "after recompute to {locale}"
            );
        }
        assert_eq!(seen, [Slot::B, Slot::A, Slot::B, Slot::A]);
    }

    /// Chunking must not change the answer — it is a scheduling decision, and
    /// a chunk boundary that dropped rows would look like a shorter list.
    #[test]
    fn a_one_row_chunk_produces_the_same_result_as_one_pass() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let names = ["Zeta", "Anna", "Mira", "Bo", "Yves"];
        let batch: Vec<_> = names
            .iter()
            .map(|n| msg(Some(n), "x@e.example", &[1, 2]))
            .collect();
        ing.ingest(s.conn(), &batch, 0).unwrap();

        let report = Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", 1, 0).unwrap();
        assert_eq!(report.messages, 5);
        assert_eq!(report.mailboxes, 10);
        // 5 message rows + 10 membership rows, one row per chunk. The empty
        // batch that terminates each phase breaks before it is counted.
        // ⚠ This said 17 until it was run — written from arithmetic done in a
        // comment rather than from the number the code produces, which is the
        // same habit that put an unmeasured "~0.8-1 s" into three documents.
        assert_eq!(report.chunks, 15);
        assert_eq!(
            report.swept, 0,
            "a straggler with nothing running concurrently"
        );
        assert_eq!(
            displays_in_key_order(s.conn(), Slot::A),
            ["Anna", "Bo", "Mira", "Yves", "Zeta"]
        );
        assert_eq!(verify(s.conn()).unwrap(), vec![]);
    }

    /// A message that arrives after the chunked pass has gone by is swept up by
    /// the publish, not published as NULL.
    #[test]
    fn a_message_ingested_behind_the_cursor_is_swept_up_by_the_publish() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();

        // Fill slot b, then ingest — the message lands with a key in `a` only,
        // above a cursor that has already finished.
        let collator = Collator::open("de").unwrap();
        fill(s.conn(), &collator, Slot::B, DEFAULT_CHUNK_ROWS).unwrap();
        let live = Ingestor::from_store(s.conn()).unwrap();
        live.ingest(s.conn(), &[msg(Some("Bo"), "b@e.example", &[1, 2])], 0)
            .unwrap();

        let swept = publish(s.conn(), "de", "70.1", Slot::B, &collator, 0).unwrap();
        assert_eq!(swept, 3, "one message and its two membership rows");
        assert_eq!(
            verify(s.conn()).unwrap(),
            vec![],
            "the late message published with a NULL key"
        );
        assert_eq!(displays_in_key_order(s.conn(), Slot::B), ["Ada", "Bo"]);
    }

    /// ⚠ THE GUARD, TESTED DIRECTLY — because it cannot be reached through
    /// `publish`, and finding that out is worth more than the test I set out
    /// to write.
    ///
    /// The first version of this test built a membership row with no key and
    /// required `publish` to refuse. It did not: the sweep fills `messages`
    /// first, so by the time the membership rows are copied the parent has a
    /// key, and every state this crate can produce is repairable. The guard is
    /// therefore an assertion about the sweep rather than a branch the data can
    /// reach, and a test that pretended otherwise would have been asserting on
    /// a path that does not exist.
    ///
    /// So: the logic is checked here against a state built by hand, and that
    /// `publish` actually calls it is checked by `packaging/perturb-ingest.sh`,
    /// which removes the sweep and requires this refusal.
    #[test]
    fn the_guard_refuses_a_state_that_would_go_live_with_null_keys() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();

        let tx = s.conn().unchecked_transaction().unwrap();
        // Slot `a` is live and full, so the guard must pass on it...
        no_null_keys(&tx, Slot::A).expect("the guard fired on a fully populated slot");
        // ...and refuse on `b`, which nothing has filled.
        let e = no_null_keys(&tx, Slot::B).unwrap_err();
        match e {
            IngestError::WouldPublishNullKeys {
                messages,
                mailboxes,
            } => {
                assert_eq!((messages, mailboxes), (1, 1));
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(
            e.to_string().contains("reads as missing mail"),
            "the refusal must say why it matters: {e}"
        );
    }

    /// The state the guard was originally written to catch turns out to be
    /// repairable, and the repair is what should be asserted.
    #[test]
    fn a_membership_row_with_no_key_is_repaired_by_the_publish_not_refused() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        ing.ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();

        // The obvious wrong insert again, this time as the input to a publish.
        s.conn()
            .execute_batch(
                "INSERT INTO message_mailboxes (message_id, mailbox_id, sender_display,
                                                date_received)
                 SELECT id, 2, sender_display, date_received FROM messages;",
            )
            .unwrap();

        let collator = Collator::open("en-US").unwrap();
        let swept = publish(s.conn(), "en-US", "70.1", Slot::B, &collator, 0).unwrap();
        assert_eq!(swept, 3, "one message and two membership rows");
        assert_eq!(read_stamp(s.conn()).unwrap().unwrap().active_key, Slot::B);

        // ⚠ A publish repairs the slot it is publishing and NOT the other one,
        // which is right: the hand-inserted row was wrong in both slots, and
        // only one of them was going live. `verify` says so rather than
        // rounding it to "fine", and the leftover is in the slot nobody reads.
        assert_eq!(
            verify(s.conn()).unwrap(),
            vec![Violation::DenormalisationDrifted {
                column: "sender_sort_key_a",
                rows: 1
            }],
            "the published slot is what had to be repaired"
        );
        // The next recompute targets `a` and clears it.
        Ingestor::recompute(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        assert_eq!(verify(s.conn()).unwrap(), vec![]);
    }

    // --- the rest of the write ---------------------------------------------

    #[test]
    fn a_message_is_searchable_in_the_same_transaction_that_stored_it() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let ids = ing
            .ingest(s.conn(), &[msg(Some("Ada"), "a@e.example", &[1])], 0)
            .unwrap();

        let hit: i64 = s
            .conn()
            .query_row(
                "SELECT fm.message_id FROM messages_fts f
                   JOIN fts_map fm ON fm.rowid = f.rowid
                  WHERE messages_fts MATCH 'hello'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hit, ids[0], "the FTS row does not point at its message");
    }

    #[test]
    fn a_batch_is_one_transaction_and_a_bad_row_takes_the_whole_batch_with_it() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let mut bad = msg(Some("Bad"), "b@e.example", &[1]);
        bad.account_id = 999; // no such account
        let batch = vec![msg(Some("Good"), "g@e.example", &[1]), bad];

        assert!(ing.ingest(s.conn(), &batch, 0).is_err());
        let left: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "half a batch was committed");
    }

    #[test]
    fn parts_and_remote_ids_are_written_with_the_message() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let mut m = msg(Some("Ada"), "a@e.example", &[1]);
        m.remote_ids = vec![RemoteId {
            mailbox_id: 1,
            uid: Some(42),
            remote_id: None,
        }];
        m.parts = vec![Part {
            part_path: "1".into(),
            mime_type: "text/plain".into(),
            size_bytes: 12,
            ..Default::default()
        }];
        let ids = ing.ingest(s.conn(), &[m], 0).unwrap();

        let uid: i64 = s
            .conn()
            .query_row(
                "SELECT uid FROM message_remote_ids WHERE message_id = ?1",
                params![ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(uid, 42);
        let mime: String = s
            .conn()
            .query_row(
                "SELECT mime_type FROM message_parts WHERE message_id = ?1",
                params![ids[0]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mime, "text/plain");
    }

    #[test]
    fn a_slot_name_that_names_no_column_is_refused_rather_than_interpolated() {
        let (_d, s) = store();
        // Past the CHECK constraint, which is the only way to reach this.
        s.conn()
            .execute_batch(
                "PRAGMA writable_schema = ON;
                 INSERT INTO collation_state (id, locale, icu_version, active_key, updated_at)
                 VALUES (1, 'en-US', '70.1', 'a', 0);",
            )
            .unwrap();
        s.conn()
            .execute(
                "UPDATE collation_state SET active_key = 'c' WHERE id = 1",
                [],
            )
            .ok();
        // The CHECK held, so force it the only other way: rewrite the row via a
        // schema with the constraint removed is out of scope — instead assert
        // the parser itself, which is the thing under test.
        assert_eq!(Slot::parse("a"), Some(Slot::A));
        assert_eq!(Slot::parse("b"), Some(Slot::B));
        assert_eq!(Slot::parse("sender_sort_key_a"), None);
        assert_eq!(Slot::parse("a; DROP TABLE messages"), None);
    }

    // --- the bridge from lm-mime -------------------------------------------

    fn rfc822(from: &str, subject: &str, body: &str) -> Vec<u8> {
        format!(
            "From: {from}\r\n\
             To: Someone <someone@e.example>, \"Other, Person\" <other@e.example>\r\n\
             Subject: {subject}\r\n\
             Message-ID: <abc@e.example>\r\n\
             Date: Mon, 15 Jan 2024 09:30:00 +0000\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             {body}"
        )
        .into_bytes()
    }

    fn delivery() -> Delivery {
        Delivery {
            account_id: 1,
            mailbox_ids: vec![1],
            date_received: 1_800_000_000,
            remote_ids: vec![],
            thread_id: None,
            flags: 0,
            flag_colours: 0,
        }
    }

    fn bridge(raw: &[u8]) -> IngestMessage {
        let parsed = lm_mime::parse_message(raw, lm_mime::Limits::default());
        from_mime(raw, &parsed, delivery(), 1 << 20)
    }

    /// ⚠⚠ **THE FIRST END-TO-END RUN.** Until now nothing had taken RFC822 bytes
    /// and produced a row the list query can order. Every piece was tested
    /// against a fixture of its own: the parser against synthetic messages, the
    /// store against synthetic rows, the sort keys against a name list. This is
    /// the first check that the *seams* line up.
    #[test]
    fn raw_rfc822_bytes_reach_the_list_query_in_the_right_order() {
        let (_d, s) = store();
        Ingestor::publish_first_stamp(s.conn(), "en-US", "70.1", DEFAULT_CHUNK_ROWS, 0).unwrap();
        let ing = Ingestor::from_store(s.conn()).unwrap();

        // Deliberately out of alphabetical order on the wire.
        let batch: Vec<IngestMessage> = [
            ("Zeta Zulu <z@e.example>", "Re: [list] Third thing"),
            (
                "=?utf-8?Q?=C3=84rger?= Ackermann <a@e.example>",
                "AW: Second thing",
            ),
            ("anna@e.example", "First thing"),
        ]
        .iter()
        .map(|(from, subject)| bridge(&rfc822(from, subject, "hello from the body")))
        .collect();
        ing.ingest(s.conn(), &batch, 0).unwrap();

        // The invariants hold on rows that came from a parser rather than a
        // fixture — which is the thing this test exists to establish.
        assert_eq!(verify(s.conn()).unwrap(), vec![]);

        // And the list query orders them the way the collator says.
        let mut stmt = s
            .conn()
            .prepare(
                "SELECT sender_display FROM message_mailboxes
                  WHERE mailbox_id = 1
                  ORDER BY sender_sort_key_a, sender_display, message_id",
            )
            .unwrap();
        let order: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            order,
            ["anna@e.example", "Ärger Ackermann", "Zeta Zulu"],
            "the ordering did not survive the seam"
        );

        // Base subjects were normalised on the way in — `Re:`, `AW:` and the
        // list tag are gone, so threading has something to group on.
        let mut stmt = s
            .conn()
            .prepare("SELECT base_subject FROM messages ORDER BY id")
            .unwrap();
        let bases: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(bases, ["Third thing", "Second thing", "First thing"]);

        // And the body reached the search index.
        let hits: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'hello'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 3, "the parsed body never reached FTS");
    }

    /// ⚠ **THE SORTING-SECURITY PROPERTY.** `date_received` is the server's
    /// clock; `date_sent` is the sender's. Taking the header for both would let
    /// a sender decide where their mail lands in a date-ordered list, which is
    /// why 06 §3.2 makes one NOT NULL and the other nullable.
    #[test]
    fn date_received_comes_from_the_server_and_never_from_the_header() {
        let m = bridge(&rfc822("a@e.example", "x", "body"));
        assert_eq!(
            m.date_received, 1_800_000_000,
            "the header overrode the server"
        );
        assert_eq!(
            m.date_sent,
            Some(1_705_311_000),
            "the Date: header was lost"
        );
        assert_ne!(m.date_received, m.date_sent.unwrap());
    }

    /// A message whose `Date:` is missing or nonsense still stores, and sorts by
    /// the server's clock.
    #[test]
    fn an_absent_or_absurd_date_header_is_none_rather_than_a_guess() {
        for header in [
            "",
            "Date: not a date\r\n",
            "Date: 32 Xxx 9999 99:99 +9999\r\n",
        ] {
            let raw =
                format!("From: a@e.example\r\nSubject: x\r\n{header}\r\n\r\nbody").into_bytes();
            let m = bridge(&raw);
            assert_eq!(m.date_sent, None, "for {header:?}");
            assert_eq!(m.date_received, 1_800_000_000);
        }
    }

    /// 03 §272 again, this time across the seam: the parser keeps `name` and
    /// `addr` apart, the bridge does not collapse them, and `sender_display` is
    /// still the only place they meet.
    #[test]
    fn the_bridge_does_not_collapse_the_display_name_into_the_address() {
        let m = bridge(&rfc822("nameless@e.example", "x", "body"));
        assert_eq!(m.sender_name, None);
        assert_eq!(m.sender_addr.as_deref(), Some("nameless@e.example"));
        assert_eq!(
            sender_display(m.sender_name.as_deref(), m.sender_addr.as_deref()),
            "nameless@e.example"
        );

        let m = bridge(&rfc822("Ada <ada@e.example>", "x", "body"));
        assert_eq!(m.sender_name.as_deref(), Some("Ada"));
    }

    /// Address lists are JSON, and `name` is `null` — not `""` — when there was
    /// no display name. JSON is the last place that distinction could be lost.
    #[test]
    fn address_lists_are_json_with_null_rather_than_empty_names() {
        let m = bridge(&rfc822("a@e.example", "x", "body"));
        let to = m.to_addrs.expect("no To");
        assert!(to.contains("\"name\":\"Someone\""), "{to}");
        assert!(to.contains("\"addr\":\"other@e.example\""), "{to}");
        // The quoted name containing a comma survived as ONE recipient.
        assert!(to.contains("Other, Person"), "{to}");
        assert_eq!(
            to.matches("\"addr\"").count(),
            2,
            "a recipient was lost: {to}"
        );

        let raw = b"From: a@e.example\r\nTo: <bare@e.example>\r\nSubject: x\r\n\r\nbody";
        let m = bridge(raw);
        let to = m.to_addrs.expect("no To");
        assert!(
            to.contains("\"name\":null"),
            "an empty name is not null: {to}"
        );
    }

    /// ⚠⚠ **`message_parts.part_path` IS THE IMAP SECTION PATH — since
    /// 2026-08-19, and it was not before.**
    ///
    /// The column's comment in `0001_initial.sql` has always read *"IMAP part
    /// number"*. It was written from `lm_mime::Part::path`, which rooted every
    /// tree at `1` and numbered beneath it, so for a multipart message the
    /// store said `1.2` where the wire said `2`. They agreed only when the top
    /// level was NOT multipart, which is every case the old tests covered.
    ///
    /// The earlier version of this test pinned the WRONG behaviour on purpose,
    /// with a message telling whoever reconciled the two to come here — which
    /// is how this got written. It now pins the right one.
    ///
    /// ⚠ Stores written before the fix hold old-convention paths and **no SQL
    /// migration can repair them**: the correct value depends on each message's
    /// MIME structure, so it needs the raw source re-parsed. Nothing reads the
    /// column back yet, and re-syncing rewrites it. See 06 §3.2.
    ///
    /// The cross-crate check lives in `lm-sync`'s
    /// `the_stored_part_paths_are_the_sections_the_server_would_fetch`, which
    /// takes the same recorded messages through BOTH crates and requires the
    /// names to match.
    #[test]
    fn a_stored_part_path_is_the_imap_section_path() {
        let raw = multipart_with_base64();
        let m = bridge(&raw);
        let paths: Vec<&str> = m.parts.iter().map(|p| p.part_path.as_str()).collect();
        assert_eq!(
            paths,
            ["1", "2"],
            "a multipart top level is a container with no section; its \
             children are 1 and 2, which is what a server would fetch"
        );
    }

    /// The multipart above, with a base64 attachment, so the DECODED-bytes rule
    /// has something to be wrong about.
    fn multipart_with_base64() -> Vec<u8> {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"From: Ada <ada@e.example>\r\n");
        raw.extend_from_slice(b"Subject: With an attachment\r\n");
        raw.extend_from_slice(b"Content-Type: multipart/mixed; boundary=B\r\n\r\n");
        raw.extend_from_slice(b"--B\r\nContent-Type: text/plain\r\n\r\nplain body\r\n");
        raw.extend_from_slice(
            b"--B\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\n\
              Content-Transfer-Encoding: base64\r\n\r\naGkgdGhlcmU=\r\n",
        );
        raw.extend_from_slice(b"--B--\r\n");
        raw
    }

    fn blobs_in(dir: &TempDir) -> lm_blob::Blobs {
        lm_blob::Blobs::open(dir.path().join("blobs")).unwrap()
    }

    #[test]
    fn store_bodies_fills_every_part_and_the_raw_source() {
        let dir = TempDir::new().unwrap();
        let b = blobs_in(&dir);
        let raw = multipart_with_base64();
        let parsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let mut m = from_mime(&raw, &parsed, delivery(), 1 << 20);

        assert!(
            m.parts.iter().all(|p| p.blob_hash.is_none()) && m.raw_blob.is_none(),
            "from_mime must do no I/O"
        );

        store_bodies(&b, &raw, &parsed, &mut m, RawRetention::Retain, 1 << 20).unwrap();

        assert!(m.parts.iter().all(|p| p.blob_hash.is_some()));
        let raw_hash = m.raw_blob.clone().expect("raw not retained");
        assert_eq!(b.get(&raw_hash).unwrap(), raw, "raw_blob is not the source");
    }

    /// ⚠ 06 §1: "content-addressed by BLAKE3 of the **decoded** bytes."
    ///
    /// Hashing the still-encoded bytes passes every structural check — the
    /// column is populated, the file exists, the hash is a real BLAKE3 — and
    /// dedups base64 against base64, so one attachment sent base64 by one
    /// server and quoted-printable by another is stored twice with neither copy
    /// findable from the other. This asserts the CONTENT, which is the only
    /// thing that can tell the two apart.
    #[test]
    fn a_parts_blob_holds_its_decoded_bytes_not_its_encoded_ones() {
        let dir = TempDir::new().unwrap();
        let b = blobs_in(&dir);
        let raw = multipart_with_base64();
        let parsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let mut m = from_mime(&raw, &parsed, delivery(), 1 << 20);
        store_bodies(&b, &raw, &parsed, &mut m, RawRetention::Retain, 1 << 20).unwrap();

        let pdf = m
            .parts
            .iter()
            .find(|p| p.mime_type == "application/pdf")
            .expect("no pdf part");
        let bytes = b.get(pdf.blob_hash.as_deref().unwrap()).unwrap();
        assert_eq!(
            bytes, b"hi there",
            "the blob holds the base64 text, not what it decodes to"
        );

        let plain = m
            .parts
            .iter()
            .find(|p| p.mime_type == "text/plain")
            .expect("no plain part");
        assert_eq!(
            b.get(plain.blob_hash.as_deref().unwrap()).unwrap(),
            b"plain body"
        );
    }

    #[test]
    fn discarding_the_raw_source_leaves_raw_blob_null_and_stores_nothing_extra() {
        let dir = TempDir::new().unwrap();
        let b = blobs_in(&dir);
        let raw = multipart_with_base64();
        let parsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let mut m = from_mime(&raw, &parsed, delivery(), 1 << 20);
        store_bodies(&b, &raw, &parsed, &mut m, RawRetention::Discard, 1 << 20).unwrap();
        assert_eq!(m.raw_blob, None);
        assert!(
            !b.contains(&lm_blob::hash(&raw)),
            "the source was stored anyway"
        );
    }

    /// ⚠⚠ Blob hashes are matched to rows by `part_path`. A positional match
    /// that drifts gives every row a valid hash for somebody else's part —
    /// nothing is NULL, nothing errors, every body is wrong. This drives the
    /// mismatch directly and asserts it is refused.
    #[test]
    fn a_leaf_with_no_matching_row_is_refused_rather_than_misassigned() {
        let dir = TempDir::new().unwrap();
        let b = blobs_in(&dir);
        let raw = multipart_with_base64();
        let parsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let mut m = from_mime(&raw, &parsed, delivery(), 1 << 20);
        // Rename one row's path so the tree has a leaf the message cannot name.
        m.parts[1].part_path = "9.9".into();

        match store_bodies(&b, &raw, &parsed, &mut m, RawRetention::Retain, 1 << 20) {
            Err(IngestError::PartNotInMessage(p)) => assert_eq!(p, "2"),
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_same_attachment_in_two_messages_is_one_blob() {
        let dir = TempDir::new().unwrap();
        let b = blobs_in(&dir);
        let raw = multipart_with_base64();
        let parsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        for _ in 0..2 {
            let mut m = from_mime(&raw, &parsed, delivery(), 1 << 20);
            store_bodies(&b, &raw, &parsed, &mut m, RawRetention::Retain, 1 << 20).unwrap();
        }
        // Two parts + one raw source, stored twice = three distinct blobs.
        let n = std::fs::read_dir(b.root())
            .unwrap()
            .filter_map(|a| a.ok())
            .filter(|a| a.file_name() != "tmp")
            .count();
        assert!(n <= 3, "{n} fanout directories for three distinct blobs");
    }

    #[test]
    fn a_multipart_message_yields_parts_a_preview_and_an_attachment_flag() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"From: Ada <ada@e.example>\r\n");
        raw.extend_from_slice(b"Subject: With an attachment\r\n");
        raw.extend_from_slice(b"Content-Type: multipart/mixed; boundary=B\r\n\r\n");
        raw.extend_from_slice(b"--B\r\nContent-Type: text/html\r\n\r\n<p>html</p>\r\n");
        raw.extend_from_slice(
            b"--B\r\nContent-Type: text/plain\r\n\r\n  the   plain\r\n  body   here \r\n",
        );
        raw.extend_from_slice(
            b"--B\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\naGk=\r\n",
        );
        raw.extend_from_slice(b"--B--\r\n");

        let m = bridge(&raw);
        assert!(m.has_attachments);
        assert_eq!(
            m.parts.len(),
            3,
            "{:?}",
            m.parts.iter().map(|p| &p.part_path).collect::<Vec<_>>()
        );
        assert_eq!(m.parts[2].filename.as_deref(), Some("a.pdf"));
        assert_eq!(m.parts[2].mime_type, "application/pdf");
        // text/plain preferred over text/html, and whitespace collapsed.
        assert_eq!(m.preview.as_deref(), Some("the plain body here"));
        assert_eq!(m.body_state, "full");
    }

    /// A message that breached a limit is stored as `partial`, not as `full`.
    #[test]
    fn a_truncated_parse_is_recorded_as_partial() {
        let mut raw = b"From: a@e.example\r\nSubject: x\r\n".to_vec();
        for i in 0..2_000 {
            raw.extend_from_slice(format!("X-Pad-{i}: v\r\n").as_bytes());
        }
        raw.extend_from_slice(b"\r\nbody");
        let parsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let m = from_mime(&raw, &parsed, delivery(), 1 << 20);
        assert_eq!(m.body_state, "partial", "quirks = {}", parsed.quirks);
        assert_ne!(m.quirks, 0, "the quirks bitmask did not reach the row");
    }

    /// The quirks bitmask is the union of everything the parse recorded, so
    /// "why did this message parse strangely" is answerable from the row.
    #[test]
    fn parse_quirks_reach_the_stored_row() {
        let (_d, s) = store();
        let ing = Ingestor::from_store(s.conn()).unwrap();
        // Bare LF, a duplicate From, and an 8-bit subject.
        let raw = b"From: real@e.example\nFrom: spoof@e.example\nSubject: caf\xE9\n\nbody".to_vec();
        let m = bridge(&raw);
        ing.ingest(s.conn(), &[m], 0).unwrap();

        let stored: i64 = s
            .conn()
            .query_row("SELECT quirks FROM messages", [], |r| r.get(0))
            .unwrap();
        let q = lm_mime::Quirks(stored as u32);
        assert!(
            q.has(lm_mime::Quirks::BARE_LF),
            "no BARE_LF in the stored row; got {q}"
        );
        assert!(
            q.has(lm_mime::Quirks::DUPLICATE_SINGLETON),
            "no DUPLICATE_SINGLETON in the stored row; got {q}"
        );
        assert!(
            q.has(lm_mime::Quirks::EIGHT_BIT_HEADER),
            "no EIGHT_BIT_HEADER in the stored row; got {q}"
        );
    }

    // --- threading against the store ---------------------------------------

    /// A conversation, on the wire, with real `References`.
    fn conversation() -> Vec<Vec<u8>> {
        vec![
            b"From: Ada <ada@e.example>\r\nTo: Bob <bob@e.example>\r\n\
              Subject: Design review\r\nMessage-ID: <one@e.example>\r\n\
              Date: Mon, 15 Jan 2024 09:00:00 +0000\r\n\r\nfirst"
                .to_vec(),
            b"From: Bob <bob@e.example>\r\nTo: Ada <ada@e.example>\r\n\
              Subject: Re: Design review\r\nMessage-ID: <two@e.example>\r\n\
              In-Reply-To: <one@e.example>\r\nReferences: <one@e.example>\r\n\
              Date: Mon, 15 Jan 2024 10:00:00 +0000\r\n\r\nsecond"
                .to_vec(),
            b"From: Ada <ada@e.example>\r\nTo: Bob <bob@e.example>\r\n\
              Subject: Re: Design review\r\nMessage-ID: <three@e.example>\r\n\
              References: <one@e.example> <two@e.example>\r\n\
              Date: Mon, 15 Jan 2024 11:00:00 +0000\r\n\r\nthird"
                .to_vec(),
        ]
    }

    fn ingest_raw(s: &Store, raws: &[Vec<u8>], at: i64) -> Vec<i64> {
        let ing = Ingestor::from_store(s.conn()).unwrap();
        let batch: Vec<IngestMessage> = raws
            .iter()
            .enumerate()
            .map(|(i, raw)| {
                let parsed = lm_mime::parse_message(raw, lm_mime::Limits::default());
                from_mime(
                    raw,
                    &parsed,
                    Delivery {
                        account_id: 1,
                        mailbox_ids: vec![1],
                        date_received: at + i as i64 * 3_600,
                        remote_ids: vec![],
                        thread_id: None,
                        flags: 0,
                        flag_colours: 0,
                    },
                    1 << 20,
                )
            })
            .collect();
        ing.ingest(s.conn(), &batch, 0).unwrap()
    }

    fn thread_of(s: &Store, id: i64) -> Option<i64> {
        s.conn()
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn a_conversation_ingested_together_becomes_one_thread() {
        let (_d, s) = store();
        let ids = ingest_raw(&s, &conversation(), 1_700_000_000);
        assert_eq!(thread_messages(s.conn(), &ids).unwrap(), 1);

        let t = thread_of(&s, ids[0]).expect("no thread");
        assert_eq!(thread_of(&s, ids[1]), Some(t));
        assert_eq!(thread_of(&s, ids[2]), Some(t));

        let (root, count, subject, last): (i64, i64, String, i64) = s
            .conn()
            .query_row(
                "SELECT root_message_id, message_count, base_subject, last_date FROM threads",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(root, ids[0], "the root is not the oldest message");
        assert_eq!(count, 3);
        assert_eq!(
            subject, "Design review",
            "the base subject was not normalised"
        );
        assert_eq!(last, 1_700_000_000 + 2 * 3_600);

        let participants: String = s
            .conn()
            .query_row("SELECT participants FROM threads", [], |r| r.get(0))
            .unwrap();
        assert!(participants.contains("ada@e.example"), "{participants}");
        assert!(participants.contains("bob@e.example"), "{participants}");
    }

    /// ⚠⚠ **THE CASE THAT MAKES THE CLOSURE NECESSARY.** A reply arriving on its
    /// own must join the thread that is already stored. Threading only the new
    /// message would produce a second thread and split the conversation, and the
    /// user would see it as the reply going missing.
    #[test]
    fn a_reply_arriving_alone_joins_the_thread_already_stored() {
        let (_d, s) = store();
        let all = conversation();
        let first_two = ingest_raw(&s, &all[..2], 1_700_000_000);
        thread_messages(s.conn(), &first_two).unwrap();
        thread_of(&s, first_two[0]).expect("no thread");

        // The third message arrives later, by itself.
        let third = ingest_raw(&s, &all[2..], 1_700_100_000);
        thread_messages(s.conn(), &third).unwrap();

        assert_eq!(
            thread_of(&s, third[0]),
            thread_of(&s, first_two[0]),
            "the late reply started its own thread"
        );
        let threads: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM threads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(threads, 1, "re-threading left an orphan thread row");
        // The row was rewritten, not accumulated.
        let count: i64 = s
            .conn()
            .query_row("SELECT message_count FROM threads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 3);
        // ⚠ The rebuilt thread may reuse the old row id — SQLite assigns
        // max(rowid)+1 and the delete freed it. Not asserted either way: an id
        // is internal, and anything holding one across a re-thread was already
        // holding a thread that no longer exists.
    }

    /// ⚠ 04 §5 rule 3's gates, end to end: same subject, same week, nobody in
    /// common. "Re: Hi" from strangers must stay separate conversations.
    #[test]
    fn unrelated_messages_sharing_a_subject_do_not_merge_in_the_store() {
        let (_d, s) = store();
        let raws: Vec<Vec<u8>> = (0..5)
            .map(|i| {
                format!(
                    "From: Stranger{i} <s{i}@e.example>\r\nTo: me{i}@e.example\r\n\
                     Subject: Re: Hi\r\nMessage-ID: <m{i}@e.example>\r\n\
                     Date: Mon, 15 Jan 2024 09:00:00 +0000\r\n\r\nbody"
                )
                .into_bytes()
            })
            .collect();
        let ids = ingest_raw(&s, &raws, 1_700_000_000);
        assert_eq!(
            thread_messages(s.conn(), &ids).unwrap(),
            5,
            "the subject gate did not hold through the store"
        );
    }

    /// 0009's backfill and `split_refs` are two tokenisers for one string, in
    /// two languages. This is what holds them together.
    ///
    /// ⚠ It runs the migration's OWN backfill text — sliced out of the file at
    /// compile time, not retyped here. A copy of the statement in this test
    /// would pass forever while the shipped migration drifted, which is the
    /// failure this test exists to prevent.
    #[test]
    fn backfill_agrees_with_the_rust_tokeniser() {
        let (_d, s) = store();
        // Headers chosen for the ways a tokeniser can differ: folded across
        // lines, tab-separated, doubled spaces, no brackets at all, and the
        // comma-mangled form that neither tokeniser can rescue.
        let rows: &[(&str, Option<&str>, Option<&str>)] = &[
            (
                "a@e.example",
                Some("<r1@e.example> <r2@e.example>"),
                Some("r2@e.example"),
            ),
            ("b@e.example", Some("<r1@e.example>\t<r3@e.example>"), None),
            (
                "c@e.example",
                Some("<r4@e.example>  <r5@e.example>"),
                Some("<r4@e.example>"),
            ),
            ("d@e.example", Some("r6@e.example"), None),
            ("e@e.example", Some("<r7@e.example>,<r8@e.example>"), None),
            ("f@e.example", None, None),
        ];
        for (i, (mid, refs, irt)) in rows.iter().enumerate() {
            s.conn()
                .execute(
                    "INSERT INTO messages (id, account_id, message_id_hdr, references_hdr,
                                           in_reply_to, sender_display, body_state,
                                           date_received, created_at, updated_at)
                     VALUES (?1, 1, ?2, ?3, ?4, 'nobody@e.example', 'none', 0, 0, 0)",
                    params![i as i64 + 1, mid, refs, irt],
                )
                .unwrap();
        }
        // These rows were written behind the ingest path, so nothing populated
        // `message_refs` — which is exactly the state a store upgraded from
        // 0008 is in.
        s.conn().execute("DELETE FROM message_refs", []).unwrap();

        const MIG: &str = include_str!("../../lm-store/migrations/0009_message_refs.sql");
        let backfill = &MIG[MIG
            .find("INSERT OR IGNORE INTO message_refs")
            .expect("0009 no longer contains a backfill INSERT")..];
        s.conn().execute_batch(backfill).unwrap();

        for (i, (_, refs, irt)) in rows.iter().enumerate() {
            let id = i as i64 + 1;
            let mut stmt = s
                .conn()
                .prepare(
                    "SELECT ref_msgid FROM message_refs WHERE message_id = ?1 ORDER BY ref_msgid",
                )
                .unwrap();
            let from_sql: Vec<String> = stmt
                .query_map(params![id], |r| r.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let from_rust = split_refs(*refs, *irt);
            assert_eq!(
                from_sql, from_rust,
                "0009's backfill and split_refs disagree for message {id}"
            );
        }
    }

    /// The whole point of 0009: both halves of step 1 are answered by an index.
    ///
    /// ⚠ Asserted on the PLAN, not on a stopwatch. A timing assertion in a unit
    /// test is a flake; a plan that says `SCAN messages` is the defect itself,
    /// and it is what the old `LIKE '%id%'` produced by construction.
    #[test]
    fn step_one_is_index_served() {
        let (_d, s) = store();
        let ids = ingest_raw(&s, &conversation(), 1_700_000_000);
        let list = id_list(&ids);
        let sql = format!(
            "EXPLAIN QUERY PLAN
             SELECT m.id FROM messages m
              WHERE m.message_id_hdr IS NOT NULL
                AND m.message_id_hdr IN (
                    SELECT ref_msgid FROM message_refs WHERE message_id IN ({list}))
             UNION
             SELECT r.message_id FROM message_refs r
              WHERE r.ref_msgid IN (
                    SELECT message_id_hdr FROM messages
                     WHERE id IN ({list}) AND message_id_hdr IS NOT NULL)"
        );
        let mut stmt = s.conn().prepare(&sql).unwrap();
        let plan: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let joined = plan.join("\n");
        assert!(
            joined.contains("idx_msg_msgid"),
            "ours→theirs is not using messages(message_id_hdr):\n{joined}"
        );
        assert!(
            joined.contains("idx_message_refs_ref"),
            "theirs→ours is not using message_refs(ref_msgid):\n{joined}"
        );
        assert!(
            !joined.contains("SCAN messages"),
            "step 1 still scans the whole messages table -- the quadratic is back:\n{joined}"
        );
    }

    /// The graph is written by ingest, not only by the backfill.
    #[test]
    fn ingest_writes_the_references_graph() {
        let (_d, s) = store();
        let ids = ingest_raw(&s, &conversation(), 1_700_000_000);
        let third = ids[2];
        let mut stmt = s
            .conn()
            .prepare("SELECT ref_msgid FROM message_refs WHERE message_id = ?1 ORDER BY ref_msgid")
            .unwrap();
        let refs: Vec<String> = stmt
            .query_map(params![third], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(refs, vec!["one@e.example", "two@e.example"]);

        // 06 §5's sweep is a bare DELETE FROM messages; the cascade is what
        // stops a deleted message going on pulling ids into a closure.
        s.conn()
            .execute("DELETE FROM messages WHERE id = ?1", params![third])
            .unwrap();
        let left: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM message_refs WHERE message_id = ?1",
                params![third],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            left, 0,
            "ON DELETE CASCADE did not fire — is foreign_keys ON?"
        );
    }

    #[test]
    fn threading_an_empty_set_is_a_no_op() {
        let (_d, s) = store();
        assert_eq!(thread_messages(s.conn(), &[]).unwrap(), 0);
    }

    /// The summaries the store produces carry what the algorithm needs, and the
    /// angle brackets are gone — a `References` header full of `<id>` would
    /// match nothing against a stored `message_id_hdr` that has them stripped.
    #[test]
    fn summaries_unwrap_message_ids_and_collect_participants() {
        let (_d, s) = store();
        let ids = ingest_raw(&s, &conversation(), 1_700_000_000);
        let sums = summaries_for(s.conn(), &ids).unwrap();
        assert_eq!(sums.len(), 3);
        assert_eq!(sums[2].message_id.as_deref(), Some("three@e.example"));
        assert_eq!(
            sums[2].references,
            ["one@e.example", "two@e.example"],
            "angle brackets survived into the reference list"
        );
        assert!(sums[1].participants.contains(&"ada@e.example".to_string()));
        assert!(sums[1].participants.contains(&"bob@e.example".to_string()));
    }

    #[test]
    fn slots_are_their_own_opposite_twice_over() {
        assert_eq!(Slot::A.other(), Slot::B);
        assert_eq!(Slot::B.other().other(), Slot::B);
    }
}

// ---------------------------------------------------------------------------
// The bridge from `lm-mime`
// ---------------------------------------------------------------------------

/// What the **server** said, as opposed to what the message says.
///
/// ⚠ **Every field here is required, and that is the point.** None of it can be
/// derived from the message bytes, and all of it has a plausible-looking default
/// that would be silently wrong:
///
/// - `date_received` is `INTERNALDATE`/`receivedAt`. Falling back to the `Date:`
///   header would let a sender decide where their mail sorts, which is why
///   06 §3.2 makes `date_received` NOT NULL and `date_sent` nullable.
/// - `mailbox_ids` is where the server says it is. A message is not in a mailbox
///   because of anything in its headers.
/// - `flags` are server state — `\Seen` belongs to the account, not the mail.
///
/// Making them parameters rather than `Default` fields is the same discipline as
/// `sender_display` being NOT NULL: the thing that cannot be inferred must be
/// supplied, or the type will not build.
#[derive(Debug, Clone)]
pub struct Delivery {
    pub account_id: i64,
    pub mailbox_ids: Vec<i64>,
    /// INTERNALDATE / `receivedAt`, epoch seconds. **Never** the `Date:` header.
    pub date_received: i64,
    pub remote_ids: Vec<RemoteId>,
    /// From `X-GM-THRID` / JMAP `threadId` when the server is authoritative
    /// (04 §5 rule 4), otherwise `None` and local threading decides.
    pub thread_id: Option<i64>,
    pub flags: i64,
    pub flag_colours: i64,
}

/// How much of the message this row represents — 06 §3.2's `body_state`.
fn body_state_for(quirks: lm_mime::Quirks) -> &'static str {
    // A limit fired, so what was stored is not the whole message.
    const TRUNCATING: u32 = lm_mime::Quirks::HEADER_COUNT_LIMIT
        | lm_mime::Quirks::HEADER_LENGTH_LIMIT
        | lm_mime::Quirks::HEADER_BLOCK_LIMIT
        | lm_mime::Quirks::PART_COUNT_LIMIT
        | lm_mime::Quirks::DEPTH_LIMIT
        | lm_mime::Quirks::DECODED_SIZE_LIMIT;
    if quirks.0 & TRUNCATING != 0 {
        "partial"
    } else {
        "full"
    }
}

/// Serialises an address list the way 06 §3.2 stores it: a JSON array of
/// `{name, addr}`.
///
/// ⚠ `name` is `null` rather than `""` when the header carried no display name.
/// 03 §272 makes that distinction a security fact, and JSON is the last place it
/// could be quietly lost on the way to the database.
fn addresses_json(addrs: &[lm_mime::Address]) -> Option<String> {
    if addrs.is_empty() {
        return None;
    }
    let v: Vec<serde_json::Value> = addrs
        .iter()
        .map(|a| {
            serde_json::json!({
                "name": a.name,
                "addr": a.addr,
            })
        })
        .collect();
    serde_json::to_string(&v).ok()
}

/// Renders a stored `{name, addr}` JSON array as the text the search index
/// holds — the same shape `sender` has always been given.
///
/// ⚠⚠ **THE INDEX USED TO BE GIVEN THE JSON ITSELF, AND `unicode61` DOES NOT
/// KNOW IT IS JSON.** It drops the punctuation and keeps the words, so the keys
/// became searchable tokens: every message with any recipient matched
/// `to:name` and `to:addr`, and every message whose recipient had no display
/// name matched `to:null`. Measured against a two-row index, not reasoned —
/// migration 0006 records the numbers.
///
/// ❗ The `null` case is the one that matters beyond noise. 03 §272 makes
/// *"was there a display name at all?"* a security fact about a message, and
/// the old column published it as a common surname.
///
/// ⚠ This renders from the STORED JSON rather than from a second field on
/// [`IngestMessage`]. A second field would have to be filled by every caller
/// that fills `to_addrs`, and the caller that forgot it would produce a message
/// that is stored, listed, threaded — and invisible to search.
///
/// ⚠ Unparseable input is indexed VERBATIM rather than dropped. A caller that
/// sets `to_addrs` to something that is not the documented JSON is already
/// wrong, but indexing nothing would make its mail unfindable, which is the
/// worse of the two failures.
/// The `sender` column of `messages_fts`.
///
/// ⚠ Display name AND address, space-joined — searching `from:alex` has to
/// match both "Alex Rivera" and "alex@example.test", and 04 §6.1 gives this
/// one column a ×3 weight covering both.
pub fn sender_fts(display: &str, addr: Option<&str>) -> String {
    format!("{display} {}", addr.unwrap_or_default())
}

/// The `to_addrs` / `cc_addrs` column of `messages_fts`, from the JSON column.
///
/// ⚠⚠ PUBLIC SINCE 2026-08-26 BECAUSE 04 §172'S QUEUE REWRITES THE FTS ROW.
/// A contentless row cannot be part-updated, so adding attachment text means
/// re-inserting all six columns — and a SECOND derivation of these strings
/// would be a second answer to "what does this message match", diverging
/// silently the first time either changed. There is one derivation and this
/// is it.
///
/// ❗ This row is nonetheless CONSTRUCTED IN FIVE PLACES — here, `lm-app`'s
/// sync engine, `lm-sync::reconcile`, `lm-store::retention` and `lm-store`
/// itself — which is the same "five homes for one idea" this tree complains
/// about for 06 §3.2's flag bitfield. Exposing the derivation stops the queue
/// becoming a sixth; it does not fix the other four, and that is worth a
/// separate pass rather than a silent one folded into a feature.
pub fn addresses_fts(json: Option<&str>) -> String {
    let Some(raw) = json else {
        return String::new();
    };
    let Ok(addrs) = serde_json::from_str::<Vec<serde_json::Value>>(raw) else {
        return raw.to_string();
    };
    let mut out = String::new();
    let mut push = |s: &str| {
        if s.is_empty() {
            return;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(s);
    };
    for a in &addrs {
        let name = a.get("name").and_then(|v| v.as_str());
        let addr = a.get("addr").and_then(|v| v.as_str()).unwrap_or_default();
        // ⚠ The same collapse `sender` uses, so To and Cc are searchable by the
        // name a user actually saw. 03 §272's distinction is preserved because
        // this is an INDEX, not a stored field — nothing reads it back.
        let display = sender_display(name, Some(addr));
        push(&display);
        // ⚠ Only when it is not what `display` just fell back to. With no
        // display name the two are the same string, and writing it twice
        // inflates its term frequency for no reason.
        if addr != display {
            push(addr);
        }
    }
    out
}

fn header_text(msg: &lm_mime::Message, name: &str) -> Option<String> {
    msg.headers.decoded(name).map(|(t, _)| t.trim().to_string())
}

fn addresses_of(msg: &lm_mime::Message, name: &str) -> Vec<lm_mime::Address> {
    msg.headers
        .get(name)
        .map(|h| lm_mime::parse_address_list(&h.value).0)
        .unwrap_or_default()
}

/// Builds an [`IngestMessage`] from a parsed message plus what the server said.
///
/// ⚠ **`quirks` is the union of everything the parse recorded**, including the
/// charset and address quirks, because 06 §3.2's column exists so that *"why did
/// this message parse strangely"* is answerable from the stored row rather than
/// from mail the user may have deleted.
///
/// ⚠ `raw` must be the same bytes that produced `msg` — the MIME tree stores
/// **offsets into it**, so a different buffer would decode a different message
/// without failing.
pub fn from_mime(
    raw: &[u8],
    msg: &lm_mime::Message,
    delivery: Delivery,
    decode_budget: usize,
) -> IngestMessage {
    let mut quirks = msg.quirks;

    let from = addresses_of(msg, "from");
    let first = from.first().cloned().unwrap_or_default();

    let subject = header_text(msg, "subject");
    let base = subject.as_deref().map(lm_mime::base_subject);

    // The body the list preview and the search index come from.
    let mut budget = decode_budget;
    let (body_text, fts) = match msg.text_part() {
        Some(part) => {
            let (decoded, q) = msg.part_text(raw, part, &mut budget);
            quirks.0 |= q.0;
            (Some(decoded.text.clone()), Some(decoded.text))
        }
        None => (None, None),
    };

    let parts = msg
        .leaves()
        .into_iter()
        .map(|p| Part {
            part_path: p.path.clone(),
            mime_type: p.content_type.full(),
            charset: p.content_type.param("charset").map(str::to_string),
            encoding: Some(format!("{:?}", p.encoding).to_ascii_lowercase()),
            filename: p.filename.clone(),
            content_id: p.content_id.clone(),
            disposition: p.disposition.clone(),
            size_bytes: (p.body.1.saturating_sub(p.body.0)) as i64,
            blob_hash: None,
        })
        .collect();

    IngestMessage {
        account_id: delivery.account_id,
        thread_id: delivery.thread_id,
        message_id_hdr: header_text(msg, "message-id")
            .map(|s| s.trim_matches(['<', '>']).to_string()),
        in_reply_to: header_text(msg, "in-reply-to")
            .map(|s| s.trim_matches(['<', '>']).to_string()),
        references_hdr: header_text(msg, "references"),
        subject,
        base_subject: base,
        // ⚠ Faithful to the header. 03 §272: "was there a display name at all?"
        // is a security fact, and `sender_display` is the only place the two
        // collapse.
        sender_name: first.name,
        sender_addr: first.addr,
        to_addrs: addresses_json(&addresses_of(msg, "to")),
        cc_addrs: addresses_json(&addresses_of(msg, "cc")),
        bcc_addrs: addresses_json(&addresses_of(msg, "bcc")),
        reply_to_addrs: addresses_json(&addresses_of(msg, "reply-to")),
        // ⚠ The sender's clock, and it is allowed to be absent or absurd.
        date_sent: msg
            .headers
            .get("date")
            .and_then(|h| lm_mime::parse_date(&h.value)),
        date_received: delivery.date_received,
        size_bytes: raw.len() as i64,
        flags: delivery.flags,
        flag_colours: delivery.flag_colours,
        has_attachments: msg.has_attachments(),
        preview: body_text.as_deref().map(|t| lm_mime::preview(t, 200)),
        // No I/O here. `store_bodies` fills this and every `Part::blob_hash`.
        raw_blob: None,
        body_state: body_state_for(quirks).to_string(),
        quirks: i64::from(quirks.0),
        mailbox_ids: delivery.mailbox_ids,
        remote_ids: delivery.remote_ids,
        parts,
        fts_body: fts,
    }
}

/// The `fts_body` derivation, from a part's ALREADY-transfer-decoded bytes.
///
/// ⚠⚠ **LIVES NEXT TO [`from_mime`] ON PURPOSE.** `from_mime` derives
/// `fts_body` as `part_text` = `decode_body` (transfer decoding) **then**
/// `decode_text` (charset → UTF-8). The blob store holds the output of
/// `decode_body` — 06 §1 content-addresses the DECODED bytes — so recovering a
/// body from a blob is only the second half. Putting that half here, beside the
/// whole, is what stops the two derivations drifting: a message reindexed later
/// must match different searches than the same message indexed at delivery only
/// if this file changes, not because two crates disagreed.
///
/// ⚠ `decode_text` ONLY. Running `decode_body` again on blob bytes would mangle
/// text that is no longer base64 or quoted-printable.
///
/// ⚠ `Content-Language` is not stored per part, so it is `None` here where
/// `part_text` passes the header. It is a tiebreak inside `decode_text`'s
/// charset heuristics, so an ambiguously-charsetted message that declared a
/// language can recover text differing from its original indexing. Named
/// because it cannot be fixed without a schema change.
pub fn fts_body_from_decoded(decoded_bytes: &[u8], charset: Option<&str>) -> String {
    lm_mime::decode_text(decoded_bytes, charset, None).0.text
}

// ---------------------------------------------------------------------------
// Bodies — 06 §1, the step between `from_mime` and `insert`
// ---------------------------------------------------------------------------

/// Whether to keep the full RFC822 source alongside the decoded parts.
///
/// 06 §3.2 makes `raw_blob` conditional — *"if retained"* — so this is a
/// decision a call site takes explicitly rather than a default that quietly
/// doubles what is on disk.
///
/// ⚠ It is not free and it is not redundant. Retaining costs roughly a second
/// copy of every message (the raw source plus its decoded parts), and it buys
/// the only thing a re-serialised message can never buy: **S/MIME and PGP
/// signatures verify over the exact original bytes**, so a client that keeps
/// only decoded parts can never check a signature it has already stored. With
/// no transport in the app there is also nowhere to re-fetch from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawRetention {
    Retain,
    Discard,
}

/// Writes every leaf's decoded bytes to the blob store and fills in the hashes.
///
/// This runs **before** [`Ingestor::ingest`], and the ordering is the whole
/// design: a blob on disk with no row is garbage the 24-hour sweep collects,
/// while a row naming a blob that was never written is a body that cannot be
/// rendered and no error anywhere. 06 §1's sweep delay exists to make the first
/// of those safe.
///
/// ⚠ `raw` must be the same bytes that produced `msg` — the tree stores offsets
/// into it. The same warning as [`from_mime`], and it matters more here,
/// because a wrong buffer produces a blob that hashes correctly and contains
/// somebody else's message.
///
/// ⚠⚠ Leaves are matched to rows by `part_path`, never by position. Both walks
/// come from `msg.leaves()` today and so are trivially in step — which is
/// exactly why the coupling is worth making explicit now rather than after a
/// caller builds `parts` some other way. A positional match that drifts assigns
/// each blob to the wrong part: every hash is valid, every row is populated,
/// and every body is somebody else's.
pub fn store_bodies(
    blobs: &lm_blob::Blobs,
    raw: &[u8],
    msg: &lm_mime::Message,
    out: &mut IngestMessage,
    retain: RawRetention,
    decode_budget: usize,
) -> Result<(), IngestError> {
    let mut budget = decode_budget;
    for leaf in msg.leaves() {
        let (bytes, _quirks) = lm_mime::decode_body(raw, leaf, &mut budget);
        // ⚠ 06 §1: "content-addressed by BLAKE3 of the DECODED bytes." Hashing
        // the still-encoded bytes would dedup base64 blobs against base64
        // blobs, so the same attachment sent base64 by one server and
        // quoted-printable by another would be stored twice — and neither copy
        // would be findable from the other.
        let hash = blobs.put(&bytes).map_err(IngestError::Blob)?;
        let row = out
            .parts
            .iter_mut()
            .find(|p| p.part_path == leaf.path)
            .ok_or_else(|| IngestError::PartNotInMessage(leaf.path.clone()))?;
        row.blob_hash = Some(hash);
    }
    if retain == RawRetention::Retain {
        out.raw_blob = Some(blobs.put(raw).map_err(IngestError::Blob)?);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Threading — 04 §5, given a store
// ---------------------------------------------------------------------------

/// Loads what [`lm_thread::thread`] needs for a set of messages.
///
/// ⚠ `remote_thread_id` is always `None` here: 06 §3.2 has no per-message column
/// for it — `threads.remote_thread_id` is the only place it lives — so a server
/// that is authoritative (04 §5 rule 4) has to supply it through
/// [`thread_messages_with`] rather than through the store.
pub fn summaries_for(
    conn: &Connection,
    ids: &[i64],
) -> Result<Vec<lm_thread::Summary>, IngestError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let list = id_list(ids);
    let mut stmt = conn.prepare(&format!(
        "SELECT id, message_id_hdr, references_hdr, in_reply_to, base_subject,
                date_received, sender_addr, to_addrs, cc_addrs
           FROM messages WHERE id IN ({list}) ORDER BY id"
    ))?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Option<String>>(8)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (id, mid, refs, irt, base, date, from, to, cc) = row?;
        let mut participants = Vec::new();
        if let Some(f) = from {
            participants.push(f.to_ascii_lowercase());
        }
        for json in [to, cc].into_iter().flatten() {
            participants.extend(addrs_from_json(&json));
        }
        participants.sort();
        participants.dedup();
        out.push(lm_thread::Summary {
            id,
            message_id: mid,
            references: refs.as_deref().map(split_msgid_list).unwrap_or_default(),
            in_reply_to: irt.map(|s| unwrap_msgid(&s)),
            base_subject: base,
            date,
            participants,
            remote_thread_id: None,
        });
    }
    Ok(out)
}

/// The stored form of a `Message-ID` — angle brackets removed.
///
/// ⚠⚠ **PUBLIC AS OF 2026-08-20 SO THERE IS EXACTLY ONE OF IT.** `messages.
/// message_id_hdr` holds the UNWRAPPED form, and `lm-imap`'s envelope carries
/// the wire form WITH brackets. `lm_sync::reset` compares the two, and it wrote
/// its own `trim_matches` first — which matched nothing, because the two forms
/// differ by two characters. Its own test caught it; a second copy of this
/// function is how that becomes permanent instead.
pub fn unwrap_msgid(s: &str) -> String {
    s.trim().trim_matches(['<', '>']).to_string()
}

/// A `References`-style header split into stored `Message-ID` form.
///
/// ⚠ This is the tokenisation `lm_thread` has always threaded by —
/// `summaries_for` wrote it inline — and as of migration 0009 it is also what
/// decides the contents of `message_refs`, i.e. who lands in a threading
/// closure. Having one function rather than two copies is the point: the
/// closure and the threader now agree by construction instead of by
/// coincidence, and the closure's old `LIKE '%id%'` agreed with neither.
pub fn split_msgid_list(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(unwrap_msgid)
        .filter(|t| !t.is_empty())
        .collect()
}

/// Every `Message-ID` a message refers to — `References` and `In-Reply-To`
/// together, sorted and deduped. The sole source of `message_refs` rows.
///
/// ⚠ 0009's SQL backfill performs the same split for messages that were already
/// stored, and `backfill_agrees_with_the_rust_tokeniser` holds the two
/// together. Change one and that test fails rather than threading quietly
/// changing shape.
pub fn split_refs(references_hdr: Option<&str>, in_reply_to: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = references_hdr.map(split_msgid_list).unwrap_or_default();
    if let Some(irt) = in_reply_to {
        out.extend(split_msgid_list(irt));
    }
    out.sort();
    out.dedup();
    out
}

fn addrs_from_json(json: &str) -> Vec<String> {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|e| e.get("addr")?.as_str().map(|s| s.to_ascii_lowercase()))
        .collect()
}

/// `ids` rendered for an `IN (...)` clause.
///
/// Safe because every element is an `i64` that came out of the database — there
/// is no string to escape. A `Vec<i64>` cannot be parameterised in SQLite
/// without `carray`, and the alternative is a statement rebuilt per length.
fn id_list(ids: &[i64]) -> String {
    ids.iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// Everything that must be re-threaded together with `ids`.
///
/// ⚠ **Threading a subset splits threads.** A message arriving alone that
/// references an existing conversation has to be threaded *with* that whole
/// conversation, or the result is two threads where there was one. So the set is
/// expanded in two steps:
///
/// 1. **one reference hop** — any stored message whose `Message-ID` appears in
///    one of our `References`/`In-Reply-To`, or whose own references name one of
///    ours;
/// 2. **the thread closure** of everything so far — every message already
///    sharing a `thread_id` with any of them.
///
/// One hop is enough because step 2 then pulls in the rest of that thread.
pub fn threading_closure(conn: &Connection, ids: &[i64]) -> Result<Vec<i64>, IngestError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let list = id_list(ids);
    let mut set: Vec<i64> = ids.to_vec();

    // Step 1, both directions — through 0009's `message_refs`.
    //
    // ⚠⚠ THIS WAS THE QUADRATIC. It read
    //   `LIKE '%' || m.message_id_hdr || '%'` against every stored message,
    // once per pass with the whole pass in the `IN` list: a substring search
    // with a leading wildcard, which no index can serve. Measured at **85.7% of
    // ingest at N=5000**, exponent 2.16
    // (docs/spike/closure-query-2026-08-30-s26-allids.log).
    //
    // Both halves below are now equality lookups an index answers:
    //   · ours→theirs uses `idx_msg_msgid` on `messages(message_id_hdr)`;
    //   · theirs→ours uses `idx_message_refs_ref` on `message_refs(ref_msgid)`.
    //
    // ⚠ Written as two `IN` sub-selects rather than joins ON PURPOSE. A join
    // leaves the planner free to drive from `message_refs` and scan it; this
    // shape names the index-servable direction for each half. The plan is
    // asserted by a test rather than trusted — `step_one_is_index_served`.
    let mut stmt = conn.prepare(&format!(
        "SELECT m.id FROM messages m
          WHERE m.message_id_hdr IS NOT NULL
            AND m.message_id_hdr IN (
                SELECT ref_msgid FROM message_refs WHERE message_id IN ({list}))
         UNION
         SELECT r.message_id FROM message_refs r
          WHERE r.ref_msgid IN (
                SELECT message_id_hdr FROM messages
                 WHERE id IN ({list}) AND message_id_hdr IS NOT NULL)"
    ))?;
    let hop: Vec<i64> = stmt
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<Result<_, _>>()?;
    set.extend(hop);
    set.sort();
    set.dedup();

    // Step 2.
    let list = id_list(&set);
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM messages WHERE thread_id IN
           (SELECT thread_id FROM messages WHERE id IN ({list}) AND thread_id IS NOT NULL)"
    ))?;
    let closure: Vec<i64> = stmt
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<Result<_, _>>()?;
    set.extend(closure);
    set.sort();
    set.dedup();
    Ok(set)
}

/// Threads the closure of `ids` and writes `threads` rows and
/// `messages.thread_id`.
///
/// Returns the number of threads written.
pub fn thread_messages(conn: &Connection, ids: &[i64]) -> Result<usize, IngestError> {
    let closure = threading_closure(conn, ids)?;
    let summaries = summaries_for(conn, &closure)?;
    thread_messages_with(conn, &closure, summaries)
}

/// The same, with the summaries supplied — for a sync engine that knows the
/// server's thread ids (04 §5 rule 4) and can fill `remote_thread_id`.
pub fn thread_messages_with(
    conn: &Connection,
    closure: &[i64],
    summaries: Vec<lm_thread::Summary>,
) -> Result<usize, IngestError> {
    if summaries.is_empty() {
        return Ok(0);
    }
    let threads = lm_thread::thread(&summaries);
    let tx = Scope::open(conn)?;

    // ⚠ The old thread rows go, and the ORDER of these three statements is the
    // whole difficulty. `messages.thread_id` is a plain `REFERENCES threads(id)`
    // with no `ON DELETE`, and `lm-store` sets *and verifies* `foreign_keys=ON`
    // — so deleting a thread while a message still points at it fails with
    // SQLITE_CONSTRAINT_FOREIGNKEY. The first version of this function deleted
    // first and only ever ran against messages that had no thread yet, so it
    // passed its own test and failed the moment anything was re-threaded.
    //
    // ⚠⚠ And the foreign key is doing real work here rather than being an
    // obstacle: step 3 is only safe because the closure contains **every**
    // message of every thread it touches. If it did not, some message outside
    // would still reference a deleted thread — and the FK is what would refuse,
    // loudly, instead of leaving a dangling id.
    let list = id_list(closure);
    let old_threads: Vec<i64> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT DISTINCT thread_id FROM messages
              WHERE id IN ({list}) AND thread_id IS NOT NULL"
        ))?;
        let found: Vec<i64> = stmt
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<Result<_, _>>()?;
        found
    };
    tx.execute(
        &format!("UPDATE messages SET thread_id = NULL WHERE id IN ({list})"),
        [],
    )?;
    if !old_threads.is_empty() {
        tx.execute(
            &format!(
                "DELETE FROM threads WHERE id IN ({})",
                id_list(&old_threads)
            ),
            [],
        )?;
    }

    for t in &threads {
        let members = id_list(&t.members);
        let (unread, flagged): (i64, i64) = tx.query_row(
            &format!(
                "SELECT sum(CASE WHEN (flags & 1) = 0 THEN 1 ELSE 0 END),
                        max(CASE WHEN flag_colours != 0 THEN 1 ELSE 0 END)
                   FROM messages WHERE id IN ({members})"
            ),
            [],
            |r| Ok((r.get(0).unwrap_or(0), r.get(1).unwrap_or(0))),
        )?;
        tx.execute(
            "INSERT INTO threads
               (root_message_id, base_subject, remote_thread_id, message_count,
                unread_count, has_flagged, participants, last_date)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                t.root,
                t.base_subject,
                t.remote_thread_id,
                t.members.len() as i64,
                unread,
                flagged,
                serde_json::to_string(&t.participants).unwrap_or_else(|_| "[]".into()),
                t.last_date,
            ],
        )?;
        let thread_id = tx.last_insert_rowid();
        tx.execute(
            &format!("UPDATE messages SET thread_id = ?1 WHERE id IN ({members})"),
            params![thread_id],
        )?;
    }
    tx.commit()?;
    Ok(threads.len())
}
