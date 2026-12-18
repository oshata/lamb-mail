//! `--seed-from` — put real mail in the store without a transport.
//!
//! ⚠ **A developer affordance, not a demo mode**, and the difference is
//! enforced rather than asserted: it takes an explicit path on the command
//! line, it refuses a store that already holds messages, and it exits instead
//! of starting the UI. There is no way to reach it by launching the app.
//!
//! # Why this exists
//!
//! Everything below the sync engine works and is tested, and the UI now reads
//! the real store — so the app renders an empty list, an empty sidebar and an
//! empty reading pane, correctly, because there is no mail. The transport is
//! what will fix that properly. Until then, this replays a **committed
//! recording of a real Dovecot** through the real path —
//! `lm_imap::Session::sync_mailbox` → `lm_sync::apply` → the store — so the UI
//! work can be verified against real rows instead of against emptiness.
//!
//! ⚠ The rows it writes are as real as any: parsed by `lm-mime`, ingested by
//! `lm-ingest`, threaded by `lm-thread`, ordered by ICU sort keys. What is
//! synthetic is the *conversation*, and only in the sense that it was recorded
//! earlier rather than happening now.

use std::path::Path;

/// What the seed did, for the caller to print.
pub struct Seeded {
    pub messages: usize,
    /// Blobs on disk afterwards — 06 §1. Reported because "3 messages seeded"
    /// with no bodies behind them is the outcome this wiring exists to make
    /// impossible, and a count is how the caller can tell.
    pub blobs: usize,
    pub skipped: usize,
    pub threads: usize,
    pub mailbox: String,
}

/// ⚠ `store_path` names the database; the blob directory is its sibling, per
/// 06 §1's layout. Derived here rather than passed, because the two have to
/// agree and a caller free to disagree is a caller that eventually will.
pub fn run(transcript: &Path, store_path: &Path) -> Result<Seeded, String> {
    let blobs = lm_blob::Blobs::open(
        store_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("blobs"),
    )
    .map_err(|e| format!("blob store: {e}"))?;
    let bytes = std::fs::read(transcript)
        .map_err(|e| format!("cannot read {}: {e}", transcript.display()))?;
    let t = lm_imap::Transcript::parse(&bytes);
    if t.runs.is_empty() {
        return Err("that file is not a dialogue transcript".into());
    }

    let store = lm_store::Store::open(store_path).map_err(|e| format!("store: {e}"))?;
    let conn = store.conn();

    // ⚠ REFUSE rather than merge. This writes with no upsert — `lm-ingest` has
    // none, deliberately, because re-sync semantics need `message_remote_ids`
    // to mean something across passes — so running it twice would duplicate
    // every message, and running it over real mail would interleave recorded
    // messages with the user's.
    let existing: i64 = conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .map_err(|e| format!("counting messages: {e}"))?;
    if existing != 0 {
        return Err(format!(
            "the store already holds {existing} messages; refusing to seed over them"
        ));
    }

    // An account and a mailbox for the messages to belong to. `INSERT OR
    // IGNORE` so a store seeded, emptied and seeded again still works.
    conn.execute_batch(
        "INSERT OR IGNORE INTO accounts
           (id, uuid, display_name, email, kind, protocol_config, secret_handle,
            sync_policy, state, created_at, updated_at)
         VALUES (1, 'seed-1', 'Recorded', 'test@example.test', 'imap', '{}',
                 'seed:none', '{}', '{}', 0, 0);
         INSERT OR IGNORE INTO mailboxes
           (id, account_id, name, path, role, role_source, delimiter)
         VALUES (1, 1, 'INBOX', 'INBOX', 'inbox', 'special-use', '/');",
    )
    .map_err(|e| format!("account/mailbox: {e}"))?;

    // Replay the recording through the real client.
    let server = lm_imap::ReplayServer::new(&t);
    let (r, w) = server.split();
    let mut session = lm_imap::Session::connect(r, w).map_err(|e| format!("greeting: {e}"))?;
    session
        .login("test", "testpass")
        .map_err(|e| format!("login: {e}"))?;
    session
        .enable(&["QRESYNC"])
        .map_err(|e| format!("enable: {e}"))?;
    let pass = session
        .sync_mailbox(
            "INBOX",
            None,
            lm_imap::FetchLimits::default(),
            lm_imap::DeletionCheck::Volunteered,
        )
        .map_err(|e| format!("sync: {e}"))?;
    session.logout();

    // ⚠ A divergence means the recording does not match what this client now
    // sends, so the pass is not what the recording describes. Better to refuse
    // than to seed a partial mailbox.
    if let Some(d) = server.divergence() {
        return Err(format!("the recording diverged from this client: {d}"));
    }

    let now = pass
        .summaries
        .iter()
        .filter_map(|m| m.internal_date.as_deref())
        .filter_map(lm_sync::parse_internaldate)
        .max()
        .unwrap_or(0);

    let applied = lm_sync::apply(
        conn,
        &blobs,
        1,
        1,
        &pass,
        now,
        lm_sync::reset::Dedupe::Never,
    )
    .map_err(|e| format!("apply: {e}"))?;

    let blob_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM (
               SELECT blob_hash FROM message_parts WHERE blob_hash IS NOT NULL
               UNION
               SELECT raw_blob FROM messages WHERE raw_blob IS NOT NULL)",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("counting blobs: {e}"))?;

    Ok(Seeded {
        messages: applied.message_ids.len(),
        blobs: blob_count as usize,
        skipped: applied.skipped.len(),
        threads: applied.threads_written,
        mailbox: "INBOX".into(),
    })
}
