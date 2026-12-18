//! Is (d)'s reindex path POSSIBLE? Measure it, do not reason about it.
//!
//! # The claim under test
//!
//! `migrations/0008_fts_body.sql` marks every pre-0008 row `'blocked'` and says
//! *"their body text is unrecoverable"*. That is written from inside a SQL
//! migration, which cannot reach the blob store — so it may be true THERE and
//! false for an application-level reindex.
//!
//! `message_parts` (with `blob_hash`) dates from migration **0001**, so a
//! pre-0008 store already has its parts' DECODED bytes on disk. If the body
//! text can be read back from them, a reindex is possible and 0008's comment
//! is too strong.
//!
//! ⚠⚠ PRESENCE IS NOT USABILITY. This does not stop at "a blob_hash exists" —
//! it reads the blob and compares the recovered text against what was indexed
//! in the first place. A hash that resolves to bytes nobody can turn back into
//! the body would satisfy the weaker check and fail the real one.
//!
//! Usage:  cargo run -q --example reindex-feasibility -p lm-ingest -- <dir>

use lm_ingest::{IngestMessage, Ingestor, RawRetention};
use lm_store::Store;

static WRONG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    if ok {
        println!("  ok    {name} — {detail}");
    } else {
        println!("  WRONG {name} — {detail}");
        WRONG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

const BODY: &str = "the quick brown fox jumps over the lazy dog and indexes itself";

fn raw_message(i: usize) -> Vec<u8> {
    format!(
        "From: Sender {i} <s{i}@example.invalid>\r\n\
         To: me@example.invalid\r\n\
         Subject: message {i}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         {BODY} number {i}\r\n"
    )
    .into_bytes()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(a.get(1).cloned().unwrap_or_else(|| "/tmp/rf".into()));
    std::fs::create_dir_all(&dir).expect("dir");
    let _ = std::fs::remove_file(dir.join("store.db"));
    let store = Store::open(dir.join("store.db")).expect("store");
    let blobs = lm_blob::Blobs::open(dir.join("blobs")).expect("blobs");
    let conn = store.conn();

    conn.execute(
        "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                               secret_handle, sync_policy, state, created_at, updated_at)
         VALUES (1,'rf','RF','me@example.invalid','imap','{}','h','{}','{}',0,0)",
        [],
    )
    .expect("account");
    conn.execute(
        "INSERT INTO mailboxes (id, account_id, name, path, role, role_source, delimiter)
         VALUES (1,1,'INBOX','INBOX','inbox','special-use','/')",
        [],
    )
    .expect("mailbox");

    // ── ingest through the REAL path: parse, store_bodies, ingest ───────────
    const N: usize = 12;
    let ingestor = Ingestor::from_store(conn).expect("ingestor");
    let mut batch = Vec::new();
    for i in 0..N {
        let raw = raw_message(i);
        let msg = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let mut m = IngestMessage {
            account_id: 1,
            subject: Some(format!("message {i}")),
            date_received: 1_700_000_000 + i as i64,
            body_state: "full".into(),
            mailbox_ids: vec![1],
            fts_body: Some(format!("{BODY} number {i}")),
            ..Default::default()
        };
        // ⚠ `store_bodies` REFUSES a leaf with no matching part row rather than
        //   inventing one — the guard against mapping every blob to the wrong
        //   part. So the parts are built from the parse, as the real caller does.
        m.parts = msg
            .leaves()
            .into_iter()
            .map(|leaf| lm_ingest::Part {
                part_path: leaf.path.clone(),
                mime_type: "text/plain".into(),
                charset: Some("utf-8".into()),
                encoding: None,
                filename: None,
                content_id: None,
                disposition: None,
                size_bytes: 0,
                blob_hash: None,
            })
            .collect();
        lm_ingest::store_bodies(&blobs, &raw, &msg, &mut m, RawRetention::Discard, 1 << 20)
            .expect("store_bodies");
        batch.push(m);
    }
    ingestor.ingest(conn, &batch, 0).expect("ingest");

    let total: i64 = conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .unwrap();
    check(
        "messages ingested through the real path",
        total == N as i64,
        format!("{total}"),
    );

    let with_blob: i64 = conn
        .query_row(
            "SELECT count(DISTINCT message_id) FROM message_parts WHERE blob_hash IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    check(
        "every message has at least one part with a blob",
        with_blob == total,
        format!("{with_blob} of {total}"),
    );

    // ── simulate the 0008 UPGRADE, which is what a real store experiences ───
    // ⚠ This is exactly 0008's own statement, applied to rows that already
    //   exist: fts_body did not exist before it, so it is NULL, and every row
    //   is 'blocked'. The part blobs are untouched — they predate 0008 by seven
    //   migrations, and that is the whole question.
    conn.execute(
        "UPDATE messages SET fts_body = NULL, attach_text_state = 'blocked'",
        [],
    )
    .expect("simulate pre-0008");
    let blocked: i64 = conn
        .query_row(
            "SELECT count(*) FROM messages WHERE attach_text_state='blocked'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    check(
        "the upgrade blocks every existing row",
        blocked == total,
        format!("{blocked}"),
    );

    // ── THE MEASUREMENT: can the body be read BACK and re-derived? ──────────
    // ⚠ CONTROL KNOB. `RF_CONTROL=noblobs` deletes the blob store before the
    //   read-back, so "can be READ BACK" must fail. It is what distinguishes
    //   "the bytes are there" from "the query returned rows".
    if std::env::var("RF_CONTROL").as_deref() == Ok("noblobs") {
        let _ = std::fs::remove_dir_all(dir.join("blobs"));
        println!("  (control: blob store deleted)");
    }
    let mut recovered = 0i64;
    let mut matched = 0i64;
    let mut stmt = conn
        .prepare(
            "SELECT m.id, p.blob_hash, p.mime_type FROM messages m
               JOIN message_parts p ON p.message_id = m.id
              WHERE m.attach_text_state = 'blocked' AND p.blob_hash IS NOT NULL",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .unwrap();
    for row in rows {
        let (id, hash, mime) = row.unwrap();
        if !mime.as_deref().unwrap_or("").starts_with("text/") {
            continue;
        }
        let Ok(bytes) = blobs.get(&hash) else {
            continue;
        };
        recovered += 1;
        // ⚠ The blob holds DECODED bytes (06 §1 hashes the decoded form), so
        //   this is the text itself, not something needing a second decode.
        let text = String::from_utf8_lossy(&bytes);
        // ⚠⚠ CONTROL KNOB. `RF_CONTROL=offbyone` shifts the expected index by
        //    one. The identity row MUST then fail — if it still passed, it
        //    would be asserting only "some body text came back", which every
        //    message would satisfy, and the row would be decoration.
        let want = if std::env::var("RF_CONTROL").as_deref() == Ok("offbyone") {
            id
        } else {
            id - 1
        };
        if text.contains(BODY) && text.contains(&format!("number {want}")) {
            matched += 1;
        }
    }
    drop(stmt);

    check(
        "a blocked row's body blob can be READ BACK",
        recovered == total,
        format!("{recovered} of {total} blocked rows"),
    );
    // ⚠⚠ THE ROW THAT MATTERS. Reading bytes is not recovering a body: this
    //    asserts the recovered text is the ORIGINAL body, per-message.
    check(
        "and the bytes really are that message's own body text",
        matched == total,
        format!("{matched} of {total} matched their own body"),
    );

    let wrong = WRONG.load(std::sync::atomic::Ordering::Relaxed);
    println!();
    println!("MEASURED: {matched} of {total} blocked rows are RECOVERABLE from part blobs.");
    if wrong == 0 {
        println!("**a reindex path is POSSIBLE — 0008's \"unrecoverable\" is true of SQL, not of the store**");
    } else {
        println!("**{wrong} row(s) WRONG — the reindex path is NOT straightforwardly possible**");
    }
    std::process::exit(if wrong == 0 { 0 } else { 1 });
}
