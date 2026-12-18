//! What the publish transaction actually costs, measured rather than inherited.
//!
//! # Why this exists
//!
//! [recompute-schedule-2026-08-13.md](../../../docs/spike/recompute-schedule-2026-08-13.md)
//! measured the published flip at **0.8 ms** over both tables — but what it
//! timed was a one-row `UPDATE collation_state`. `lm-ingest`'s [`publish`] does
//! more than that: it sweeps up rows written after the chunked pass went by, and
//! then re-checks that nothing is left. Concretely, inside the exclusive window:
//!
//!   * `SELECT ... FROM messages WHERE <slot> IS NULL`
//!   * `UPDATE message_mailboxes SET <slot> = (...) WHERE <slot> IS NULL`
//!   * two `count(*) ... WHERE <slot> IS NULL`
//!
//! None of those can use the ordering indexes — `<slot>` is not their leading
//! column — so each is a scan. Quoting 0.8 ms for this code would be inheriting
//! a number measured on something else, which is the habit that put an
//! unmeasured `"~0.8-1 s"` into three documents before the real figure turned
//! out to be 1311 ms.
//!
//! # Running it
//!
//! ⚠ Not while anything else is loading the machine — the nine-image matrix runs
//! nine containers, and a timing taken beside it is a timing of the contention.
//!
//! ```sh
//! docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
//!   -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
//!   bash -lc 'export PATH=/root/.cargo/bin:$PATH;
//!             cargo run --release -p lm-ingest --example measure-publish'
//! ```
//!
//! Takes a row count as `$1` (default 200,000 messages, ~1.2 memberships each).

use std::time::Instant;

use lm_ingest::{read_stamp, IngestMessage, Ingestor, Slot, DEFAULT_CHUNK_ROWS};
use lm_store::Store;

const LOCALE: &str = "en-US";

