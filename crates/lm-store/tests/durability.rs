use lm_store::operations::{self, NewOperation, OpKind};
use lm_store::Store;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const NOW: i64 = 1_788_500_000;

fn seed_account_and_mailbox(conn: &rusqlite::Connection) {
    conn.execute_batch(
        "INSERT OR IGNORE INTO accounts
           (id, uuid, display_name, email, kind, protocol_config, secret_handle,
            sync_policy, state, created_at, updated_at)
         VALUES (1, 'dur-uuid', 'Durability', 'dur@e.test', 'imap', '{}', 'h', '{}', '{}', 0, 0);
         INSERT OR IGNORE INTO mailboxes (id, account_id, name, path, role, delimiter)
         VALUES (1, 1, 'INBOX', 'INBOX', 'inbox', '/');",
    )
    .expect("seed durability fixtures");
}

#[test]
fn sigkill_worker_entry() {
    let Ok(db_path) = std::env::var("LM_DURABILITY_DB") else {
        return;
    };
    let store = Store::open(Path::new(&db_path)).expect("worker open store");
    let conn = store.conn();
    seed_account_and_mailbox(conn);

    let pid = std::process::id();
    let mut batch: u64 = 0;
    let mut announced = false;

    loop {
        let key = format!("dur:{pid}:{batch}");
        let tx = conn.unchecked_transaction().expect("begin tx");
        let out = operations::enqueue(
            &tx,
            NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::Append,
                target: "Sent".into(),
                payload: format!("From: dur@e.test\r\nSubject: batch {batch}\r\n\r\nhi\r\n")
                    .into_bytes(),
                idempotency_key: key,
            },
            NOW + batch as i64,
        )
        .expect("enqueue");
        if batch % 2 == 1 {
            let _ = operations::mark_in_flight(&tx, out.id).expect("mark_in_flight");
        }
        tx.commit().expect("commit tx");

        if !announced {
            println!("READY");
            std::io::stdout().flush().expect("flush stdout");
            announced = true;
        }
        batch += 1;
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn sigkill_mid_write_preserves_wal_integrity_and_recovers_in_flight_ops() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("durability.db");
    {
        let store = Store::open(&db_path).expect("initial store open");
        seed_account_and_mailbox(store.conn());
    }

    let exe = std::env::current_exe().expect("current_exe");
    let mut seen_total: i64 = 0;

    for iter in 0..5u32 {
        let mut child = Command::new(&exe)
            .env("LM_DURABILITY_DB", &db_path)
            .args(["--exact", "sigkill_worker_entry", "--nocapture"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn durability worker");

        let stdout = child.stdout.take().expect("worker stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut ready = false;
        while Instant::now() < deadline {
            line.clear();
            let n = reader.read_line(&mut line).expect("read READY");
            if n == 0 {
                break;
            }
            if line.trim() == "READY" {
                ready = true;
                break;
            }
        }
        assert!(ready, "iteration {iter}: worker never signaled READY");

        std::thread::sleep(Duration::from_millis(15 + (iter as u64 % 3) * 5));
        child.kill().expect("SIGKILL worker");
        let _ = child.wait();

        let store = Store::open(&db_path).expect("reopen after SIGKILL");
        let conn = store.conn();

        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("integrity_check");
        assert_eq!(
            integrity, "ok",
            "iteration {iter}: WAL corrupt after SIGKILL"
        );

        let _recovered = operations::recover_in_flight(conn).expect("recover_in_flight");
        let remaining_in_flight: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE state = 'InFlight'",
                [],
                |r| r.get(0),
            )
            .expect("count in-flight");
        assert_eq!(
            remaining_in_flight, 0,
            "iteration {iter}: recover_in_flight must clear all InFlight rows"
        );

        let (count, max_seq, min_seq): (i64, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), COALESCE(MAX(seq), 0), COALESCE(MIN(seq), 0)
                   FROM operations WHERE account_id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("seq stats");
        assert!(
            count > seen_total,
            "iteration {iter}: worker must commit at least one op"
        );
        seen_total = count;
        assert_eq!(min_seq, 1);
        assert_eq!(
            max_seq, count,
            "iteration {iter}: seq must stay dense without gaps or duplicates"
        );

        let existing_key: String = conn
            .query_row(
                "SELECT idempotency_key FROM operations ORDER BY id LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("sample idempotency_key");
        let replay = operations::enqueue(
            conn,
            NewOperation {
                account_id: 1,
                mailbox_id: Some(1),
                kind: OpKind::SetFlags,
                target: "1".into(),
                payload: br#"{"add":["\\Seen"],"remove":[]}"#.to_vec(),
                idempotency_key: existing_key,
            },
            NOW,
        )
        .expect("replay enqueue");
        assert!(
            replay.coalesced_into.is_some(),
            "iteration {iter}: replay must coalesce by idempotency_key"
        );

        let mut stmt = conn
            .prepare("SELECT seq FROM operations WHERE account_id = 1 ORDER BY seq")
            .expect("prepare seq");
        let seqs: Vec<i64> = stmt
            .query_map([], |r| r.get(0))
            .expect("query seq")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect seq");
        let unique: HashSet<i64> = seqs.iter().copied().collect();
        assert_eq!(unique.len(), seqs.len());
    }
}
