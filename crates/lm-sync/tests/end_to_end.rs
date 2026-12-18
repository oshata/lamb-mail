//! **The first path from a server dialogue to a stored, ordered, threaded row.**
//!
//! Every session since the store landed has ended by naming the same gap:
//! `lm-mime`, `lm-ingest`, `lm-thread` and `lm-imap` each had a fixture and
//! none had a caller. This is the test where that stops being true.
//!
//! The server here is a **recording of a real Dovecot**, replayed — so the
//! bytes going into the parser are bytes a real server produced, not bytes
//! chosen to make the test pass. What the client sends is asserted against the
//! same recording, which a live run (`packaging/imap-live.sh`) validated.

use lm_imap::{FetchLimits, ReplayServer, Session, Transcript};
use lm_store::Store;
use rusqlite::Connection;
use std::path::Path;
use tempfile::TempDir;

/// A real blob directory beside the store, laid out as 06 §1 specifies.
///
/// ⚠ Every `apply` in this file writes bodies to disk now, and the tempdir
/// backing them has to outlive the test — `blobs(&dir)` takes the store's own
/// directory rather than making a second one that could be dropped early.
fn blobs(dir: &TempDir) -> lm_blob::Blobs {
    lm_blob::Blobs::open(dir.path().join("blobs")).unwrap()
}

/// A real store: the real migrations, the real pragma set, a real file.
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
    s.conn()
        .execute(
            // ⚠ The real columns: 06 §3.1 calls it `role`/`role_source`, not
            // `kind`. `uid_validity`, `uid_next` and `highest_modseq` are
            // already here — they are exactly what `lm_imap::MailboxState`
            // carries, which is the seam the scheduler will store across.
            "INSERT INTO mailboxes
               (id, account_id, name, path, role, role_source, delimiter,
                uid_validity, uid_next, highest_modseq)
             VALUES (1, 1, 'INBOX', 'INBOX', 'inbox', 'special-use', '/', 0, 1, 0)",
            [],
        )
        .unwrap();
    (dir, s)
}

fn recorded_pass() -> lm_imap::SyncPass {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../lm-imap/tests/dialogues/live/sync-session.imap");
    let t = Transcript::parse(&std::fs::read(&path).expect("the recorded live session"));
    let server = ReplayServer::new(&t);
    let (r, w) = server.split();
    let mut s = Session::connect(r, w).expect("greeting");
    s.login("test", "testpass").expect("login");
    s.enable(&["QRESYNC"]).expect("enable");
    let pass = s
        .sync_mailbox(
            "INBOX",
            None,
            FetchLimits::default(),
            lm_imap::DeletionCheck::Volunteered,
        )
        .expect("sync pass");
    s.logout();
    // ⚠ Required. Without it a client that stopped after LOGIN would still
    // reach the assertions below with an empty pass, and they would fail for a
    // confusing reason instead of this one.
    assert_eq!(
        server.divergence(),
        None,
        "the replay diverged, so this test is not exercising what it claims"
    );
    pass
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn a_recorded_dialogue_becomes_stored_ordered_threaded_rows() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();

    assert!(pass.select.reset, "a first sync is a reset");
    assert_eq!(pass.summaries.len(), 4);

    let applied = lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    assert_eq!(applied.message_ids.len(), 4, "four messages stored");
    assert!(
        applied.skipped.is_empty(),
        "nothing should be skipped: {:?}",
        applied.skipped
    );
    assert_eq!(count(conn, "SELECT count(*) FROM messages"), 4);
    assert_eq!(count(conn, "SELECT count(*) FROM message_mailboxes"), 4);

    // ⚠ The invariants lm-store cannot enforce, checked by the crate that owns
    // them. If ingest wrote a row the store would accept and lm-ingest would
    // not, this is where it shows.
    let violations = lm_ingest::verify(conn).expect("verify");
    assert!(violations.is_empty(), "ingest invariants: {violations:?}");
}