fn main() {
    let n: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(200_000);

    let dir = std::env::temp_dir().join(format!("lm-ingest-measure-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(dir.join("measure.db")).expect("open");
    let conn = store.conn();

    conn.execute_batch(
        "INSERT INTO accounts
           (id, uuid, display_name, email, kind, protocol_config, secret_handle,
            sync_policy, state, created_at, updated_at)
         VALUES (1, 'm', 'M', 'm@example.invalid', 'local', '{}', 'none', '{}', '{}', 0, 0);
         INSERT INTO mailboxes (id, account_id, name, path) VALUES (1, 1, 'INBOX', 'INBOX');
         INSERT INTO mailboxes (id, account_id, name, path) VALUES (2, 1, 'Archive', 'Archive');",
    )
    .expect("fixture");

    // A deterministic spread of names, so the keys differ and the indexes are
    // not degenerate. No RNG: a measurement that cannot be repeated exactly is
    // a measurement nobody can check.
    let surnames = [
        "Andersson",
        "Ärger",
        "Bo",
        "Çelik",
        "Dvořák",
        "Émile",
        "Fischer",
        "Größe",
        "Håkon",
        "Ibrahim",
        "Jørgensen",
        "Kowalski",
        "Łukasz",
        "Müller",
        "Nowak",
        "Ökonom",
        "Perez",
        "Quinn",
        "Rossi",
        "Sørensen",
        "Þór",
        "Ürgen",
        "Vasquez",
        "Wang",
        "Ximenes",
        "Yılmaz",
        "Zoe",
        "zoe",
    ];

    let t = Instant::now();
    let ingestor = Ingestor::from_store(conn).expect("ingestor");
    for chunk_start in (0..n).step_by(5_000) {
        let batch: Vec<IngestMessage> = (chunk_start..(chunk_start + 5_000).min(n))
            .map(|i| IngestMessage {
                account_id: 1,
                sender_name: Some(format!("{} {i}", surnames[i % surnames.len()])),
                sender_addr: Some(format!("s{i}@example.invalid")),
                subject: Some(format!("subject {i}")),
                date_received: 1_700_000_000 + i as i64,
                body_state: "none".into(),
                // Every fifth message is in two mailboxes, which is what makes
                // message_mailboxes larger than messages — the Gmail-label case.
                mailbox_ids: if i % 5 == 0 { vec![1, 2] } else { vec![1] },
                fts_body: Some(format!("body of message {i}")),
                ..Default::default()
            })
            .collect();
        ingestor.ingest(conn, &batch, 0).expect("ingest");
    }
    let ingest_ms = t.elapsed().as_secs_f64() * 1e3;

    let messages: i64 = conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .unwrap();
    let memberships: i64 = conn
        .query_row("SELECT count(*) FROM message_mailboxes", [], |r| r.get(0))
        .unwrap();

    // The first fill: active slot, no readers to hide from.
    let t = Instant::now();
    let first = Ingestor::publish_first_stamp(conn, LOCALE, "70.1", DEFAULT_CHUNK_ROWS, 0)
        .expect("first stamp");
    let first_ms = t.elapsed().as_secs_f64() * 1e3;

    // A recompute, with nothing arriving concurrently: the sweep finds nothing
    // and every scan is the pure overhead this program exists to measure.
    let t = Instant::now();
    let quiet = Ingestor::recompute(conn, "sv", "70.1", DEFAULT_CHUNK_ROWS, 1).expect("recompute");
    let quiet_ms = t.elapsed().as_secs_f64() * 1e3;

    // The same, but with one message ingested after the chunked pass would have
    // finished, so the sweep has real work. This is the concurrent-ingest case.
    let live = Ingestor::from_store(conn).expect("ingestor");
    live.ingest(
        conn,
        &[IngestMessage {
            account_id: 1,
            sender_name: Some("Late Arrival".into()),
            sender_addr: Some("late@example.invalid".into()),
            date_received: 1_800_000_000,
            body_state: "none".into(),
            mailbox_ids: vec![1, 2],
            ..Default::default()
        }],
        2,
    )
    .expect("late ingest");
    let t = Instant::now();
    let swept =
        Ingestor::recompute(conn, "de", "70.1", DEFAULT_CHUNK_ROWS, 3).expect("recompute 2");
    let swept_ms = t.elapsed().as_secs_f64() * 1e3;

    let slot = read_stamp(conn).unwrap().unwrap().active_key;
    // first fill -> a, recompute -> b, recompute -> a. Three publishes, not
    // four. (This said `b` until it was run, which is the same arithmetic-in-a-
    // comment habit that got the chunk count wrong.)
    assert_eq!(slot, Slot::A, "the slots did not ping-pong a -> b -> a");

    println!("rows          messages={messages} memberships={memberships}");
    println!("ingest        {ingest_ms:8.1} ms");
    println!(
        "first fill    {first_ms:8.1} ms   ({} msg + {} mm rows, {} chunks, worst chunk {:.1} ms)",
        first.messages, first.mailboxes, first.chunks, first.worst_chunk_ms
    );
    println!(
        "recompute     {quiet_ms:8.1} ms   ({} chunks, worst chunk {:.1} ms, swept {})",
        quiet.chunks, quiet.worst_chunk_ms, quiet.swept
    );
    println!(
        "  + 1 late    {swept_ms:8.1} ms   ({} chunks, worst chunk {:.1} ms, swept {})",
        swept.chunks, swept.worst_chunk_ms, swept.swept
    );

    // The number this program is FOR: the publish transaction on its own, timed
    // separately from the chunked fills it follows. Run twice — once with
    // nothing to sweep, once with a straggler — because the scans happen either
    // way and the sweep's own work is the part that varies.
    println!();
    println!("publish alone (the exclusive window):");
    for label in ["nothing to sweep", "one straggler"] {
        let target = read_stamp(conn).unwrap().unwrap().active_key.other();
        let collator = lm_collate::Collator::open(LOCALE).unwrap();
        lm_ingest::fill(conn, &collator, target, DEFAULT_CHUNK_ROWS).expect("fill");

        // ⚠ AFTER the fill, not before. The first version of this program
        // ingested first and measured `swept 0` — because the chunked pass
        // picks up anything appended above its cursor, which is the design
        // working and not the case this row exists to time. A straggler is a
        // row written once the pass has already finished.
        if label == "one straggler" {
            live.ingest(
                conn,
                &[IngestMessage {
                    account_id: 1,
                    sender_name: Some("Another Late".into()),
                    sender_addr: Some("late2@example.invalid".into()),
                    date_received: 1_800_000_001,
                    body_state: "none".into(),
                    mailbox_ids: vec![1, 2],
                    ..Default::default()
                }],
                4,
            )
            .expect("late 2");
        }

        let t = Instant::now();
        let n = lm_ingest::publish(conn, LOCALE, "70.1", target, &collator, 5).expect("publish");
        println!(
            "  {label:<18} {:8.1} ms   (swept {n})",
            t.elapsed().as_secs_f64() * 1e3
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