/// ⚠⚠ **THE READ PATH USED TO STOP HERE.** Session 9 measured it: `raw_blob`
/// NULL, `message_parts.blob_hash` NULL, no blobs on disk, and a `preview`
/// holding 200 characters — so the store held everything about a message
/// except the message. This is that gap closed, asserted against the same
/// recorded Dovecot dialogue.
///
/// It asserts **contents**, not population. Every structural check — the column
/// is non-NULL, the file exists, the name is a valid BLAKE3 — passes equally
/// well on a blob holding the wrong part's bytes, the still-encoded bytes, or
/// another message entirely. The only assertion that separates those is reading
/// the body back and finding the words the sender wrote.
#[test]
fn every_stored_part_has_its_decoded_bytes_on_disk() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::apply(
        conn,
        &b,
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    assert_eq!(
        count(
            conn,
            "SELECT count(*) FROM message_parts WHERE blob_hash IS NULL"
        ),
        0,
        "a part with no blob is a body that cannot be rendered"
    );
    assert_eq!(
        count(conn, "SELECT count(*) FROM messages WHERE raw_blob IS NULL"),
        0,
        "RawRetention::Retain was asked for"
    );

    // Every hash in the store resolves, and resolves to bytes that hash back to
    // it — `Blobs::get` verifies that, so a mismatch is an error here.
    let mut stmt = conn
        .prepare(
            "SELECT p.mime_type, p.blob_hash FROM message_parts p
             JOIN messages m ON m.id = p.message_id
             ORDER BY m.id, p.part_path",
        )
        .unwrap();
    let parts: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(parts.len() >= 5, "{} parts", parts.len());

    let mut text = Vec::new();
    for (mime, hash) in &parts {
        let bytes = b
            .get(hash)
            .expect("blob missing or does not hash to its name");
        if mime.starts_with("text/") {
            text.push(String::from_utf8_lossy(&bytes).into_owned());
        }
    }

    // The words are the sender's, from the recording — not a shape this test
    // chose. A blob holding the wrong part still passes everything above.
    // ⚠ These strings are READ OUT OF the recording, not chosen for it. The
    // first draft of this test asserted a word from the UI fixture and went
    // red against bodies that were entirely correct — guessing content is the
    // same mistake as doing the arithmetic in your head.
    let joined = text.join("\n");
    for expected in [
        "The figures are attached to the next one.",
        "<p>Thanks.</p>",
        "See attached.",
    ] {
        assert!(
            joined.contains(expected),
            "{expected:?} is in the recording and not in any blob:\n{joined:.400}"
        );
    }

    // ⚠ The attachment is the case where encoded and decoded differ. Dovecot
    // sent it base64; if the blob held the transfer encoding rather than what
    // it decodes to, this is where it shows — a PDF starts with %PDF.
    let pdf = conn
        .query_row(
            "SELECT blob_hash FROM message_parts WHERE mime_type = 'application/pdf'",
            [],
            |r| r.get::<_, String>(0),
        )
        .expect("no pdf part in the recording");
    let bytes = b.get(&pdf).unwrap();
    assert!(
        bytes.starts_with(b"%PDF"),
        "the pdf blob holds its base64 text, not the decoded bytes: {:?}",
        String::from_utf8_lossy(&bytes[..bytes.len().min(24)])
    );

    // And the raw source round-trips: what is on disk re-parses to the same
    // subject the row carries.
    let (raw_hash, subject): (String, String) = conn
        .query_row(
            "SELECT raw_blob, subject FROM messages WHERE subject IS NOT NULL LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let raw = b.get(&raw_hash).unwrap();
    let reparsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
    let (again, _) = reparsed.headers.decoded("subject").expect("no subject");
    assert_eq!(again, subject, "raw_blob is not this message's source");
}

/// ⚠⚠ **THE TWO CRATES MUST AGREE ABOUT WHAT A PART IS CALLED.**
///
/// `lm-imap` derives RFC 3501 section paths from `BODYSTRUCTURE`; `lm-mime`
/// derives them from the raw bytes; and `message_parts.part_path` — documented
/// in `0001_initial.sql` as *"IMAP part number"* — is written from the second.
/// They disagreed until 2026-08-19: for a multipart top level `lm-mime` rooted
/// its tree at `1` and numbered beneath it, so the store called `invoice.pdf`
/// part `1.2` while the wire called it section `2`.
///
/// ⚠ Nothing broke, because nothing read `part_path` back. The transport will —
/// and per `bodystructure.rs`'s own comment, a wrong section fetches **a real
/// part of the same message**, so it returns the wrong body with no error.
///
/// This test is the one that could not exist while they disagreed: it takes the
/// SAME recorded messages through BOTH crates and requires the names to match.
#[test]
fn the_stored_part_paths_are_the_sections_the_server_would_fetch() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    // ⚠ Joined on Message-ID, not on subject: one of these messages carries an
    // RFC 2047 encoded-word subject that is deliberately stored DECODED and
    // sent encoded, so a subject join would silently skip exactly the message
    // whose structure is most interesting.
    let unwrap_id = |v: &[u8]| {
        String::from_utf8_lossy(v)
            .trim()
            .trim_matches(['<', '>'])
            .to_string()
    };

    // What the SERVER says, from BODYSTRUCTURE.
    let mut wire: Vec<(String, Vec<String>)> = Vec::new();
    for m in &pass.summaries {
        let (Some(bs), Some(env)) = (m.structure.as_ref(), m.envelope.as_ref()) else {
            continue;
        };
        let Some(id) = env.message_id.as_deref().map(unwrap_id) else {
            continue;
        };
        let mut paths: Vec<String> = bs.leaves().iter().map(|l| l.path.clone()).collect();
        paths.sort();
        wire.push((id, paths));
    }
    assert!(
        wire.len() >= 4,
        "expected a structure per message: {wire:?}"
    );

    // What the STORE holds, from lm-mime, for the same messages.
    let mut stmt = conn
        .prepare(
            "SELECT m.message_id_hdr, p.part_path FROM message_parts p
             JOIN messages m ON m.id = p.message_id ORDER BY m.id, p.part_path",
        )
        .unwrap();
    let mut stored: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for r in stmt
        .query_map([], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })
        .unwrap()
    {
        let (id, path) = r.unwrap();
        stored.entry(id.unwrap_or_default()).or_default().push(path);
    }

    // ⚠ Compared per MESSAGE rather than as one flat set: two messages with the
    // same section list would hide a swap between them.
    let mut compared = 0;
    for (id, want) in &wire {
        let got = stored
            .get(id)
            .unwrap_or_else(|| panic!("no stored parts for {id}: have {:?}", stored.keys()));
        assert_eq!(
            got, want,
            "the store and the wire disagree about {id}: stored {got:?}, \
             BODYSTRUCTURE says {want:?}"
        );
        compared += 1;
    }
    assert_eq!(compared, wire.len(), "not every message was compared");
}

/// ⚠⚠ THE FIXTURE 10 §4 LAYER 5 NEEDED AND THE CORPUS DID NOT HAVE UNTIL
/// 2026-08-19. Its absence let a real defect through: `lmmail-cid:` had never
/// been exercised in a webview, because no recorded message carried an inline
/// image, and `lm-sanitize` was minting URLs with the message id in the HOST —
/// the one component wry rewrites per platform. The rig could not see it. A
/// perturbation harness caught it by accident.
///
/// This asserts the chain the sanitiser depends on: the inline part is stored,
/// it keeps its `Content-ID`, its blob holds a real PNG, and the HTML body
/// references it by `cid:`. If any link breaks, `lmmail-cid:` resolves to
/// nothing and the reading pane shows a broken image with no error anywhere.
#[test]
fn an_inline_image_survives_ingest_with_its_content_id() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::apply(
        conn,
        &b,
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    // ⚠ Unbracketed. `lm-mime` strips the angle brackets RFC 2392's `cid:`
    // URLs do not carry, and the sanitiser compares against the stripped form.
    // Storing `<logo-d4@example.com>` here would make every cid: miss.
    let (mime, cid, hash): (String, String, String) = conn
        .query_row(
            "SELECT mime_type, content_id, blob_hash FROM message_parts
             WHERE content_id IS NOT NULL",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("no part with a Content-ID — the inline fixture is gone");
    assert_eq!(mime, "image/png");
    assert_eq!(cid, "logo-d4@example.com", "brackets must be stripped");

    // The blob is a real PNG, not a placeholder: the magic bytes are the only
    // thing that separates "stored the image" from "stored something".
    let bytes = b.get(&hash).expect("the inline image has no blob");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");

    // And the body references it, so the sanitiser has something to rewrite.
    let html_hash: String = conn
        .query_row(
            "SELECT blob_hash FROM message_parts WHERE mime_type = 'text/html'
             AND message_id = (SELECT message_id FROM message_parts
                               WHERE content_id IS NOT NULL)",
            [],
            |r| r.get(0),
        )
        .expect("the related part has no HTML sibling");
    let html = String::from_utf8(b.get(&html_hash).unwrap()).unwrap();
    assert!(html.contains("cid:logo-d4@example.com"), "{html}");
    assert!(
        html.contains("https://tracker.invalid/pixel.gif"),
        "the remote image the blocked-images notice counts is missing: {html}"
    );
}

/// The sweep, over a store that has just been filled by a real dialogue.
///
/// Nothing here is orphaned, so the correct answer is that it removes nothing —
/// which is the assertion worth making, because a sweep that deletes live
/// bodies is silent until somebody opens a message.
#[test]
fn sweeping_a_freshly_synced_store_removes_nothing() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let b = blobs(&dir);
    lm_sync::apply(
        s.conn(),
        &b,
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    // A day later, with everything still referenced.
    let tomorrow = std::time::SystemTime::now() + lm_blob::SWEEP_MIN_AGE * 2;
    let report = b.sweep(s.conn(), tomorrow).expect("sweep");
    assert_eq!(report.removed, 0, "the sweep deleted referenced bodies");
    assert_eq!(report.bytes_freed, 0);
    assert!(report.examined >= 5, "examined {}", report.examined);
}

#[test]
fn a_message_with_no_body_is_skipped_and_named() {
    // ⚠ THE PATH THE RECORDING CANNOT REACH. Every message in the fixture is
    // small enough to fetch whole, so `SkipReason::NoWholeBody` never fires
    // against it — and a skip path nothing exercises is a skip path nobody
    // knows is broken. `perturb-sync.sh` S8 removes the skip and requires this
    // to go red.
    //
    // It is not hypothetical: 04 §2.4's selective fetch returns parts rather
    // than a whole message for anything over the inline threshold, and
    // `lm_ingest::from_mime` parses a whole document. Large mail lands here.
    let mut pass = recorded_pass();
    pass.bodies[1].whole = None;

    let (dir, s) = store();
    let conn = s.conn();
    let applied = lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    assert_eq!(applied.message_ids.len(), 3, "three of four should store");
    assert_eq!(applied.skipped.len(), 1, "the fourth should be skipped");
    assert_eq!(applied.skipped[0].reason, lm_sync::SkipReason::NoWholeBody);
    assert_eq!(
        applied.skipped[0].uid, pass.summaries[1].uid,
        "the skip must name WHICH message: \"3 of 4 stored\" is not actionable"
    );
    assert_eq!(count(conn, "SELECT count(*) FROM messages"), 3);
}

#[test]
fn the_senders_and_subjects_come_through_decoded() {
    // ⚠ The seam between lm-imap and lm-mime. `lm-imap` hands over the
    // undecoded `=?UTF-8?Q?…?=` subject deliberately; if the decode did not
    // happen on the other side, the stored subject would still be an
    // encoded-word and nothing else would complain.
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    let mut stmt = conn
        .prepare("SELECT subject, sender_display, sender_addr FROM messages ORDER BY id")
        .unwrap();
    let rows: Vec<(String, String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    assert_eq!(rows.len(), 4);
    let subjects: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert!(
        subjects.iter().any(|s| s.contains("Rechnung für Grüße")),
        "the encoded-word subject was not decoded: {subjects:?}"
    );
    assert!(
        !subjects.iter().any(|s| s.starts_with("=?")),
        "an encoded-word reached the store: {subjects:?}"
    );
    assert!(
        rows.iter().any(|r| r.1 == "Carol Nwosu"),
        "sender_display should be the header's name: {rows:?}"
    );
}

#[test]
fn the_reply_is_threaded_with_its_parent() {
    // 04 §5, reached from a server dialogue. The seeded corpus has a message
    // and a reply carrying In-Reply-To and References, plus one unrelated
    // message — so a threading pass that merged everything would look the same
    // as one that worked, unless the third message is checked to be separate.
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let applied = lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");
    assert!(applied.threads_written > 0, "nothing was threaded");

    let mut stmt = conn
        .prepare("SELECT message_id_hdr, thread_id FROM messages ORDER BY id")
        .unwrap();
    let rows: Vec<(Option<String>, Option<i64>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    let thread_of = |needle: &str| -> Option<i64> {
        rows.iter()
            .find(|(m, _)| m.as_deref().is_some_and(|m| m.contains(needle)))
            .and_then(|(_, t)| *t)
    };
    let a1 = thread_of("live-a1").expect("no a1");
    let b2 = thread_of("live-b2").expect("no b2");
    let c3 = thread_of("live-c3").expect("no c3");

    assert_eq!(a1, b2, "the reply must join its parent's thread");
    // ⚠ The half that makes the assertion above mean anything: subject
    // grouping merging everything would satisfy it too.
    assert_ne!(c3, a1, "an unrelated message must NOT join that thread");
}

#[test]
fn date_received_is_the_servers_clock_not_the_date_header() {
    // ⚠⚠ The point of `Delivery` taking both. The seeded messages carry
    // `Date:` headers from 3-4 August 2026; INTERNALDATE is whenever the
    // recording ran. If `date_received` matched the header, a sender could
    // choose where their mail sorts by lying in one line of text.
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    let mut stmt = conn
        .prepare("SELECT date_sent, date_received FROM messages ORDER BY id")
        .unwrap();
    let rows: Vec<(Option<i64>, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    assert_eq!(rows.len(), 4);
    for (sent, received) in &rows {
        assert!(*received > 0, "date_received must be set");
        let sent = sent.expect("these messages all have a Date: header");
        assert_ne!(
            sent, *received,
            "date_received tracked the Date: header instead of INTERNALDATE"
        );
        // The recording is later than the headers, which are August 3-4.
        assert!(
            *received > sent,
            "INTERNALDATE {received} should be after the Date: header {sent}"
        );
    }
}

#[test]
fn flags_reach_the_bitfield_and_recent_does_not() {
    // ⚠ `\Recent` is a per-session property, not a property of the message.
    // The recorded pass has it on every message — storing it would make a
    // transient fact permanent, and nothing downstream would question it.
    let pass = recorded_pass();
    assert!(
        pass.summaries
            .iter()
            .any(|m| m.flags.iter().any(|f| f.eq_ignore_ascii_case("\\Recent"))),
        "the recording was supposed to contain \\Recent; without it this test \
         proves nothing"
    );

    let (dir, s) = store();
    let conn = s.conn();
    lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    let stored: Vec<i64> = conn
        .prepare("SELECT flags FROM messages ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(
        stored,
        vec![0, 0, 0, 0],
        "\\Recent must not become a stored flag"
    );

    // And the mapping itself, in both directions.
    assert_eq!(lm_sync::flags::from_imap(&["\\Seen".into()]), 1);
    assert_eq!(
        lm_sync::flags::from_imap(&["\\Seen".into(), "\\Flagged".into()]),
        1 | 4
    );
    assert_eq!(lm_sync::flags::from_imap(&["\\Recent".into()]), 0);
    assert_eq!(lm_sync::flags::from_imap(&["$Junk".into()]), 0);
}

#[test]
fn the_message_is_searchable_after_one_pass() {
    // FTS5 exists and ingest writes to it; nothing has ever queried it from a
    // real message. ⚠ This is not the search layer (04 §6) — it is the check
    // that the index is populated by this path at all.
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    lm_sync::apply(
        conn,
        &blobs(&dir),
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("apply");

    let hits: i64 = conn
        .query_row(
            "SELECT count(*) FROM messages_fts JOIN fts_map ON fts_map.rowid = messages_fts.rowid
             WHERE messages_fts MATCH 'quarterly'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(hits > 0, "the message did not reach the FTS index");
}

#[test]
fn internaldate_parses_the_format_imap_actually_uses() {
    use lm_sync::parse_internaldate;
    // ⚠ Not an RFC 5322 date: `dd-Mon-yyyy`, no weekday. The values below are
    // checked against known epochs rather than against each other.
    assert_eq!(
        parse_internaldate(b"01-Jan-1970 00:00:00 +0000"),
        Some(0),
        "the epoch itself"
    );
    // ⚠ 1787163370 was VERIFIED against an independent implementation, not
    // computed by hand. The first draft of this line said 1787170570 — two
    // hours out, from doing the arithmetic in my head — and it failed against
    // a parser that was correct. Every constant below came from the same
    // cross-check.
    assert_eq!(
        parse_internaldate(b"19-Aug-2026 18:16:10 +0000"),
        Some(1_787_163_370)
    );
    // ⚠ The offset is FROM UTC, so it is subtracted. Getting the sign wrong is
    // a two-hour error that looks entirely plausible in a list.
    assert_eq!(
        parse_internaldate(b"19-Aug-2026 20:16:10 +0200"),
        parse_internaldate(b"19-Aug-2026 18:16:10 +0000")
    );
    assert_eq!(
        parse_internaldate(b"19-Aug-2026 13:16:10 -0500"),
        parse_internaldate(b"19-Aug-2026 18:16:10 +0000")
    );
    // Quoted, as it arrives on the wire, and space-padded days.
    assert_eq!(
        parse_internaldate(b"\"19-Aug-2026 18:16:10 +0000\""),
        Some(1_787_163_370)
    );
    assert_eq!(
        parse_internaldate(b" 1-Aug-2026 00:00:00 +0000"),
        parse_internaldate(b"01-Aug-2026 00:00:00 +0000")
    );
    // ⚠ Century boundaries, where the obvious arithmetic is wrong: 1900 was
    // not a leap year and 2000 was.
    assert_eq!(
        parse_internaldate(b"01-Mar-2000 00:00:00 +0000"),
        Some(951_868_800)
    );
    assert_eq!(
        parse_internaldate(b"01-Mar-2100 00:00:00 +0000"),
        Some(4_107_542_400)
    );
    // Junk is None, never a wrong number.
    assert_eq!(parse_internaldate(b""), None);
    assert_eq!(parse_internaldate(b"not a date"), None);
    assert_eq!(parse_internaldate(b"19-Xxx-2026 18:16:10 +0000"), None);
    assert_eq!(parse_internaldate(b"19-Aug-2026 18:16:10"), None);
}

// ---------------------------------------------------------------------------
// 04 §2.3's OTHER HALF — what happens to mail the store already has.
//
// ⚠⚠ Everything above this line is about mail ARRIVING, which is the only
// thing `apply` could do until 2026-08-20: `select.vanished` was ignored and
// `messages.flags` was never rewritten, so a message read or deleted in
// another client never changed here. These tests run a SECOND pass over the
// store the recorded dialogue built, which is the only place the distinction
// between "nothing changed" and "nothing was applied" is visible.
// ---------------------------------------------------------------------------

/// The mailbox state the recorded pass leaves behind, as `plan_mailbox` would
/// load it on the next poll.
fn plan_after(conn: &Connection) -> lm_sync::driver::MailboxPlan {
    // ⚠ `now = 0` so 04 §2.3's scan is always "due" here. These tests supply
    // `vanished` directly rather than going to a server, so the tier is a
    // fixture; `scan_due` has its own tests.
    lm_sync::driver::plan_mailbox(conn, 1, "INBOX", 0)
        .expect("plan")
        .expect("INBOX must resolve — discovery or the fixture wrote it")
}

/// A pass that fetched NOTHING and carries only a reconciliation — which is
/// what an ordinary poll over an unchanged mailbox looks like.
fn reconcile_only(
    prior: &lm_imap::MailboxState,
    flag_changes: Vec<lm_imap::FlagUpdate>,
    vanished: lm_imap::UidSet,
) -> lm_imap::SyncPass {
    reconcile_only_from(
        prior,
        flag_changes,
        vanished,
        lm_imap::VanishedSource::Qresync,
    )
}

fn reconcile_only_from(
    prior: &lm_imap::MailboxState,
    flag_changes: Vec<lm_imap::FlagUpdate>,
    vanished: lm_imap::UidSet,
    vanished_source: lm_imap::VanishedSource,
) -> lm_imap::SyncPass {
    lm_imap::SyncPass {
        select: lm_imap::SelectResult {
            uidvalidity: prior.uidvalidity,
            uidnext: prior.uidnext,
            read_write: true,
            reset: false,
            // ⚠⚠ The RAW field carries the set only when QRESYNC actually sent
            // a `VANISHED` response. A scan-derived set never appears there,
            // and a fixture that filled both would make a driver reading the
            // wrong one look correct — which is the defect these tests exist
            // to catch.
            vanished: match vanished_source {
                lm_imap::VanishedSource::Qresync => vanished.clone(),
                _ => lm_imap::UidSet::default(),
            },
            ..Default::default()
        },
        summaries: Vec::new(),
        bodies: Vec::new(),
        flag_changes,
        vanished: vanished.clone(),
        reconcile: lm_imap::Reconcile {
            flag_source: lm_imap::FlagSource::Qresync,
            vanished_source,
        },
        next_state: lm_imap::MailboxState {
            known: {
                let mut left: Vec<u32> = prior.known.expand(10_000).unwrap_or_default();
                left.retain(|u| !vanished.contains(*u));
                lm_imap::UidSet::from_uids(&left)
            },
            ..prior.clone()
        },
    }
}

fn flag_update(uid: u32, names: &[&str]) -> lm_imap::FlagUpdate {
    lm_imap::FlagUpdate {
        uid: Some(uid),
        seq: uid,
        flags: names.iter().map(|s| s.to_string()).collect(),
        modseq: None,
    }
}

/// A UID stored by the recorded pass, and the row id it landed on.
fn stored_uid(conn: &Connection) -> (u32, i64) {
    conn.query_row(
        "SELECT uid, message_id FROM message_remote_ids
          WHERE mailbox_id = 1 AND uid IS NOT NULL ORDER BY uid LIMIT 1",
        [],
        |r| Ok((r.get::<_, i64>(0)? as u32, r.get::<_, i64>(1)?)),
    )
    .expect("the recorded pass must have stored a UID")
}

/// ⚠⚠ **The whole track, in one assertion.** A message read on another device
/// must become read here, and until 2026-08-20 it never did.
#[test]
fn a_flag_set_on_the_server_reaches_a_message_the_store_already_had() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::driver::apply_pass(conn, &b, 1, &plan_after(conn), &pass, 1_787_000_000)
        .expect("first pass");

    let (uid, id) = stored_uid(conn);
    let before: i64 = conn
        .query_row("SELECT flags FROM messages WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(before, 0, "the recording's messages are unread");

    let plan = plan_after(conn);
    let second = reconcile_only(
        plan.prior
            .as_ref()
            .expect("state was saved by the first pass"),
        vec![flag_update(uid, &["\\Seen"])],
        lm_imap::UidSet::default(),
    );
    let out = lm_sync::driver::apply_pass(conn, &b, 1, &plan, &second, 1_787_000_100)
        .expect("second pass");

    assert_eq!(
        out.reconciled.flags_updated, 1,
        "the reconciliation must run on a pass that fetched nothing"
    );
    assert_eq!(out.reconciled.flags_unknown, 0, "the UID must resolve");
    let after: i64 = conn
        .query_row("SELECT flags FROM messages WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        after,
        lm_sync::flags::SEEN,
        "the server flag must reach the stored row"
    );
}

/// ⚠⚠ An expunge elsewhere must remove the message from THIS mailbox's list —
/// and must not remove it from the store, which is the policy `lm_sync::
/// reconcile` records and this pins.
#[test]
fn an_expunged_uid_leaves_the_mailbox_and_the_message_row_survives() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::driver::apply_pass(conn, &b, 1, &plan_after(conn), &pass, 1_787_000_000)
        .expect("first pass");
    let before = count(
        conn,
        "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1",
    );
    assert!(
        before >= 2,
        "the recording must store more than one message"
    );

    let (uid, id) = stored_uid(conn);
    let plan = plan_after(conn);
    let second = reconcile_only(
        plan.prior.as_ref().expect("state"),
        Vec::new(),
        lm_imap::UidSet::from_uids(&[uid]),
    );
    let out = lm_sync::driver::apply_pass(conn, &b, 1, &plan, &second, 1_787_000_100)
        .expect("second pass");

    assert_eq!(out.reconciled.unfiled, 1, "one membership must be removed");
    assert_eq!(
        count(
            conn,
            "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1"
        ),
        before - 1,
        "the expunged message must leave the mailbox"
    );
    assert_eq!(
        count(
            conn,
            "SELECT count(*) FROM message_remote_ids WHERE mailbox_id = 1"
        ),
        before - 1,
        "and its UID mapping must go with it, or the next pass re-resolves it"
    );
    assert_eq!(
        count(
            conn,
            &format!("SELECT count(*) FROM messages WHERE id = {id}")
        ),
        1,
        "unfiled, NOT deleted — see lm_sync::reconcile's policy"
    );
    // ⚠ And the saved state must no longer claim to know it, or the next
    // QRESYNC SELECT sends a known-set naming a UID the server expunged.
    let after = plan_after(conn);
    assert!(
        !after.prior.expect("state").known.contains(uid),
        "the known-set must drop a vanished UID"
    );
}

/// ⚠⚠ **A `UIDVALIDITY` change resets the mailbox and reconciles NOTHING.**
/// ⚠ This test asserted a REFUSAL until 2026-08-20 and is kept rather than
/// replaced, because the property it was defending is unchanged: every UID in
/// `flag_changes` and `vanished` is stated against the OLD validity. What
/// changed is what happens instead of refusing.
/// Every UID in `flag_changes` and `vanished` is stated against the OLD
/// validity, so applying them marks and unfiles arbitrary messages — the same
/// silent corruption the refusal exists to prevent, one table further along.
#[test]
fn a_uidvalidity_change_resets_the_mailbox_and_reconciles_nothing() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::driver::apply_pass(conn, &b, 1, &plan_after(conn), &pass, 1_787_000_000)
        .expect("first pass");
    let before = count(
        conn,
        "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1",
    );
    let (uid, id) = stored_uid(conn);

    let plan = plan_after(conn);
    let mut forged = reconcile_only(
        plan.prior.as_ref().expect("state"),
        vec![flag_update(uid, &["\\Seen"])],
        lm_imap::UidSet::from_uids(&[uid]),
    );
    forged.select.reset = true;
    forged.select.uidvalidity += 1;

    let out = lm_sync::driver::apply_pass(conn, &b, 1, &plan, &forged, 1_787_000_100)
        .expect("second pass");
    assert!(
        matches!(
            out.status,
            lm_sync::driver::PassStatus::ResetAndResynced { .. }
        ),
        "the forged change must be RESET, not refused: {:?}",
        out.status
    );
    assert_eq!(
        out.reconciled,
        lm_sync::reconcile::Reconciled::default(),
        "a reset pass must reconcile nothing — every UID in it names the old validity"
    );
    // ⚠⚠ The forged pass carries NO summaries, so after the drop the mailbox is
    // empty. That is the honest outcome for a reset with nothing to re-sync,
    // and it is what makes `before` the wrong bound now: the old test asserted
    // the memberships SURVIVED, which was correct for a refusal and is exactly
    // wrong for a reset.
    assert_eq!(
        count(
            conn,
            "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1"
        ),
        0,
        "step 2 drops the local UIDs before applying"
    );
    assert!(
        before > 0,
        "the fixture must have had rows, or this proves nothing"
    );
    // ⚠ And the messages themselves survive, which is what lets a real re-sync
    // re-link instead of re-downloading.
    assert!(
        count(conn, "SELECT count(*) FROM messages") > 0,
        "step 2 preserves the bodies"
    );
    assert_eq!(
        count(conn, &format!("SELECT flags FROM messages WHERE id = {id}")),
        0,
        "and no flag may be written"
    );
}

/// ⚠⚠ **Insert before reconcile, which is the order that is load-bearing.** A
/// QRESYNC `SELECT` volunteers `FETCH (FLAGS)` for everything changed since the
/// stored modseq — INCLUDING UIDs the same pass is about to insert. Reconciling
/// first resolves those through `message_remote_ids` rows that do not exist
/// yet, so every one scores `flags_unknown` and the message is stored with
/// whatever the envelope pass carried.
#[test]
fn a_flag_volunteered_for_a_uid_arriving_in_the_same_pass_still_lands() {
    let mut pass = recorded_pass();
    // The envelope pass carries \Recent, which maps to nothing — so a stored
    // \Seen here can only have come from the reconciliation.
    let uid = pass.summaries[0].uid.expect("the recording carries UIDs");
    pass.flag_changes = vec![flag_update(uid, &["\\Seen"])];
    // ⚠⚠ AN INCREMENTAL PASS, and the reason is a real property rather than a
    // fixture convenience. A RESET pass reconciles nothing — every UID in it is
    // stated against the old `UIDVALIDITY` — so from 2026-08-20 this test
    // measured nothing at all against the recorded first sync. Production can
    // never produce flags on a reset either: `reconcile_for` reports
    // `FirstSync` there and `flag_changes` comes back empty. The ordering this
    // test guards is real, and incremental is where it applies.
    pass.select.reset = false;

    let (dir, s) = store();
    let conn = s.conn();
    let out = lm_sync::driver::apply_pass(
        conn,
        &blobs(&dir),
        1,
        &plan_after(conn),
        &pass,
        1_787_000_000,
    )
    .expect("pass");

    assert_eq!(
        out.reconciled.flags_updated, 1,
        "the UID must resolve, which it only does if apply ran first"
    );
    let stored: i64 = conn
        .query_row(
            "SELECT m.flags FROM messages m
               JOIN message_remote_ids r ON r.message_id = m.id
              WHERE r.mailbox_id = 1 AND r.uid = ?1",
            [uid as i64],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stored,
        lm_sync::flags::SEEN,
        "the volunteered flag must be on the stored row"
    );
}

/// ⚠⚠ **A SCAN THAT COULD NOT BE BELIEVED MUST NOT BUY FIFTEEN MINUTES OF
/// SILENCE.** `vanished_by_scan` reports `Unavailable` when a `SEARCH` response
/// fails its EXISTS guard. Stamping the rate limit on that outcome would switch
/// off the only thing that could notice a server answering badly — the mailbox
/// would keep showing expunged mail and nothing would look again until the
/// interval elapsed. Only `UidScan` is a scan that happened.
#[test]
fn only_a_believed_scan_stamps_the_rate_limit() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::driver::apply_pass(conn, &b, 1, &plan_after(conn), &pass, 1_787_000_000)
        .expect("first pass");

    let stamp = |c: &Connection| -> Option<i64> {
        c.query_row(
            "SELECT last_uid_scan_at FROM mailboxes WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(stamp(conn), None, "nothing has scanned yet");

    let plan = plan_after(conn);
    let prior = plan.prior.clone().expect("state");
    for (source, expected) in [
        (lm_imap::VanishedSource::Unavailable, None),
        (lm_imap::VanishedSource::UidScanDeferred, None),
        (lm_imap::VanishedSource::Qresync, None),
        (lm_imap::VanishedSource::UidScan, Some(1_787_000_500)),
    ] {
        let p = reconcile_only_from(&prior, Vec::new(), lm_imap::UidSet::default(), source);
        lm_sync::driver::apply_pass(conn, &b, 1, &plan, &p, 1_787_000_500).expect("pass");
        assert_eq!(stamp(conn), expected, "wrong stamp after a {source:?} pass");
    }
}

/// ⚠ The decided set is what gets applied, not `select.vanished`. A scan-
/// derived expunge never appears in a `VANISHED` response, so a driver reading
/// the raw field would apply the QRESYNC path and silently do nothing on every
/// server that needs the scan — which is every server without QRESYNC.
#[test]
fn a_scan_derived_vanished_set_is_applied_even_though_select_said_nothing() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::driver::apply_pass(conn, &b, 1, &plan_after(conn), &pass, 1_787_000_000)
        .expect("first pass");
    let before = count(
        conn,
        "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1",
    );
    let (uid, _id) = stored_uid(conn);

    let plan = plan_after(conn);
    let p = reconcile_only_from(
        plan.prior.as_ref().expect("state"),
        Vec::new(),
        lm_imap::UidSet::from_uids(&[uid]),
        lm_imap::VanishedSource::UidScan,
    );
    assert!(
        p.select.vanished.is_empty(),
        "the fixture must NOT put it in the raw field, or this proves nothing"
    );

    let out = lm_sync::driver::apply_pass(conn, &b, 1, &plan, &p, 1_787_000_500).expect("pass");
    assert_eq!(out.reconciled.unfiled, 1, "the scan result must be applied");
    assert_eq!(
        count(
            conn,
            "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1"
        ),
        before - 1
    );
}

/// ⚠⚠ **DEDUPE IS RESET-ONLY, AND THIS IS WHAT THAT COSTS IF IT LEAKS.** On an
/// ordinary pass every UID is above `uidnext`, so an identical envelope means a
/// genuinely duplicated delivery — the same message sent twice, which a user is
/// entitled to see twice. Dedupe left switched on SUPPRESSES the second one,
/// silently.
///
/// ⚠ Applying the same recorded pass twice is exactly that shape: identical
/// `Message-ID`, `INTERNALDATE` and size, delivered again.
#[test]
fn an_identical_second_delivery_is_stored_twice_when_dedupe_is_off() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::apply(
        conn,
        &b,
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("first");
    let after_one = count(conn, "SELECT count(*) FROM messages");
    assert_eq!(after_one, 4, "the recording carries four messages");

    lm_sync::apply(
        conn,
        &b,
        1,
        1,
        &pass,
        1_787_000_100,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("second");
    assert_eq!(
        count(conn, "SELECT count(*) FROM messages"),
        8,
        "a second delivery must be stored, not collapsed onto the first"
    );
}

/// The other side of the same rule: after a reset, the SAME envelopes must
/// collapse rather than duplicate — which is the whole reason a reset could not
/// be applied for three sessions.
#[test]
fn the_same_envelopes_after_a_reset_relink_instead_of_duplicating() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);
    lm_sync::apply(
        conn,
        &b,
        1,
        1,
        &pass,
        1_787_000_000,
        lm_sync::reset::Dedupe::Never,
    )
    .expect("first");

    lm_sync::reset::drop_local_uids(conn, 1).expect("drop");
    let applied = lm_sync::apply(
        conn,
        &b,
        1,
        1,
        &pass,
        1_787_000_100,
        lm_sync::reset::Dedupe::AfterReset,
    )
    .expect("re-sync");

    assert_eq!(applied.relinked.len(), 4, "all four must re-link");
    assert_eq!(
        count(conn, "SELECT count(*) FROM messages"),
        4,
        "a reset must not duplicate the mailbox"
    );
    assert_eq!(
        count(
            conn,
            "SELECT count(*) FROM message_mailboxes WHERE mailbox_id = 1"
        ),
        4,
        "and they are filed again"
    );
}

/// ⚠⚠ **A PASS IS ALL-OR-NOTHING, AND UNTIL 2026-08-29 IT WAS NOT.**
/// `apply_pass` inserts the messages, reconciles, then advances `uid_next`, and
/// neither it nor `lm_store::Writer::write` opened a transaction — `write`'s doc
/// leaves the boundary to the closure and the closure did not take one. Four `?`
/// operators sit between the insert and the advance.
///
/// ❗ MEASURED CONSEQUENCE, not a worry. With the messages committed and
/// `uid_next` unmoved, `engine.rs` requeues the job — *"a failure is retried
/// rather than forgotten"* — and the retry re-fetches the same UIDs. On an
/// incremental pass `Dedupe` is `Never`, correctly, because a repeated UID would
/// otherwise be a genuinely duplicated delivery. The run that proved it:
/// `status=Incremental relinked=[] stored=[5,6,7,8] before=4 after=8` — every
/// message stored a second time.
///
/// ⚠ THE FIRST-SYNC CASE IS ALREADY SAFE and this is deliberately not it: a
/// first pass that dies before `save_state` leaves `uidvalidity` unset, so the
/// retry is a RESET pass and `Dedupe::AfterReset` relinks. Measured before this
/// test was written, and it is why the claim is about INCREMENTAL passes only.
///
/// ⚠ The failure is induced with a trigger rather than by rolling a column back
/// afterwards. Rolling it back models the STATE a crash leaves, which no
/// transaction can prevent; a trigger makes `save_state` actually fail, which is
/// the thing the transaction has to survive.
#[test]
fn a_pass_that_fails_before_saving_its_state_stores_nothing() {
    let pass = recorded_pass();
    let (dir, s) = store();
    let conn = s.conn();
    let b = blobs(&dir);

    // `save_state`'s UPDATE now aborts — standing in for the SQLITE_BUSY that
    // reaches this line in production.
    conn.execute_batch(
        "CREATE TRIGGER no_state_save BEFORE UPDATE OF uid_next ON mailboxes
         BEGIN SELECT RAISE(ABORT, 'save_state failed'); END;",
    )
    .expect("trigger");

    let failed = lm_sync::driver::apply_pass(conn, &b, 1, &plan_after(conn), &pass, 1_787_000_000);
    assert!(
        failed.is_err(),
        "the pass must fail — otherwise this proves nothing"
    );
    assert_eq!(
        count(conn, "SELECT COUNT(*) FROM messages"),
        0,
        "a pass that could not save its state left its messages behind, and the \
         engine's retry will store them a second time"
    );

    // The retry, once whatever failed has stopped failing.
    conn.execute_batch("DROP TRIGGER no_state_save;")
        .expect("drop");
    lm_sync::driver::apply_pass(conn, &b, 1, &plan_after(conn), &pass, 1_787_000_100)
        .expect("the retry succeeds");
    let stored = count(conn, "SELECT COUNT(*) FROM messages");
    assert!(stored > 0, "the retry must actually store the mail");
    eprintln!("after a failed pass and a clean retry: {stored} messages");
}
