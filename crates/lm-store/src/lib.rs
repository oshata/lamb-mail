//! The store — [06](../../../docs/06-data-model.md).
//!
//! One SQLite database per user profile. **Nothing else opens the file.**
//!
//! This module covers opening it correctly: the pragma set, the forward-only
//! migration runner, the downgrade guard, and — since session 6 — the
//! single-writer discipline of [02 §5](../../../docs/02-architecture.md):
//! [`Writer`], [`WriterTask`] and [`ReaderPool`].
//!
//! ⚠ **This paragraph said "the single-writer discipline is not here yet" until
//! 2026-08-20, and `Writer` had been forty lines below it for four sessions.**
//! Corrected in place rather than deleted, because the failure is the point:
//! every defect session 10 found was a property true in a comment and false in
//! the code, and a module header is the comment a reader trusts most and checks
//! least. The reasoning it gave — that the discipline needed an async runtime
//! and that the decision was worth making with the first concurrent caller —
//! was sound, and was acted on; only the status line rotted.
//!
//! # Why pragmas are verified rather than set
//!
//! `PRAGMA journal_mode = WAL` is a *request*. On a filesystem that cannot
//! support WAL — an NFS or SMB home directory, which is not exotic — SQLite
//! quietly stays in `delete` mode and returns that as the result of the
//! statement. Every write still works, so nothing looks wrong, and the
//! concurrency model the rest of the application is built on is simply absent.
//! Each pragma here is therefore read back and disagreement is an error at
//! open time, where it can be reported, rather than a mystery under load.
//!
//! `foreign_keys` deserves the same treatment for a different reason: it is
//! **per-connection and off by default**, so a connection that forgets it
//! accepts orphan rows into a schema whose `ON DELETE CASCADE` clauses read as
//! though they are being enforced.

#![forbid(unsafe_code)]

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Connection;

pub mod drafts;
pub mod operations;
pub mod retention;

/// One embedded migration.
///
/// ⚠ A struct rather than a tuple because of [`Migration::destructive`]: a bare
/// `bool` in a four-field tuple is exactly the field that gets copied along
/// with the line above it and never looked at again, and this one decides
/// whether the user's mail is snapshotted before it is rewritten.
struct Migration {
    /// Explicit, so a file cannot be reordered or removed without the mismatch
    /// being visible.
    version: i32,
    name: &'static str,
    sql: &'static str,
    /// 06 §4: *"Any migration that drops or rewrites a column copies
    /// `store.db` to `store.db.pre-NNNN` first and keeps it for 7 days."*
    ///
    /// ⚠⚠ Set this when the migration drops or rewrites **anything with
    /// contents** — a table as much as a column. 0002 rebuilds two tables and
    /// is `false` because it proves them empty first with a `CHECK` constraint
    /// that aborts the transaction otherwise; that is a stronger guarantee than
    /// a snapshot, not a weaker one, and it is the only reason the flag is not
    /// set there. An additive `ALTER TABLE ... ADD COLUMN` never needs it.
    destructive: bool,
}

/// Migrations, embedded so the binary carries its own schema.
///
/// Ordered and forward-only.
const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "0001_initial",
        sql: include_str!("../migrations/0001_initial.sql"),
        destructive: false,
    },
    Migration {
        version: 2,
        name: "0002_message_ordering",
        sql: include_str!("../migrations/0002_message_ordering.sql"),
        // Rebuilds `messages` and `message_mailboxes`, but only after
        // `_0002_guard` has proved both empty — see the file.
        destructive: false,
    },
    Migration {
        version: 3,
        name: "0003_remote_content_allowlist",
        sql: include_str!("../migrations/0003_remote_content_allowlist.sql"),
        destructive: false,
    },
    Migration {
        version: 4,
        name: "0004_uid_scan_stamp",
        sql: include_str!("../migrations/0004_uid_scan_stamp.sql"),
        destructive: false,
    },
    Migration {
        version: 5,
        name: "0005_retention",
        sql: include_str!("../migrations/0005_retention.sql"),
        // `DROP TABLE messages_fts` on a table that has contents.
        destructive: true,
    },
    Migration {
        version: 6,
        name: "0006_recipient_columns",
        sql: include_str!("../migrations/0006_recipient_columns.sql"),
        // Drops `messages_fts` again, and this time the table may have rows:
        // everything synced since 0005 is in it.
        destructive: true,
    },
    Migration {
        version: 7,
        name: "0007_smart_mailboxes",
        sql: include_str!("../migrations/0007_smart_mailboxes.sql"),
        // Purely additive — a new table and two indexes on it.
        destructive: false,
    },
    Migration {
        version: 8,
        name: "0008_fts_body",
        sql: include_str!("../migrations/0008_fts_body.sql"),
        // ⚠ Additive: two columns and a partial index. It does NOT touch
        // `messages_fts`, which is the whole point of it — 0005 and 0006 each
        // dropped that table and could not repopulate it, and this migration
        // exists so that a rebuild becomes possible rather than performing one.
        destructive: false,
    },
    Migration {
        version: 9,
        name: "0009_message_refs",
        sql: include_str!("../migrations/0009_message_refs.sql"),
        // ⚠ Additive: one table, one index, and a backfill that only INSERTs.
        // It reads `messages` and writes nothing back to it, so a store that
        // fails part-way through leaves the messages table untouched.
        destructive: false,
    },
    Migration {
        version: 10,
        name: "0010_mailbox_threads",
        sql: include_str!("../migrations/0010_mailbox_threads.sql"),
        // ⚠ Additive in the same sense as 0009: one table, one index, a
        // backfill that only INSERTs, and four TRIGGERS. It reads `messages`
        // and `message_mailboxes` and writes neither, so a store that fails
        // part-way through leaves the mail untouched.
        //
        // ⚠⚠ The triggers are the part to think about on a downgrade. They
        // reference `mailbox_threads`, so a build that dropped the table while
        // leaving them would make every membership write fail. Migrations are
        // forward-only and the downgrade guard refuses an older binary against
        // a newer store, which is exactly the case this would be.
        destructive: false,
    },
    Migration {
        version: 11,
        name: "0011_operations",
        sql: include_str!("../migrations/0011_operations.sql"),
        // ⚠ Purely additive: one new table and three indexes. It reads nothing
        // and writes nothing that already exists, so a store that fails
        // part-way through leaves the mail untouched. No triggers, unlike 0010
        // — this table has exactly one writer and shadows nothing.
        destructive: false,
    },
    Migration {
        version: 12,
        name: "0012_drafts",
        sql: include_str!("../migrations/0012_drafts.sql"),
        // ⚠ Purely additive: one new table and one index for local draft auto-save.
        destructive: false,
    },
    Migration {
        version: 13,
        name: "0013_rules_and_junk",
        sql: include_str!("../migrations/0013_rules_and_junk.sql"),
        // ⚠ Purely additive: three tables for deterministic rules and local junk classifier.
        destructive: false,
    },
    Migration {
        version: 14,
        name: "0014_calendar_and_contacts",
        sql: include_str!("../migrations/0014_calendar_and_contacts.sql"),
        // ⚠ Purely additive: calendar and contacts tables + indices (06 §3.5–3.6).
        destructive: false,
    },
    Migration {
        version: 15,
        name: "0015_llm_and_mcp",
        sql: include_str!("../migrations/0015_llm_and_mcp.sql"),
        // ⚠ Purely additive: provider profiles, usage, MCP servers/permissions,
        // audit log, message embeddings, and opt-in AI settings.
        destructive: false,
    },
    Migration {
        version: 16,
        name: "0016_automation",
        sql: include_str!("../migrations/0016_automation.sql"),
        // ⚠ Purely additive: automations, automation_runs, and pending_approvals (06 §3.7, 09).
        destructive: false,
    },
];

/// The schema version this build expects.
pub fn expected_version() -> i32 {
    MIGRATIONS.last().map(|m| m.version).unwrap_or(0)
}

/// The suffix 06 §4 gives a pre-migration snapshot, for `version`.
///
/// Exposed so the sweep that enforces the *"keeps it for 7 days"* half of the
/// rule recognises the same names this half writes, rather than carrying a
/// second copy of the format string.
pub fn snapshot_suffix(version: i32) -> String {
    format!(".pre-{version:04}")
}

/// 06 §4: a pre-migration snapshot is kept for 7 days.
pub const SNAPSHOT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug)]
pub enum StoreError {
    /// The store was written by a newer build. 06 §4: downgrade is not
    /// supported, and the app refuses rather than corrupting it.
    TooNew {
        found: i32,
        expected: i32,
    },
    /// A pragma did not take effect. Named individually because "the database
    /// is not in WAL mode" and "foreign keys are off" have different causes.
    Pragma {
        name: &'static str,
        want: String,
        got: String,
    },
    Sql(rusqlite::Error),
    Io(std::io::Error),
    /// The writer thread is no longer accepting work — it was shut down, or it
    /// died. Distinguished from a panic so the two are not conflated.
    WriterGone,
    /// A write closure panicked. The writer survived it; this call did not.
    WriterPanicked,
    /// The reader pool is no longer accepting work.
    ReaderGone,
    /// A read closure panicked. The reader thread survived it; this call did not.
    ReaderPanicked,
    /// The operation's [`tokio_util::sync::CancellationToken`] fired. **Not an error condition** —
    /// it is the caller getting what it asked for, and it is a distinct variant
    /// precisely so a caller can tell "you cancelled this" apart from "the query
    /// failed". Conflating the two is how a cancelled search ends up showing the
    /// user an error toast.
    Cancelled,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::TooNew { found, expected } => write!(
                f,
                "this store was created by a newer version of Lamb Mail \
                 (schema v{found}, this build understands v{expected}). \
                 Downgrading is not supported; use the newer version, \
                 or move the store aside to start fresh."
            ),
            StoreError::Pragma { name, want, got } => write!(
                f,
                "PRAGMA {name} did not take effect: wanted `{want}`, got `{got}`. \
                 The database is usable but not in the state the application \
                 assumes; on a network filesystem this is expected and WAL is \
                 unavailable."
            ),
            StoreError::Sql(e) => write!(f, "sqlite: {e}"),
            StoreError::Io(e) => write!(f, "io: {e}"),
            StoreError::WriterGone => f.write_str("the store writer is no longer running"),
            StoreError::WriterPanicked => {
                f.write_str("a write panicked; the writer survived and other writes are unaffected")
            }
            StoreError::ReaderGone => f.write_str("the store reader pool is no longer running"),
            StoreError::ReaderPanicked => {
                f.write_str("a read panicked; the reader survived and other reads are unaffected")
            }
            StoreError::Cancelled => f.write_str("the operation was cancelled"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e)
    }
}

/// The pragma set, applied and then read back, for **one** connection.
///
/// A free function rather than a method because the reader pool has to apply
/// exactly this to every one of its connections, and the way that goes wrong is
/// a second copy that drifts. `foreign_keys` is the one that makes this
/// load-bearing: it is **per-connection and off by default**, so a reader that
/// skipped this would happily read through a schema whose `ON DELETE CASCADE`
/// clauses it is not enforcing — and reads would look completely normal.
fn apply_pragmas(conn: &Connection) -> Result<(), StoreError> {
    // journal_mode returns the mode it ended up in, which is the whole
    // reason it is queried rather than executed.
    let journal: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;

    // An in-memory database cannot do WAL and reports `memory`. That is
    // correct behaviour rather than a failure, and tests use real files
    // precisely so this check is not weakened to accommodate them.
    if journal.to_lowercase() != "wal" && journal.to_lowercase() != "memory" {
        return Err(StoreError::Pragma {
            name: "journal_mode",
            want: "wal".into(),
            got: journal,
        });
    }

    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -64000;
         PRAGMA mmap_size = 268435456;
         PRAGMA temp_store = MEMORY;
         PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA wal_autocheckpoint = 4000;",
    )?;

    // Verified, not assumed. `foreign_keys` is per-connection and silently
    // a no-op inside a transaction, which is exactly the kind of failure
    // that shows up months later as orphan rows.
    for (name, want) in [
        ("foreign_keys", 1_i64),
        ("synchronous", 1), // NORMAL
        ("busy_timeout", 5000),
    ] {
        let got: i64 = conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))?;
        if got != want {
            return Err(StoreError::Pragma {
                name: match name {
                    "foreign_keys" => "foreign_keys",
                    "synchronous" => "synchronous",
                    _ => "busy_timeout",
                },
                want: want.to_string(),
                got: got.to_string(),
            });
        }
    }
    Ok(())
}

pub struct Store {
    conn: Connection,
    path: PathBuf,
}

impl Store {
    /// Opens (creating if absent) and brings the schema up to date.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(&path)?;
        apply_pragmas(&conn)?;
        let mut store = Store { conn, path };
        store.migrate()?;
        Ok(store)
    }

    /// The path this store was opened from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Escape hatch for callers that need raw SQL. Temporary: it exists so the
    /// migration and pragma work can be tested and used before the typed query
    /// layer exists, and it is the thing to remove once that lands — 06 says
    /// nothing outside `lm-store` opens the database, and a public
    /// `Connection` is how that stops being true by accident.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// The journal mode actually in force, for reporting.
    pub fn journal_mode(&self) -> Result<String, StoreError> {
        Ok(self
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?)
    }

    /// The schema version actually on disk.
    pub fn schema_version(&self) -> Result<i32, StoreError> {
        self.user_version()
    }

    /// Proves FTS5 works **in this build, on this machine**, without leaving a
    /// row behind.
    ///
    /// FTS5 is a compile-time option. `bundled` is supposed to guarantee it,
    /// but "supposed to" is the part worth checking on a binary that has to run
    /// on nine distributions — and a missing tokenizer or a virtual-table
    /// module that failed to register shows up here as a clean `false` rather
    /// than as a confusing error the first time a user searches.
    ///
    /// The probe runs inside a transaction that is always rolled back, so the
    /// user's index is untouched. Doing this against the real store rather than
    /// a scratch database is deliberate: it is the real file, on the real
    /// filesystem, that has to work.
    pub fn fts5_probe(&self) -> Result<bool, StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO messages_fts
               (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
             VALUES (?1, 'probe subject', 'probe sender', '', '', 'probe body', '')",
            [i64::MAX],
        )?;
        let hits: i64 = tx.query_row(
            "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'probe'",
            [],
            |r| r.get(0),
        )?;
        tx.rollback()?;
        Ok(hits >= 1)
    }

    fn user_version(&self) -> Result<i32, StoreError> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Forward-only, one transaction per migration, `user_version` bumped
    /// inside that same transaction.
    ///
    /// Bumping it separately would leave a window where the statements have
    /// been applied and the version has not, and the next run would apply them
    /// twice — which for `CREATE TABLE` means a hard failure on a database
    /// that is actually fine.
    fn migrate(&mut self) -> Result<(), StoreError> {
        let current = self.user_version()?;
        let expected = expected_version();

        // 06 §4: checked before any statement runs.
        if current > expected {
            return Err(StoreError::TooNew {
                found: current,
                expected,
            });
        }

        for m in MIGRATIONS {
            let (version, name, sql) = (&m.version, &m.name, &m.sql);
            if *version <= current {
                continue;
            }
            // ⚠ Before the transaction, and it has to be: `VACUUM INTO` cannot
            // run inside one. That also means the snapshot is not rolled back
            // if the migration fails — which is the right way round. A snapshot
            // left beside a store that is still at the old version costs disk;
            // a migration that half-applied with no snapshot costs mail.
            //
            // ⚠⚠ `current > 0` is NOT an optimisation. A store at version 0 is
            // one this process has just created: there is no prior state, so
            // the snapshot would be a copy of an empty database — and every
            // fresh install would ship with one beside it, which reads to a
            // user as though something had already gone wrong. 06 §4's rule
            // protects existing data, and at version 0 there is none.
            if m.destructive && current > 0 {
                self.snapshot_before(*version)?;
            }
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql).map_err(|e| {
                // Naming the migration matters: "syntax error near X" without
                // it means reading every file to find which one.
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(1),
                    Some(format!("migration {name} failed: {e}")),
                )
            })?;
            // Not parameterisable; `version` is a compile-time constant from
            // MIGRATIONS, never user input.
            tx.pragma_update(None, "user_version", *version)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// 06 §4's pre-migration snapshot: `store.db` → `store.db.pre-NNNN`.
    ///
    /// ⚠⚠ **`VACUUM INTO`, NOT `std::fs::copy`, AND THE DIFFERENCE IS INVISIBLE
    /// TO EVERY OBVIOUS TEST.** This store is in WAL mode (06 §2), so committed
    /// pages live in `store.db-wal` until a checkpoint moves them. Copying
    /// `store.db` alone yields a file that opens cleanly, reports a schema, and
    /// is missing every page written since the last checkpoint — for a store
    /// opened seconds ago, that is all of them. A test asserting the backup
    /// EXISTS passes against that; a test asserting it CONTAINS THE ROWS is the
    /// one that fails, and it is the one written below.
    ///
    /// `VACUUM INTO` asks SQLite for a consistent single-file image of the
    /// database as this connection sees it, WAL included, with no second file
    /// to keep alongside it — which is also what makes the snapshot a thing a
    /// user can copy somewhere and open.
    ///
    /// ⚠ The target is removed first because `VACUUM INTO` refuses to write a
    /// file that already exists. That only arises when a destructive migration
    /// failed and is being retried, and in that case the fresh snapshot is of
    /// the same unmigrated store — so overwriting loses nothing.
    fn snapshot_before(&self, version: i32) -> Result<(), StoreError> {
        let target = self.snapshot_path(version);
        if target.exists() {
            std::fs::remove_file(&target)?;
        }
        // Bound, not formatted into the SQL: a store path is not under this
        // module's control and `VACUUM INTO` takes an ordinary text expression.
        self.conn
            .execute("VACUUM INTO ?1", [target.to_string_lossy().as_ref()])?;
        Ok(())
    }

    /// Where [`Store::snapshot_before`] writes, for `version`.
    fn snapshot_path(&self, version: i32) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(snapshot_suffix(version));
        self.path.with_file_name(name)
    }
}

// ---------------------------------------------------------------------------
// Single-writer discipline — 02 §4.
// ---------------------------------------------------------------------------

/// A job handed to the writer thread.
type Job = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

/// A cloneable handle to the one task allowed to write.
///
/// **Every write in the application goes through here.** SQLite in WAL mode
/// takes many concurrent readers but exactly one writer, and the usual way to
/// discover that is `SQLITE_BUSY` under load — a failure that depends on
/// timing, appears first in production, and gets "fixed" by retry loops that
/// paper over an unclear transaction boundary. Serialising writes through one
/// owner removes the class rather than handling it.
///
/// The second benefit is the one 02 §4 actually leads with: batching becomes
/// natural. A sync pass touching 5,000 messages hands the writer **one**
/// closure that opens one transaction, instead of 5,000 independent writes
/// racing each other.
#[derive(Clone)]
pub struct Writer {
    tx: tokio::sync::mpsc::Sender<Job>,
}

impl Writer {
    /// Runs `f` on the writer's connection and waits for its result.
    ///
    /// The closure receives `&mut Connection`, so it can open a transaction and
    /// decide its own boundary. That is deliberate: a `write_one_row` API would
    /// make the batching case awkward and the awkward path is the one that ends
    /// up issuing 5,000 transactions.
    pub async fn write<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
    {
        let (reply, wait) = tokio::sync::oneshot::channel();

        let job: Job = Box::new(move |conn| {
            // A panic in one caller's closure must not take the writer with it.
            // Without this, a single bad write kills the thread and every
            // future write in the process fails with "writer is gone" — an
            // error that points nowhere near the code that caused it.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(conn)));
            let _ = reply.send(result.unwrap_or_else(|_| Err(StoreError::WriterPanicked)));
        });

        self.tx
            .send(job)
            .await
            .map_err(|_| StoreError::WriterGone)?;
        wait.await.map_err(|_| StoreError::WriterGone)?
    }

    /// Blocking form, for callers that are not in async context.
    pub fn write_blocking<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
    {
        let (reply, wait) = std::sync::mpsc::channel();
        let job: Job = Box::new(move |conn| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(conn)));
            let _ = reply.send(result.unwrap_or_else(|_| Err(StoreError::WriterPanicked)));
        });
        self.tx
            .blocking_send(job)
            .map_err(|_| StoreError::WriterGone)?;
        wait.recv().map_err(|_| StoreError::WriterGone)?
    }
}

/// The writer thread plus the handle to it.
///
/// Holding this keeps the thread alive. Shutdown is **explicit and does not
/// depend on every handle being dropped** — an earlier version joined the
/// thread and relied on the channel closing, which deadlocks the moment any
/// `Writer` clone is still alive. That is not a hypothetical: handles are meant
/// to be cloned and held, so "shut down once nobody holds one" is a condition
/// the caller cannot easily arrange or verify.
pub struct WriterTask {
    writer: Writer,
    stop: std::sync::Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl WriterTask {
    pub fn handle(&self) -> Writer {
        self.writer.clone()
    }

    /// Stops accepting new work, finishes what is queued, and joins.
    ///
    /// Writes already in the queue still run: discarding them would be data
    /// loss that looks like a clean exit. Writes submitted after this returns
    /// fail with [`StoreError::WriterGone`] rather than hanging.
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The thread may be parked in `blocking_recv` with an empty queue,
        // where the flag alone will never reach it. A no-op job wakes it so it
        // can observe the flag. If the queue is full the send fails, which is
        // fine — a full queue means the thread is working and will see the flag
        // as soon as it drains.
        let _ = self
            .writer
            .tx
            .try_send(Box::new(|_conn: &mut Connection| {}));
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WriterTask {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

impl Store {
    /// Consumes the store and moves its connection onto a dedicated writer
    /// thread, per 02 §4.
    ///
    /// A plain OS thread rather than a runtime task: SQLite writes block, and a
    /// task that blocks for the life of the process is a runtime worker that is
    /// never available for anything else.
    ///
    /// `depth` bounds the queue. Unbounded would let a runaway producer buy
    /// memory instead of applying backpressure, which turns a slow disk into an
    /// OOM rather than a slow sync.
    pub fn into_writer(self, depth: usize) -> WriterTask {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Job>(depth.max(1));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let mut conn = self.conn;

        let join = std::thread::Builder::new()
            .name("lm-store-writer".into())
            .spawn(move || {
                while let Some(job) = rx.blocking_recv() {
                    job(&mut conn);
                    // Checked AFTER running the job, so work already queued at
                    // shutdown still completes.
                    if thread_stop.load(Ordering::SeqCst) {
                        // `close` stops new sends — they fail with WriterGone —
                        // while still yielding everything already buffered.
                        //
                        // Draining here is what makes the promise above true.
                        // Breaking straight out would run the job in hand and
                        // silently discard the rest of the queue, which is the
                        // data loss this shutdown path exists to avoid.
                        rx.close();
                        while let Some(queued) = rx.blocking_recv() {
                            queued(&mut conn);
                        }
                        break;
                    }
                }
                // Dropping the receiver is what makes later sends fail fast
                // with WriterGone instead of queueing into a void.
                drop(rx);
            })
            .expect("spawn writer thread");

        WriterTask {
            writer: Writer { tx },
            stop,
            join: Some(join),
        }
    }
}

// ---------------------------------------------------------------------------
// The reader pool, and cancellation — 02 §4.
// ---------------------------------------------------------------------------

/// SQLite VM instructions between cancellation checks inside a running query.
///
/// This is the resolution of in-flight cancellation: a query notices roughly
/// every this-many opcodes. Small enough that a cancelled search stops
/// promptly, large enough that the check is noise next to the work.
const PROGRESS_OPS: std::ffi::c_int = 1_000;

/// A read handed to a reader thread, with the token that can stop it.
///
/// The token rides alongside the closure rather than inside it because the
/// *thread* needs it too — it is what the progress handler consults, and the
/// handler has to be armed before the closure runs.
struct ReadJob {
    token: tokio_util::sync::CancellationToken,
    run: Box<dyn FnOnce(&Connection) + Send + 'static>,
}

/// Maps SQLite's "you interrupted me" into [`StoreError::Cancelled`].
///
/// Nothing else in this crate calls `sqlite3_interrupt`, so an
/// `OperationInterrupted` can only have come from our own progress handler
/// returning `true`, which it only does when the token has fired.
fn map_interrupt<T>(r: Result<T, StoreError>) -> Result<T, StoreError> {
    match r {
        Err(StoreError::Sql(rusqlite::Error::SqliteFailure(e, _)))
            if e.code == rusqlite::ErrorCode::OperationInterrupted =>
        {
            Err(StoreError::Cancelled)
        }
        other => other,
    }
}

/// A cloneable handle to the reader pool.
#[derive(Clone)]
pub struct Reader {
    tx: tokio::sync::mpsc::Sender<ReadJob>,
}

impl Reader {
    /// Runs `f` on one of the pool's connections and waits for its result.
    ///
    /// `token` cancels at two points, and both are needed:
    ///
    /// 1. **Before the query starts.** A cancelled job is discarded without
    ///    touching SQLite at all. This is the common case and the cheap one —
    ///    search-as-you-type queues a query per keystroke, and all but the last
    ///    are stale before a thread ever reaches them.
    /// 2. **While the query runs.** A query already executing is stopped by the
    ///    progress handler, which the reader thread arms from this same token.
    ///    Without this, cancelling a search that has already begun scanning a
    ///    large FTS index does nothing until it finishes — the user experiences
    ///    the cancel as ignored.
    ///
    /// Note what cancelling does **not** do: it does not make this call return
    /// early while every reader is busy. A queued job is only inspected when a
    /// thread reaches it, so `read` on a saturated pool waits for a thread even
    /// if the token is already cancelled. That is deliberate — a caller who
    /// must not wait drops this future, which is exactly what `tokio::select!`
    /// on their own token does, and the job is then discarded on dequeue
    /// without touching SQLite either way.
    pub async fn read<T, F>(
        &self,
        token: &tokio_util::sync::CancellationToken,
        f: F,
    ) -> Result<T, StoreError>
    where
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
    {
        let (reply, wait) = tokio::sync::oneshot::channel();
        let job = self.build(token, f, move |out| {
            let _ = reply.send(out);
        });
        self.tx
            .send(job)
            .await
            .map_err(|_| StoreError::ReaderGone)?;
        wait.await.map_err(|_| StoreError::ReaderGone)?
    }

    /// Blocking form, for callers that are not in async context.
    pub fn read_blocking<T, F>(
        &self,
        token: &tokio_util::sync::CancellationToken,
        f: F,
    ) -> Result<T, StoreError>
    where
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
    {
        let (reply, wait) = std::sync::mpsc::channel();
        let job = self.build(token, f, move |out| {
            let _ = reply.send(out);
        });
        self.tx
            .blocking_send(job)
            .map_err(|_| StoreError::ReaderGone)?;
        wait.recv().map_err(|_| StoreError::ReaderGone)?
    }

    /// Shared body of the two forms above, so the cancellation and panic
    /// semantics cannot differ between them.
    fn build<T, F, S>(&self, token: &tokio_util::sync::CancellationToken, f: F, send: S) -> ReadJob
    where
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
        S: FnOnce(Result<T, StoreError>) + Send + 'static,
    {
        let token = token.clone();
        let checked = token.clone();
        ReadJob {
            token,
            run: Box::new(move |conn| {
                // Re-checked here rather than only on the thread, so the
                // guarantee "a cancelled read never touches SQLite" belongs to
                // the closure that would have done the touching.
                let out = if checked.is_cancelled() {
                    Err(StoreError::Cancelled)
                } else {
                    // A panic in one caller's closure must not take the reader
                    // thread with it — the pool would silently lose a thread and
                    // every later read would contend for the remainder.
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(conn))) {
                        Ok(r) => map_interrupt(r),
                        Err(_) => Err(StoreError::ReaderPanicked),
                    }
                };
                send(out);
            }),
        }
    }
}

/// Sizing for [`Store::split`].
///
/// The defaults are 02 §4's table: eight reader threads, bounded queues.
pub struct PoolConfig {
    /// Reader threads. 02 §4 specifies 8.
    pub readers: usize,
    /// Bound on queued reads. Full means the caller waits, which is the point.
    pub read_depth: usize,
    /// Bound on queued writes.
    pub write_depth: usize,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            readers: 8,
            read_depth: 256,
            write_depth: 64,
        }
    }
}

/// The reader threads, and the handle to them.
///
/// # Why threads rather than `spawn_blocking`
///
/// 02 §4's table says "`spawn_blocking` — SQLite queries — 8 threads, bounded
/// queue". Taken literally that is not implementable: tokio's blocking pool is
/// **process-wide**, defaults to 512 threads, and its queue is unbounded, so
/// neither the sizing nor the bound in that row survives contact with it. Both
/// properties would have to be re-imposed on top with a semaphore, at which
/// point the pool underneath is doing nothing.
///
/// The sizing and the bound are the substance of that row; `spawn_blocking` is
/// the mechanism, and it is the wrong one here for a second reason: a reader has
/// to **own** its `Connection` for the life of the process. Connections are not
/// `Sync`, and opening one per query would re-run the whole pragma set — eight
/// `PRAGMA` round trips — on every read.
///
/// This is the same conclusion `into_writer` reached, for the same reason, and
/// it keeps the crate free of a runtime dependency.
pub struct ReaderPool {
    reader: Reader,
    stop: std::sync::Arc<AtomicBool>,
    joins: Vec<std::thread::JoinHandle<()>>,
}

impl ReaderPool {
    /// Opens `threads` connections against an already-migrated store.
    fn open(path: &Path, threads: usize, depth: usize) -> Result<Self, StoreError> {
        let threads = threads.max(1);
        let (tx, rx) = tokio::sync::mpsc::channel::<ReadJob>(depth.max(1));

        // One queue, N consumers. tokio's receiver is single-consumer, so the
        // threads share it under a mutex. The lock is held across
        // `blocking_recv` — that is the parking spot, and it is deliberate: it
        // is released before the job runs, so what is serialised is the
        // *handing out* of work and never the work itself. One mutex acquire
        // per query is noise beside a SQLite query.
        let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
        let stop = std::sync::Arc::new(AtomicBool::new(false));

        // Every connection is opened and pragma'd BEFORE any thread is spawned,
        // so a failure here returns an error rather than leaving a half-built
        // pool with threads already running.
        let mut conns = Vec::with_capacity(threads);
        for _ in 0..threads {
            let conn = Connection::open(path)?;
            apply_pragmas(&conn)?;
            conns.push(conn);
        }

        let mut joins = Vec::with_capacity(threads);
        for (n, mut conn) in conns.into_iter().enumerate() {
            let rx = rx.clone();
            let thread_stop = stop.clone();
            joins.push(
                std::thread::Builder::new()
                    .name(format!("lm-store-reader-{n}"))
                    .spawn(move || {
                        loop {
                            let job = {
                                let mut guard = match rx.lock() {
                                    Ok(g) => g,
                                    // A poisoned lock means another reader
                                    // panicked outside catch_unwind. Leaving is
                                    // correct; the pool reports ReaderGone.
                                    Err(_) => break,
                                };
                                match guard.blocking_recv() {
                                    Some(job) => job,
                                    None => break,
                                }
                            };

                            // Arming is skipped for a job that is already
                            // cancelled: the closure will short-circuit anyway,
                            // and there is no query to interrupt.
                            if !job.token.is_cancelled() {
                                let tok = job.token.clone();
                                // The handler watches the shutdown flag as well
                                // as the caller's token, which is what bounds
                                // `shutdown`. Without it, a query nobody
                                // cancelled — a pathological FTS scan, a
                                // recursive CTE from a malformed search — pins
                                // its thread, and `stop_and_join` waits on that
                                // thread for as long as the query runs. Exit
                                // would hang with no way to tell it from a
                                // deadlock.
                                let stopping = thread_stop.clone();
                                let _ = conn.progress_handler(
                                    PROGRESS_OPS,
                                    Some(move || {
                                        tok.is_cancelled() || stopping.load(Ordering::SeqCst)
                                    }),
                                );
                            }
                            (job.run)(&conn);
                            // Disarmed before the next job: a handler holding a
                            // stale token would cancel an unrelated query.
                            let _ = conn.progress_handler(
                                PROGRESS_OPS,
                                None::<Box<dyn FnMut() -> bool + Send>>,
                            );

                            if thread_stop.load(Ordering::SeqCst) {
                                break;
                            }
                        }
                    })
                    .expect("spawn reader thread"),
            );
        }

        Ok(ReaderPool {
            reader: Reader { tx },
            stop,
            joins,
        })
    }

    pub fn handle(&self) -> Reader {
        self.reader.clone()
    }

    /// Reader threads in the pool.
    pub fn len(&self) -> usize {
        self.joins.len()
    }

    pub fn is_empty(&self) -> bool {
        self.joins.is_empty()
    }

    /// Stops the pool and joins every thread.
    ///
    /// Queued reads are **discarded**, and this is the deliberate asymmetry with
    /// [`WriterTask::shutdown`], which drains. Throwing away a queued write is
    /// data loss dressed as a clean exit; throwing away a queued *query* costs
    /// an answer nobody is waiting for any more. Callers still blocked on one
    /// get [`StoreError::ReaderGone`] rather than hanging.
    ///
    /// A read *already running* is interrupted rather than waited for, so this
    /// is bounded by the progress-handler interval and not by how long the
    /// slowest query in flight happens to take.
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Each thread checks the flag only after finishing a job, so every one
        // of them needs something to finish. Threads parked in `blocking_recv`
        // would otherwise never look.
        for _ in 0..self.joins.len() {
            let _ = self.reader.tx.try_send(ReadJob {
                token: tokio_util::sync::CancellationToken::new(),
                run: Box::new(|_conn| {}),
            });
        }
        for j in self.joins.drain(..) {
            let _ = j.join();
        }
    }
}

impl Drop for ReaderPool {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

impl Store {
    /// Splits an open store into the one writer and the reader pool — 02 §4.
    ///
    /// One call rather than two so the two halves cannot be built against
    /// different pragmas or different files: the readers are opened from the
    /// same path this store migrated, through the same `apply_pragmas`, and
    /// they are opened *first*, so a failure returns an error instead of
    /// leaving a writer thread running with no readers.
    pub fn split(self, cfg: PoolConfig) -> Result<(WriterTask, ReaderPool), StoreError> {
        let pool = ReaderPool::open(&self.path, cfg.readers, cfg.read_depth)?;
        let depth = cfg.write_depth;
        Ok((self.into_writer(depth), pool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    fn store() -> (TempDir, Store) {
        let dir = TempDir::new().expect("temp dir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        (dir, store)
    }

    #[test]
    fn open_creates_the_directory_it_was_given() {
        let dir = TempDir::new().unwrap();
        let nested = dir.path().join("a/b/c/store.db");
        let s = Store::open(&nested).expect("open nested");
        assert!(nested.exists(), "database file was not created");
        assert_eq!(s.path(), nested);
    }

    #[test]
    fn the_pragmas_actually_took_effect() {
        // Every one of these is read back from SQLite rather than trusted,
        // because `PRAGMA` is a request and a refused request is silent.
        let (_d, s) = store();
        let journal: String = s
            .conn()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal.to_lowercase(), "wal");

        let fk: i64 = s
            .conn()
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1, "foreign_keys is per-connection and off by default");

        let sync: i64 = s
            .conn()
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sync, 1, "NORMAL");

        let busy: i64 = s
            .conn()
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(busy, 5000);
    }

    #[test]
    fn foreign_keys_are_enforced_not_merely_declared() {
        // The schema is full of ON DELETE CASCADE. Without this pragma those
        // clauses are decoration, and the test that proves the difference is
        // an insert that must fail.
        let (_d, s) = store();
        let orphan = s.conn().execute(
            "INSERT INTO identities (account_id, display_name, email) VALUES (999, 'x', 'x@y.z')",
            [],
        );
        assert!(orphan.is_err(), "an orphan row was accepted");
    }

    #[test]
    fn cascade_delete_reaches_dependent_rows() {
        let (_d, s) = store();
        seed_account(s.conn());
        s.conn()
            .execute(
                "INSERT INTO identities (account_id, display_name, email)
                 VALUES (1, 'Me', 'me@example.com')",
                [],
            )
            .unwrap();
        s.conn()
            .execute("DELETE FROM accounts WHERE id = 1", [])
            .unwrap();
        let left: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM identities", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "identities survived their account");
    }

    #[test]
    fn migration_runs_once_and_is_idempotent_across_opens() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");
        {
            let s = Store::open(&path).unwrap();
            assert_eq!(s.user_version().unwrap(), expected_version());
        }
        // Re-opening must not replay the migration: CREATE TABLE twice is a
        // hard error, so a passing second open is the assertion.
        let s = Store::open(&path).expect("second open");
        assert_eq!(s.user_version().unwrap(), expected_version());
    }

    #[test]
    fn a_newer_store_is_refused_rather_than_opened() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");
        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .pragma_update(None, "user_version", expected_version() + 5)
                .unwrap();
        }
        match Store::open(&path) {
            Err(StoreError::TooNew { found, expected }) => {
                assert_eq!(found, expected_version() + 5);
                assert_eq!(expected, expected_version());
            }
            Err(other) => panic!("wrong error: {other}"),
            Ok(_) => panic!("a store from the future was opened"),
        }
    }

    #[test]
    fn the_refusal_message_tells_the_user_what_to_do() {
        // 06 §4 asks for "a clear message". A version mismatch the user cannot
        // act on is just a crash with extra steps.
        let msg = StoreError::TooNew {
            found: 9,
            expected: 1,
        }
        .to_string();
        assert!(msg.contains("schema v9"), "{msg}");
        assert!(msg.contains("Downgrading is not supported"), "{msg}");
        assert!(msg.contains("newer version"), "{msg}");
    }

    #[test]
    fn fts5_is_compiled_in_and_actually_searches() {
        // §3.3 depends on FTS5, which is a compile-time option. `bundled`
        // makes it a property of our build — this test is what turns that from
        // an assumption into a fact, and it would fail loudly on a build that
        // linked a host SQLite without it.
        let (_d, s) = store();
        s.conn()
            .execute(
                "INSERT INTO messages_fts
                   (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                 VALUES (1, 'Q3 planning deck', 'Alex Rivera', 'me@example.com', '',
                         'I moved the retention section up front', '')",
                [],
            )
            .unwrap();
        let hits: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'retention'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);

        // `prefix='2 3 4'` is in the schema for the search-as-you-type case.
        let prefix: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'plan*'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(prefix, 1, "prefix query matched nothing");
    }

    #[test]
    fn diacritics_are_folded_by_the_tokenizer() {
        // `remove_diacritics 2` is not decoration: mail is full of names the
        // sender writes with accents and the searcher types without.
        let (_d, s) = store();
        s.conn()
            .execute(
                "INSERT INTO messages_fts
                   (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                 VALUES (1, 'Rückfrage', 'Zoë Müller', '', '', 'schöne Grüße', '')",
                [],
            )
            .unwrap();
        let hits = |term: &str| -> i64 {
            s.conn()
                .query_row(
                    "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                    [term],
                    |r| r.get(0),
                )
                .unwrap()
        };

        for term in ["Ruckfrage", "Muller", "zoe"] {
            assert_eq!(hits(term), 1, "`{term}` should match its accented form");
        }

        // ⚠️ KNOWN GAP, asserted so it cannot regress silently and cannot be
        // mistaken for working. `remove_diacritics 2` strips combining marks —
        // ü→u, ë→e — but ß is a LETTER, not an accented s, so `Grüße` folds to
        // `gruße` and a user typing the very natural `Grusse` finds nothing.
        // The same applies to ø, æ, ł and Turkish dotless ı.
        //
        // The tempting fix is SQLite's ICU tokenizer, and it is the wrong one:
        // spike Finding 12 measured ICU data being ABSENT on one of the nine
        // support images, which would make search results differ by
        // distribution — a worse failure than a consistent gap. Fixing this
        // properly means a folding pass we own, applied identically at index
        // and query time, and it belongs with the search work in 03 §9.
        assert_eq!(
            hits("gruße"),
            1,
            "the folded-but-not-transliterated form should match"
        );
        assert_eq!(
            hits("grusse"),
            0,
            "if this now matches, ß folding has been fixed — delete this assertion \
             and the note in 06 §3.3 rather than leaving a stale warning"
        );
    }

    #[test]
    fn the_unread_query_uses_its_partial_index_instead_of_scanning() {
        // 06 §3.2 says this is the most common query in the app and "must not
        // scan". That is a claim about the plan, so the plan is what the test
        // reads — asserting on rows returned would pass just as well against a
        // full table scan.
        let (_d, s) = store();
        let plan: String = s
            .conn()
            .query_row(
                "EXPLAIN QUERY PLAN
                 SELECT id FROM messages
                 WHERE account_id = 1 AND (flags & 1) = 0
                 ORDER BY date_received DESC LIMIT 50",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains("idx_msg_unread"),
            "unread query did not use the partial index; plan was: {plan}"
        );
        assert!(!plan.contains("SCAN messages"), "plan was a scan: {plan}");
    }

    #[test]
    fn every_table_the_migration_claims_to_create_exists() {
        let (_d, s) = store();
        for table in [
            "accounts",
            "identities",
            "mailboxes",
            "threads",
            "messages",
            "message_mailboxes",
            "message_remote_ids",
            "message_parts",
            "messages_fts",
            "fts_map",
        ] {
            let n: i64 = s
                .conn()
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(n >= 1, "table `{table}` is missing");
        }
    }

    #[test]
    fn the_migration_list_is_ordered_and_has_no_gaps() {
        // A duplicated or reordered version silently skips a migration on an
        // existing store while a fresh one looks perfect, so the failure only
        // ever appears on someone else's machine.
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(
                m.version,
                i as i32 + 1,
                "migration versions must be 1..n in order, with no gaps"
            );
        }
        assert_eq!(expected_version(), MIGRATIONS.len() as i32);
    }

    // --- 0002: the ordering columns, and the index that was a lie ----------

    /// Every column 06 §3 specifies, with the nullability it specifies.
    ///
    /// Transcription is the failure mode here: the DDL is prose in a spec and
    /// SQL in a file, and the two drift by one column without anything
    /// noticing. `notnull` is checked as well as presence because
    /// `sender_display` being NOT NULL is what makes
    /// `sender_sort_key == ICU(sender_display)` a check that cannot be dodged
    /// by omitting the right-hand side.
    #[test]
    fn migration_0002_produces_the_columns_06_section_3_specifies() {
        let (_d, s) = store();
        // ⚠ `expected_version()`, not a literal. This was `2` and had to be
        // edited when 0003 landed, which is a test asserting "the newest
        // migration is mine" rather than the thing it is named for.
        assert!(s.schema_version().unwrap() >= 2);

        // (table, column, notnull)
        let want = [
            ("messages", "sender_name", false),
            ("messages", "sender_addr", false),
            ("messages", "sender_display", true),
            ("messages", "sender_sort_key_a", false),
            ("messages", "sender_sort_key_b", false),
            ("message_mailboxes", "sender_sort_key_a", false),
            ("message_mailboxes", "sender_sort_key_b", false),
            ("message_mailboxes", "sender_display", false),
            ("message_mailboxes", "date_received", false),
            ("collation_state", "locale", true),
            ("collation_state", "icu_version", true),
            ("collation_state", "active_key", true),
        ];
        for (table, column, notnull) in want {
            let got: Option<i64> = s
                .conn()
                .query_row(
                    &format!(
                        "SELECT \"notnull\" FROM pragma_table_info('{table}') WHERE name = ?1"
                    ),
                    [column],
                    |r| r.get(0),
                )
                .ok();
            assert_eq!(
                got,
                Some(i64::from(notnull)),
                "{table}.{column}: 06 §3 says notnull={notnull}, schema says {got:?}"
            );
        }
    }

    /// `sender_display` cannot be omitted, and there is no DEFAULT to fill it.
    ///
    /// The whole point of sub-decision 1. An `ALTER TABLE ADD COLUMN` route
    /// would have had to supply `DEFAULT ''`, and this test is what that
    /// shortcut would fail: the insert would succeed with an empty display
    /// name and the SQL invariant would be comparing a key against nothing.
    #[test]
    fn sender_display_cannot_be_omitted() {
        let (_d, s) = store();
        seed_account(s.conn());
        let e = s.conn().execute(
            "INSERT INTO messages (id, account_id, date_received, body_state, created_at, updated_at)
             VALUES (1, 1, 0, 'none', 0, 0)",
            [],
        );
        let msg = format!("{:?}", e.unwrap_err());
        assert!(
            msg.contains("NOT NULL constraint failed: messages.sender_display"),
            "expected a NOT NULL failure naming sender_display, got: {msg}"
        );
    }

    /// 06 §4: "Every migration has a test that runs it against a fixture
    /// database populated by the previous version."
    ///
    /// ⚠ The fixture is built by opening at v2 — the real 0001 and 0002, not a
    /// hand-written schema — then filling the tables 0003 has to survive. A
    /// migration tested against an empty database tests nothing about upgrade.
    #[test]
    fn migration_0003_upgrades_a_populated_v2_store() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");

        // A v2 store with rows in it. `Store::open` runs every migration, so
        // the version is pinned back to 2 afterwards and 0003 re-applied by a
        // second open — which is exactly the path a user upgrading takes.
        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .execute_batch(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config,
                        secret_handle, sync_policy, state, created_at, updated_at)
                     VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                     INSERT INTO mailboxes
                       (id, account_id, name, path, role, role_source, delimiter)
                     VALUES (1,1,'INBOX','INBOX','inbox','special-use','/');
                     INSERT INTO messages
                       (id, account_id, sender_display, date_received, body_state,
                        created_at, updated_at)
                     VALUES (1,1,'Ada <ada@e.test>',100,'full',0,0);",
                )
                .unwrap();
            // ⚠ Winding back to v2 has to undo EVERY later migration, not just
            // 0003. Leaving 0004's column in place made this fixture a v2
            // database with a v4 column, and the reopen below then failed with
            // `duplicate column name` — which reads like a bug in 0004 and is
            // really a fixture that was never actually at v2. Each new
            // migration has to be undone here too.
            s.conn()
                .execute_batch(
                    "DROP TABLE remote_content_allowlist;
                     ALTER TABLE mailboxes DROP COLUMN last_uid_scan_at;",
                )
                .unwrap();
            s.conn().execute_batch(UNDO_AFTER_0009).unwrap();
            s.conn().execute_batch(UNDO_AFTER_0004).unwrap();
            s.conn().pragma_update(None, "user_version", 2).unwrap();
        }

        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        // The rows that were there before are still there.
        assert_eq!(
            s.conn()
                .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1,
            "0003 lost rows; it is supposed to be additive"
        );
        s.conn()
            .execute(
                "INSERT INTO remote_content_allowlist
                   (address, display_name, granted_at, granted_from)
                 VALUES ('ada@e.test', 'Ada', 1, 1)",
                [],
            )
            .unwrap();
    }

    /// ⚠ 06 §4: "every migration has a test that runs it against a fixture
    /// database populated by the previous version". The rows are what makes it
    /// a migration test rather than a `CREATE TABLE` test — an `ALTER TABLE`
    /// that lost data would pass an empty-database check perfectly.
    #[test]
    fn migration_0004_upgrades_a_populated_v3_store() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");

        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .execute_batch(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config,
                        secret_handle, sync_policy, state, created_at, updated_at)
                     VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                     INSERT INTO mailboxes
                       (id, account_id, name, path, role, role_source, delimiter,
                        uid_validity, uid_next, highest_modseq)
                     VALUES (1,1,'INBOX','INBOX','inbox','special-use','/',77,9,42);",
                )
                .unwrap();
            // Wind the fixture back to v3: drop the column 0004 adds and pin
            // `user_version`, which is the state a user upgrading is in.
            s.conn()
                .execute_batch("ALTER TABLE mailboxes DROP COLUMN last_uid_scan_at")
                .unwrap();
            s.conn().execute_batch(UNDO_AFTER_0009).unwrap();
            s.conn().execute_batch(UNDO_AFTER_0004).unwrap();
            s.conn().pragma_update(None, "user_version", 3).unwrap();
        }

        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        // ⚠⚠ The SYNC STATE, not just the row count. This column sits beside
        // `uid_validity`/`uid_next`/`highest_modseq`, and a migration that
        // rebuilt the table and lost those would make every account re-fetch
        // every message in every mailbox — with no error anywhere.
        let (uv, un, hm, scan): (i64, i64, i64, Option<i64>) = s
            .conn()
            .query_row(
                "SELECT uid_validity, uid_next, highest_modseq, last_uid_scan_at
                   FROM mailboxes WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (uv, un, hm),
            (77, 9, 42),
            "0004 lost the mailbox sync state"
        );
        assert_eq!(scan, None, "never scanned reads as NULL, which is due");

        s.conn()
            .execute(
                "UPDATE mailboxes SET last_uid_scan_at = 1787000000 WHERE id = 1",
                [],
            )
            .unwrap();
    }

    // --- 0005: contentless_delete, the stamp, and the first snapshot -------

    /// Winds a fixture back over 0005, for the tests that need an earlier
    /// version.
    ///
    /// ⚠ Shared rather than copied because there are three call sites now and
    /// the 0003 fixture already shipped one round of "this wind-back forgot the
    /// migration after it", which read as a bug in 0004 and was really a
    /// fixture that had never been at v2 at all.
    ///
    /// ⚠ It winds back over 0006 as well, and needs no change to do so, because
    /// it DROPS `messages_fts` rather than altering it — the pre-0005 shape it
    /// recreates is correct whatever shape it replaced. A wind-back that had
    /// tried to `ALTER` its way back would have had to learn about 0006.
    /// ⚠⚠ **AND IT WINDS BACK 0007 TOO, WHICH IS WHY IT DROPS A TABLE 0005
    /// NEVER CREATED.** A fixture reaches this point having ALREADY been opened
    /// once at the current version, so every table every migration creates is
    /// already on disk; winding `user_version` back without dropping them makes
    /// the next `Store::open` re-run a `CREATE TABLE` against a table that
    /// exists. 0007 was the first additive migration to add one, and all five
    /// wind-back tests went red the moment it landed — the failure this
    /// constant's own note predicted, arriving from the direction it did not.
    /// ❗ The tests were RIGHT and the migration was right; the fixture was the
    /// thing that had not been told.
    /// Undoes EVERY migration after 0004, which is what these fixtures need and
    /// what the name now says.
    ///
    /// ⚠⚠ IT WAS CALLED `UNDO_AFTER_0004` AND IT HAS UNDONE MORE THAN 0005 FOR TWO
    /// MIGRATIONS. It drops `smart_mailboxes` (0007) and rebuilds the FTS table
    /// in its pre-0006 `recipients` shape, so the name described its first
    /// version and nothing else. Renamed 2026-08-26 while adding 0008's undo,
    /// because the name is the thing that tells the next person this constant
    /// is their problem — and the test above already warns that "each new
    /// migration has to be undone here too". A constant named for one migration
    /// reads like it is only about that one.
    ///
    /// ⚠ 0009's `message_refs` is undone FIRST, and it is the sixth migration
    /// this constant covers. Six existing fixtures went red the moment 0009
    /// landed -- all six with `table message_refs already exists`, which reads
    /// like a bug in the new migration and is really the fixture never having
    /// been at the version it claimed. That is the failure the test above warns
    /// about, arriving on schedule.
    ///
    /// ⚠ Order matters: `idx_msg_attach_pending` is a PARTIAL index ON
    /// `attach_text_state`, and SQLite refuses to drop a column an index still
    /// references. Index first, then the columns.
    ///
    /// ⚠⚠ 0010 IS THE SEVENTH, AND IT ARRIVED EXACTLY AS THE PARAGRAPH ABOVE
    /// PREDICTED — seven fixtures red with `table mailbox_threads already
    /// exists`, which reads like a bug in the new migration and is really this
    /// constant not knowing about it yet. The prediction was written when 0009
    /// did the same thing; it is now a pattern with two instances and a warning
    /// that works.
    ///
    /// ⚠⚠ ITS FOUR TRIGGERS MUST BE DROPPED EXPLICITLY, AND FIRST. They are
    /// declared `ON messages` and `ON message_mailboxes` — tables this constant
    /// does NOT drop — so dropping `mailbox_threads` alone leaves four triggers
    /// referencing a table that is gone, and every membership write afterwards
    /// fails with a message about the wrong table entirely.
    /// 0010's objects, in ONE place because three fixtures wind past it and a
    /// copy in each is three chances to add the eleventh migration to two of
    /// them.
    ///
    /// ⚠⚠ THE TRIGGERS COME FIRST AND MUST BE EXPLICIT. They are declared `ON
    /// messages` and `ON message_mailboxes` — tables no fixture drops — so
    /// removing `mailbox_threads` alone leaves four triggers pointing at a
    /// table that is gone, and the next membership write fails complaining
    /// about a table the caller never mentioned.
    /// ⚠⚠ 0011 IS THE EIGHTH, AND IT ARRIVED EXACTLY AS THIS FILE PREDICTED —
    /// TWICE. Seven fixtures went red with `table operations already exists`,
    /// which reads like a bug in the new migration and is really this constant
    /// not knowing about it yet. The paragraph above forecast it when 0010 did
    /// the same thing and called it "a pattern with two instances and a warning
    /// that works"; it is now three, and the warning worked again — the harness
    /// caught it, not the author, whose own filtered `cargo test -p lm-store
    /// operations` run had reported 11 passed and 76 FILTERED OUT.
    ///
    /// ⚠ Renamed from `UNDO_0010` for the reason `UNDO_AFTER_0004` was renamed:
    /// a constant named for one migration reads like it is only about that one,
    /// and the name is what tells the next person this constant is their
    /// problem. **The ninth migration goes here too.**
    ///
    /// ⚠ `operations` needs no explicit index drops — SQLite removes an index
    /// with its table — but they are listed anyway, because the `mailbox_threads`
    /// half of this same constant lists
    /// `idx_mbt_page` and a reader comparing the two should not have to know
    /// which omissions are deliberate.
    const UNDO_AFTER_0009: &str = "DROP TRIGGER IF EXISTS mbt_rethread;
         DROP TRIGGER IF EXISTS mbt_message_gone;
         DROP TRIGGER IF EXISTS mbt_leave;
         DROP TRIGGER IF EXISTS mbt_join;
         DROP INDEX IF EXISTS idx_mbt_page;
         DROP TABLE IF EXISTS mailbox_threads;
         DROP INDEX IF EXISTS idx_ops_failed;
         DROP INDEX IF EXISTS idx_ops_live;
         DROP INDEX IF EXISTS idx_ops_account_seq;
         DROP TABLE IF EXISTS operations;
         DROP INDEX IF EXISTS idx_drafts_account_updated;
         DROP TABLE IF EXISTS drafts;
         DROP TABLE IF EXISTS junk_tokens;
         DROP TABLE IF EXISTS junk_stats;
         DROP TABLE IF EXISTS rules;
         DROP TABLE IF EXISTS previous_recipients;
         DROP INDEX IF EXISTS idx_contact_addr;
         DROP TABLE IF EXISTS contact_addresses;
         DROP TABLE IF EXISTS contacts;
         DROP TABLE IF EXISTS address_books;
         DROP INDEX IF EXISTS idx_occ_range;
         DROP TABLE IF EXISTS occurrences;
         DROP TABLE IF EXISTS event_alarms;
         DROP TABLE IF EXISTS event_attendees;
         DROP TABLE IF EXISTS events;
         DROP TABLE IF EXISTS calendars;
         DROP INDEX IF EXISTS idx_approvals_pending;
         DROP TABLE IF EXISTS pending_approvals;
         DROP INDEX IF EXISTS idx_runs_automation;
         DROP TABLE IF EXISTS automation_runs;
         DROP TABLE IF EXISTS automations;
         DROP TABLE IF EXISTS ai_settings;
         DROP TABLE IF EXISTS message_embeddings;
         DROP INDEX IF EXISTS idx_audit_ts;
         DROP TABLE IF EXISTS audit_log;
         DROP TABLE IF EXISTS mcp_tool_permissions;
         DROP TABLE IF EXISTS mcp_servers;
         DROP INDEX IF EXISTS idx_usage_ts;
         DROP TABLE IF EXISTS llm_usage;
         DROP TABLE IF EXISTS provider_profiles;";

    const UNDO_AFTER_0004: &str = "DROP INDEX IF EXISTS idx_message_refs_ref;
         DROP TABLE IF EXISTS message_refs;
         DROP INDEX IF EXISTS idx_msg_attach_pending;
         ALTER TABLE messages DROP COLUMN attach_text_state;
         ALTER TABLE messages DROP COLUMN fts_body;
         DROP TABLE IF EXISTS smart_mailboxes;
         DROP INDEX idx_msg_unfiled;
         ALTER TABLE messages DROP COLUMN unfiled_at;
         DROP TABLE messages_fts;
         CREATE VIRTUAL TABLE messages_fts USING fts5(
           subject, sender, recipients, body, attachment_text,
           content='',
           tokenize=\"unicode61 remove_diacritics 2\",
           prefix='2 3 4');";

    /// The whole reason 0005 exists, proved against the SQLite this build
    /// actually links.
    ///
    /// ⚠⚠ `contentless_delete=1` is an FTS5 option added in SQLite 3.43. The
    /// bundled amalgamation is supposed to be far newer, but "supposed to" is
    /// the part worth checking on a binary that has to run on nine
    /// distributions — and this is the same argument `fts5_probe` makes for
    /// FTS5 itself. If this fails, the retention sweep cannot remove the
    /// indexed text of deleted mail and the deletion policy has to go back to
    /// unfiling.
    #[test]
    fn a_contentless_fts_row_can_be_deleted_at_v5() {
        let (_d, s) = store();
        s.conn()
            .execute(
                "INSERT INTO messages_fts
                   (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                 VALUES (1, 'hello', 's', 'r', '', 'b', '')",
                [],
            )
            .unwrap();
        s.conn()
            .execute("DELETE FROM messages_fts WHERE rowid = 1", [])
            .expect("0005 exists so that this DELETE works");
        let hits: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'hello'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 0, "the indexed text of a deleted message survived");
    }

    /// 06 §4's fixture rule, and the two things 0005 must not get wrong.
    #[test]
    fn migration_0005_upgrades_a_populated_v4_store() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");

        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .execute_batch(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config,
                        secret_handle, sync_policy, state, created_at, updated_at)
                     VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                     INSERT INTO mailboxes
                       (id, account_id, name, path, role, role_source, delimiter)
                     VALUES (1,1,'INBOX','INBOX','inbox','special-use','/');
                     INSERT INTO messages
                       (id, account_id, sender_display, date_received, body_state,
                        created_at, updated_at)
                     VALUES (1,1,'Ada <ada@e.test>',100,'full',0,0);
                     INSERT INTO message_mailboxes (message_id, mailbox_id)
                     VALUES (1,1);",
                )
                .unwrap();
            s.conn().execute_batch(UNDO_AFTER_0009).unwrap();
            s.conn().execute_batch(UNDO_AFTER_0004).unwrap();
            s.conn().pragma_update(None, "user_version", 4).unwrap();
        }

        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        // ⚠ The MAIL survives. Only the index is rebuilt; a 0005 that took the
        // `messages` table with it would still pass a "the column exists" check.
        assert_eq!(
            s.conn()
                .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1,
            "0005 lost mail; it rebuilds the index, not the store"
        );
        let stamp: Option<i64> = s
            .conn()
            .query_row("SELECT unfiled_at FROM messages WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            stamp, None,
            "a message that is in a mailbox must come out of 0005 unstamped"
        );
    }

    /// ⚠⚠ **A DELIBERATELY FALSIFIABLE GAP-ASSERTION — 06 §4's prerequisite for
    /// the search layer.**
    ///
    /// Any store that existed before 0005 comes out of it with its **mail
    /// intact and its index empty**, because `content=''` means the FTS table
    /// holds the only copy of the tokens and there is nothing to rebuild them
    /// from. That is harmless while nothing queries the index, and it stops
    /// being harmless the day 04 §6 lands: search would silently return nothing
    /// for old mail, which reads as a broken query rather than a missing
    /// backfill.
    ///
    /// ⚠ So the "not done" is asserted rather than written down. The day anyone
    /// adds a re-index — in this migration or a later one — this test goes red
    /// and points at 06 §4. A note that cannot rot is the only kind worth
    /// writing; `sync-condstore-live`'s gap row is the same device.
    /// ⚠⚠ **PROOF THAT 0006 CHANGED THE SHAPE, NOT JUST THE SOURCE FILES.** A
    /// migration that drops and recreates a virtual table can be edited wrongly
    /// in a way that leaves the OLD definition in place — the statements run,
    /// `user_version` advances, and every insert in the tree keeps working
    /// because the tree's inserts were edited to match what was intended rather
    /// than what exists. This asserts against the database.
    ///
    /// ❗ Both directions. That `to_addrs` works is not enough on its own: a
    /// table with all seven columns would pass it.
    #[test]
    fn after_0006_the_index_has_to_and_cc_and_no_recipients() {
        let (_d, s) = store();
        s.conn()
            .execute(
                "INSERT INTO messages_fts
                   (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                 VALUES (1, 'hello', 's', 'ada', 'bob', 'b', '')",
                [],
            )
            .expect("the 0006 column list must be the one on disk");
        assert!(
            s.conn()
                .execute(
                    "INSERT INTO messages_fts
                       (rowid, subject, sender, recipients, body, attachment_text)
                     VALUES (2, 'hello', 's', 'r', 'b', '')",
                    [],
                )
                .is_err(),
            "`recipients` still exists — 0006 did not replace the table"
        );
        // ⚠ And the two columns are actually distinct in the index, which is
        // the whole point: one column under two names would pass everything
        // above.
        let to: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'to_addrs : ada'",
                [],
                |r| r.get(0),
            )
            .expect("to_addrs match");
        let cc: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'cc_addrs : ada'",
                [],
                |r| r.get(0),
            )
            .expect("cc_addrs match");
        assert_eq!(to, 1, "Ada was indexed in To");
        assert_eq!(cc, 0, "Ada was NOT in Cc");
    }

    /// 0008's whole job, and the one it must not get wrong.
    ///
    /// ⚠⚠ AN EXISTING ROW BECOMES `blocked`, NEVER `pending`. Rows written
    /// before 0008 have no `fts_body`, so their contentless FTS row cannot be
    /// rebuilt — and 04 §172's queue rewrites that row to add attachment text.
    /// Handing the queue a pre-0008 row means rewriting it with an empty body
    /// and DESTROYING the message's own body indexing. Nothing would error; the
    /// message would simply stop matching searches for words in its own body.
    ///
    /// ⚠ `DEFAULT 'pending'` on the column is what makes this a real risk: the
    /// default is right for NEW rows and wrong for every existing one, and the
    /// migration's `UPDATE` is the only thing standing between the two. This
    /// test is that UPDATE's control — delete it from the migration and this
    /// goes red.
    #[test]
    fn migration_0008_marks_pre_existing_mail_blocked_not_pending() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s.db");
        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .execute_batch(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config,
                        secret_handle, sync_policy, state, created_at, updated_at)
                     VALUES (1,'u','A','a@e.test','imap','{}','h','{}','{}',0,0);
                     INSERT INTO mailboxes
                       (id, account_id, name, path, role, role_source, delimiter)
                     VALUES (1,1,'INBOX','INBOX','inbox','special-use','/');
                     INSERT INTO messages
                       (id, account_id, sender_display, date_received, body_state,
                        created_at, updated_at)
                     VALUES (1,1,'Ada <ada@e.test>',100,'full',0,0);",
                )
                .unwrap();
            // Wind back to v7 — before 0008 only.
            // ⚠ 0010 first, for the reason the 0009 fixture gives: winding the
            // version back re-runs every later migration, not just 0008's.
            s.conn().execute_batch(UNDO_AFTER_0009).unwrap();
            s.conn()
                .execute_batch(
                    "DROP INDEX IF EXISTS idx_message_refs_ref;
                     DROP TABLE IF EXISTS message_refs;
                     DROP INDEX IF EXISTS idx_msg_attach_pending;
                     ALTER TABLE messages DROP COLUMN attach_text_state;
                     ALTER TABLE messages DROP COLUMN fts_body;",
                )
                .unwrap();
            s.conn().pragma_update(None, "user_version", 7).unwrap();
        }

        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        let state: String = s
            .conn()
            .query_row(
                "SELECT attach_text_state FROM messages WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            state, "blocked",
            "a pre-0008 row has no fts_body, so the queue must not be able to \
             select it — rewriting its FTS row would erase the indexed body"
        );
        // And the column really is absent-valued rather than empty-stringed:
        // an empty body and an unknown body are not the same thing.
        let body: Option<String> = s
            .conn()
            .query_row("SELECT fts_body FROM messages WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(body.is_none(), "fts_body should be NULL, got {body:?}");
    }

    /// 0009 on a store that already holds mail — the state every existing user
    /// is in, and the only path the backfill ever takes in the wild.
    ///
    /// ⚠ The sibling test in `lm-ingest`
    /// (`backfill_agrees_with_the_rust_tokeniser`) proves the SQL split matches
    /// the Rust one. This proves the migration RUNS on an upgrade at all —
    /// two different ways to be wrong, and 0005 and 0006 are the precedent for
    /// a migration that could not repopulate what it dropped.
    #[test]
    fn migration_0009_backfills_a_populated_v8_store() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s.db");
        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .execute_batch(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config,
                        secret_handle, sync_policy, state, created_at, updated_at)
                     VALUES (1,'u','A','a@e.test','imap','{}','h','{}','{}',0,0);
                     INSERT INTO messages
                       (id, account_id, message_id_hdr, references_hdr, in_reply_to,
                        sender_display, date_received, body_state, created_at, updated_at)
                     VALUES (1,1,'root@e.test',NULL,NULL,'Ada',100,'full',0,0);
                     INSERT INTO messages
                       (id, account_id, message_id_hdr, references_hdr, in_reply_to,
                        sender_display, date_received, body_state, created_at, updated_at)
                     VALUES (2,1,'reply@e.test','<root@e.test>','<root@e.test>',
                             'Bob',200,'full',0,0);",
                )
                .unwrap();
            // Wind back to v8 — the state a user upgrading from the last
            // release is in. The rows stay; only 0009's own objects go.
            // ⚠ 0010 first — winding `user_version` back to 8 makes BOTH 0009
            // and 0010 re-run, and 0010's table is still there from the open
            // above.
            s.conn().execute_batch(UNDO_AFTER_0009).unwrap();
            s.conn()
                .execute_batch(
                    "DROP INDEX IF EXISTS idx_message_refs_ref;
                     DROP TABLE IF EXISTS message_refs;",
                )
                .unwrap();
            s.conn().pragma_update(None, "user_version", 8).unwrap();
        }

        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        let mut stmt = s
            .conn()
            .prepare("SELECT message_id, ref_msgid FROM message_refs ORDER BY message_id")
            .unwrap();
        let rows: Vec<(i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rows,
            vec![(2_i64, "root@e.test".to_string())],
            "0009 did not rebuild the references graph for mail that was already stored"
        );
        // ⚠ The message with no headers must contribute NOTHING. An earlier
        // draft of the split produced one empty-string row per message, which
        // would have made every reference-less message match every other one.
        let empties: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM message_refs WHERE ref_msgid = ''",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(empties, 0);
    }

    #[test]
    fn migration_0005_leaves_the_existing_index_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");

        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .execute_batch(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config,
                        secret_handle, sync_policy, state, created_at, updated_at)
                     VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                     INSERT INTO messages
                       (id, account_id, sender_display, date_received, body_state,
                        created_at, updated_at)
                     VALUES (1,1,'Ada <ada@e.test>',100,'full',0,0);",
                )
                .unwrap();
            s.conn().execute_batch(UNDO_AFTER_0009).unwrap();
            s.conn().execute_batch(UNDO_AFTER_0004).unwrap();
            // ⚠ Indexed under the PRE-0005 table, which is the state a real
            // upgrading store is in — so the columns here are the OLD ones,
            // `recipients` and not `to_addrs`/`cc_addrs`. 0006's sweep over the
            // column lists changed this one too and the test went red on the
            // insert; it is the one site in the file where the old shape is
            // the point.
            s.conn()
                .execute_batch(
                    "INSERT INTO fts_map (rowid, message_id) VALUES (1,1);
                     INSERT INTO messages_fts
                       (rowid, subject, sender, recipients, body, attachment_text)
                     VALUES (1,'quarterly','ada','','body text','');",
                )
                .unwrap();
            s.conn().pragma_update(None, "user_version", 4).unwrap();
        }

        let s = Store::open(&path).unwrap();
        assert_eq!(
            s.conn()
                .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1,
            "0005 took the mail with the index"
        );
        let indexed: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM messages_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            indexed, 0,
            "the index is no longer empty after 0005 — a backfill has landed, \
             so 06 §4's search-layer prerequisite is met and this test has \
             done its job. Update the note there and delete this assertion."
        );
        let mapped: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM fts_map", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            mapped, 0,
            "a message claiming an index entry that is not there"
        );
    }

    /// ⚠⚠ **THE TEST THAT SEPARATES `VACUUM INTO` FROM `fs::copy`, AND IT TOOK
    /// TWO GOES TO WRITE ONE THAT DOES.**
    ///
    /// It asserts the snapshot's CONTENTS, not its existence: this store is in
    /// WAL mode, so a plain file copy of `store.db` yields a file that opens,
    /// reports a schema, and is missing every page still sitting in
    /// `store.db-wal`. Every cheaper assertion — the file is there, it is
    /// non-empty, it is a SQLite database — passes against that broken backup.
    ///
    /// ⚠⚠ **AND SO DID THE FIRST VERSION OF THIS TEST.** It built the fixture
    /// in a block and let the `Store` drop before reopening — and closing the
    /// LAST connection to a WAL database checkpoints it, so `store.db` already
    /// held every row and `fs::copy` passed. Measured, not reasoned about: the
    /// implementation was swapped to `fs::copy` and this test stayed GREEN.
    ///
    /// ✅ `keepalive` below is what fixes it, and it is also what makes the
    /// test realistic rather than contrived. The condition being reproduced is
    /// an app that died without checkpointing — committed transactions live in
    /// the `-wal` and the next launch recovers them — and a second open
    /// connection produces exactly that state deterministically, because SQLite
    /// only checkpoints when the last connection goes.
    #[test]
    fn the_pre_0005_snapshot_holds_the_rows_and_the_old_version() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");

        let keepalive;
        {
            let s = Store::open(&path).unwrap();
            // ⚠⚠ Opened AFTER the store (so the database is already in WAL
            // mode) and made to actually READ (so it holds the file). Both
            // were wrong on the first attempt: `Connection::open` is lazy and
            // does not touch the file, so a connection that is merely
            // constructed holds no lock, SQLite still checkpoints on the
            // store's close, and the WAL precondition below fails. The
            // assertion is what said so.
            keepalive = Connection::open(&path).unwrap();
            keepalive
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
                .unwrap();
            s.conn()
                .execute_batch(
                    "INSERT INTO accounts
                       (id, uuid, display_name, email, kind, protocol_config,
                        secret_handle, sync_policy, state, created_at, updated_at)
                     VALUES (1,'u','T','t@e','imap','{}','h','{}','{}',0,0);
                     INSERT INTO messages
                       (id, account_id, sender_display, date_received, body_state,
                        created_at, updated_at)
                     VALUES (1,1,'Ada <ada@e.test>',100,'full',0,0);
                     INSERT INTO messages_fts
                       (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                     VALUES (1,'quarterly report','ada','','','body','');",
                )
                .unwrap();
            s.conn().execute_batch(UNDO_AFTER_0009).unwrap();
            s.conn().execute_batch(UNDO_AFTER_0004).unwrap();
            s.conn().pragma_update(None, "user_version", 4).unwrap();
        }

        let snap = dir.path().join("store.db.pre-0005");
        assert!(!snap.exists(), "nothing should have written it yet");

        // ⚠ The precondition, asserted rather than assumed — it is the whole
        // reason this test can tell the two implementations apart, and it is
        // invisible in the assertions below. A `-wal` that has been
        // checkpointed away makes every remaining line pass for free.
        let wal = dir.path().join("store.db-wal");
        let wal_len = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
        assert!(
            wal_len > 0,
            "fixture is not in the state being tested: the WAL is empty, so \
             store.db already holds the rows and a file copy would pass"
        );

        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        assert!(
            snap.exists(),
            "06 §4 requires a snapshot before a destructive migration"
        );

        // ⚠ Read-only, and through a second connection: the snapshot is a
        // finished artefact, and opening it read-write would create its own
        // `-wal` beside it.
        let b = Connection::open_with_flags(&snap, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("the snapshot must be an openable database");
        let version: i32 = b
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            version, 4,
            "the snapshot must be the store as it was BEFORE the migration"
        );
        let rows: i64 = b
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            rows, 1,
            "the snapshot is missing rows — a WAL-mode file copy looks exactly like this"
        );
        drop(keepalive);
    }

    /// An additive migration must NOT leave a snapshot behind.
    ///
    /// ⚠ The flag is per migration and the cost is a full copy of the user's
    /// mail. A default of "snapshot everything" would be safe and would also
    /// mean four stale copies of the store after a fresh install, so the
    /// absence is asserted rather than assumed.
    #[test]
    fn an_additive_migration_leaves_no_snapshot() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");
        let _s = Store::open(&path).unwrap();
        for v in [1, 2, 3, 4] {
            let p = dir.path().join(format!("store.db.pre-{v:04}"));
            assert!(
                !p.exists(),
                "migration {v} is additive and snapshotted anyway"
            );
        }
    }

    /// ⚠⚠ And a FRESH store leaves none either, including for the destructive
    /// one. Caught by writing the test above before the code was right: a
    /// first launch runs 0005 like every other migration, so without the
    /// `current > 0` guard every new install would arrive carrying a
    /// `store.db.pre-0005` snapshot of an empty database.
    #[test]
    fn migration_0016_upgrades_a_populated_v15_store() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");

        {
            let s = Store::open(&path).unwrap();
            s.conn()
                .execute(
                    "INSERT INTO audit_log (ts, actor, tool, arguments, approval, outcome)
                     VALUES (1700000000, 'user', 'mail_search', '{}', 'not-required', 'ok')",
                    [],
                )
                .unwrap();
            s.conn()
                .execute_batch(
                    "DROP INDEX IF EXISTS idx_approvals_pending;
                     DROP TABLE IF EXISTS pending_approvals;
                     DROP INDEX IF EXISTS idx_runs_automation;
                     DROP TABLE IF EXISTS automation_runs;
                     DROP TABLE IF EXISTS automations;",
                )
                .unwrap();
            s.conn().pragma_update(None, "user_version", 15).unwrap();
        }

        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        let existing_audit: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM audit_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            existing_audit, 1,
            "0016 must preserve existing audit_log rows"
        );
        let auto_count: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM automations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(auto_count, 0);
    }

    #[test]
    fn a_first_launch_snapshots_nothing_at_all() {
        let dir = TempDir::new().unwrap();
        let s = Store::open(dir.path().join("store.db")).unwrap();
        assert_eq!(s.schema_version().unwrap(), expected_version());
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".pre-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "a new store has no prior state to snapshot, yet wrote {leftovers:?}"
        );
    }

    /// ⚠⚠ 10 §4: allowlisting is per-sender "because [a global toggle] is the
    /// setting that silently undoes the whole control". The schema is what
    /// enforces that — there is nowhere to store such a value. This test is the
    /// tripwire: it fails the day a column appears that one boolean could live
    /// in, which is the day the argument has to be had on purpose.
    #[test]
    fn the_allowlist_has_no_column_a_global_toggle_could_live_in() {
        let (_d, s) = store();
        let mut stmt = s
            .conn()
            .prepare("SELECT name FROM pragma_table_info('remote_content_allowlist')")
            .unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            cols,
            ["address", "display_name", "granted_at", "granted_from"],
            "a column was added to the remote-content allowlist"
        );
        // And the key is the address, so a display name cannot join the list.
        let pk: String = s
            .conn()
            .query_row(
                "SELECT name FROM pragma_table_info('remote_content_allowlist') WHERE pk = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            pk, "address",
            "10 §1 T1 makes the display name attacker-chosen"
        );
    }

    /// The migration refuses rather than dropping rows it did not expect.    /// The migration refuses rather than dropping rows it did not expect.
    ///
    /// 0002 rebuilds two tables, which is only safe because v1 has no code
    /// path that inserts a message. That is true today, and a comment saying so
    /// is worth nothing the day it stops being true — so the migration states
    /// it as a constraint. This builds the situation the comment describes and
    /// requires the loud refusal.
    #[test]
    fn the_0002_guard_refuses_a_non_empty_messages_table() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");

        // A v1 store, by hand, with a message in it.
        {
            let conn = Connection::open(&path).unwrap();
            apply_pragmas(&conn).unwrap();
            conn.execute_batch(MIGRATIONS[0].sql).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            seed_account(&conn);
            conn.execute(
                "INSERT INTO messages (id, account_id, date_received, body_state,
                                       created_at, updated_at)
                 VALUES (1, 1, 0, 'none', 0, 0)",
                [],
            )
            .unwrap();
        }

        let msg = match Store::open(&path) {
            Ok(_) => panic!("0002 ran over a non-empty messages table"),
            Err(e) => format!("{e:?}"),
        };
        assert!(
            msg.contains("tables_rebuilt_by_0002_must_be_empty"),
            "the refusal must name its cause; got: {msg}"
        );

        // And the store is untouched: the transaction rolled back, so it is
        // still a working v1 store with its row.
        let conn = Connection::open(&path).unwrap();
        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 1, "a failed migration must not bump the version");
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1, "the refusal still took the row with it");
    }

    /// The plan for "this mailbox, newest first" contains no sort.
    ///
    /// This is the defect 06 §3 names in a warning: `idx_msg_mailbox_date` used
    /// to index `mailbox_id` alone, so the most common action in the app
    /// sorted the entire mailbox on every open — 32 ms for page ZERO, measured
    /// in docs/spike/offset-mailbox-2026-08-13.md. The name promised an
    /// ordering the definition could not supply, and nothing could tell.
    ///
    /// Asserted on the query plan rather than on a timing, because a timing on
    /// an empty fixture proves nothing and a plan is the thing that actually
    /// changed.
    #[test]
    fn ordering_a_mailbox_by_date_uses_an_index_rather_than_a_sort() {
        let (_d, s) = store();
        let plan = query_plan(
            s.conn(),
            "SELECT message_id FROM message_mailboxes
              WHERE mailbox_id = 1
              ORDER BY date_received DESC, message_id DESC
              LIMIT 30",
        );
        assert!(
            !plan.contains("TEMP B-TREE"),
            "the mailbox is being sorted, not walked:\n{plan}"
        );
        assert!(
            plan.contains("idx_mm_mailbox_date"),
            "expected the ordering index; plan was:\n{plan}"
        );
    }

    /// The same, for the ordering the sender work exists to serve.
    #[test]
    fn ordering_a_mailbox_by_sender_uses_an_index_rather_than_a_sort() {
        let (_d, s) = store();
        for slot in ["a", "b"] {
            let plan = query_plan(
                s.conn(),
                &format!(
                    "SELECT message_id FROM message_mailboxes
                      WHERE mailbox_id = 1
                      ORDER BY sender_sort_key_{slot}, sender_display, message_id
                      LIMIT 30"
                ),
            );
            assert!(
                !plan.contains("TEMP B-TREE"),
                "slot {slot} is being sorted, not walked:\n{plan}"
            );
            assert!(
                plan.contains(&format!("idx_mm_sender_{slot}")),
                "slot {slot} did not use its own index; plan was:\n{plan}"
            );
        }
    }

    /// Both slots are indexed on `messages` too — the all-mail view cannot be
    /// served from `message_mailboxes`, because a message in two mailboxes has
    /// two rows there and would be listed twice.
    #[test]
    fn ordering_all_mail_by_sender_uses_an_index_rather_than_a_sort() {
        let (_d, s) = store();
        for slot in ["a", "b"] {
            let plan = query_plan(
                s.conn(),
                &format!(
                    "SELECT id FROM messages
                      ORDER BY sender_sort_key_{slot}, sender_display, id
                      LIMIT 30"
                ),
            );
            assert!(
                !plan.contains("TEMP B-TREE"),
                "all-mail slot {slot} is being sorted:\n{plan}"
            );
            assert!(
                plan.contains(&format!("idx_msg_sender_{slot}")),
                "all-mail slot {slot} did not use its own index; plan was:\n{plan}"
            );
        }
    }

    /// `collation_state` holds one row, and only the two legal slot names.
    #[test]
    fn the_collation_stamp_is_one_row_and_two_legal_slots() {
        let (_d, s) = store();
        s.conn()
            .execute(
                "INSERT INTO collation_state (id, locale, icu_version, active_key, updated_at)
                 VALUES (1, 'en-GB', '70.1', 'a', 0)",
                [],
            )
            .unwrap();
        assert!(
            s.conn()
                .execute(
                    "INSERT INTO collation_state (id, locale, icu_version, active_key, updated_at)
                     VALUES (2, 'en-GB', '70.1', 'a', 0)",
                    [],
                )
                .is_err(),
            "a second stamp row was accepted"
        );
        assert!(
            s.conn()
                .execute("UPDATE collation_state SET active_key = 'c'", [])
                .is_err(),
            "a slot name that names no column was accepted"
        );
    }

    #[test]
    fn the_fts5_probe_leaves_no_trace() {
        let (_d, s) = store();
        assert!(s.fts5_probe().unwrap(), "FTS5 probe failed");
        let left: i64 = s
            .conn()
            .query_row("SELECT count(*) FROM messages_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "the probe wrote a row into the user's index");

        // Repeatable: it runs on every startup, so a second call must not
        // collide with the first on its fixed rowid.
        assert!(s.fts5_probe().unwrap());
        assert!(s.fts5_probe().unwrap());
    }

    #[test]
    fn the_probe_does_not_disturb_real_rows() {
        let (_d, s) = store();
        s.conn()
            .execute(
                "INSERT INTO messages_fts
                   (rowid, subject, sender, to_addrs, cc_addrs, body, attachment_text)
                 VALUES (1, 'real', 'someone', '', '', 'real body', '')",
                [],
            )
            .unwrap();
        assert!(s.fts5_probe().unwrap());
        let hits: i64 = s
            .conn()
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'real'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1, "the rollback took a real row with it");
    }

    #[test]
    fn journal_mode_and_schema_version_report_what_is_on_disk() {
        let (_d, s) = store();
        assert_eq!(s.journal_mode().unwrap().to_lowercase(), "wal");
        assert_eq!(s.schema_version().unwrap(), expected_version());
    }

    // --- single-writer discipline (02 §4) ----------------------------------

    /// A store with one account, ready for rows that need a valid FK.
    fn seeded() -> (TempDir, Store) {
        let (d, s) = store();
        seed_account(s.conn());
        (d, s)
    }

    fn insert_thread(conn: &mut Connection, n: i64) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO threads (base_subject, message_count, last_date) VALUES (?1, 1, ?2)",
            rusqlite::params![format!("subject {n}"), n],
        )?;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_writers_all_land_and_none_hit_sqlite_busy() {
        // The point of the discipline. Fifty tasks writing at once through
        // independent connections is how SQLITE_BUSY is normally discovered —
        // under load, in production, after which someone adds a retry loop.
        // Through one writer there is no contention to handle.
        let (_d, s) = seeded();
        let task = s.into_writer(16);
        let w = task.handle();

        let mut joins = Vec::new();
        for n in 0..50i64 {
            let w = w.clone();
            joins.push(tokio::spawn(async move {
                w.write(move |conn| insert_thread(conn, n)).await
            }));
        }
        for j in joins {
            j.await.expect("task").expect("write");
        }

        let count = w
            .write(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |r| r.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(count, 50, "writes were lost under concurrency");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_batch_is_one_transaction_not_n() {
        // 02 §4: "a sync pass that touches 5,000 messages issues one
        // transaction, not 5,000". The closure owns its boundary, which is what
        // makes that expressible at all.
        let (_d, s) = seeded();
        let task = s.into_writer(4);
        let w = task.handle();

        w.write(|conn| {
            let tx = conn.transaction()?;
            for n in 0..1_000i64 {
                tx.execute(
                    "INSERT INTO threads (base_subject, message_count, last_date) VALUES (?1, 1, ?2)",
                    rusqlite::params![format!("batched {n}"), n],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();

        let count = w
            .write(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |r| r.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(count, 1_000);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_write_rolls_back_without_affecting_the_next_one() {
        let (_d, s) = seeded();
        let task = s.into_writer(4);
        let w = task.handle();

        let err = w
            .write(|conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO threads (base_subject, message_count, last_date) VALUES ('x', 1, 1)",
                    [],
                )?;
                // Violates NOT NULL, so the whole transaction must roll back.
                tx.execute("INSERT INTO threads (base_subject) VALUES ('no last_date')", [])?;
                tx.commit()?;
                Ok(())
            })
            .await;
        assert!(err.is_err(), "an invalid batch reported success");

        let count = w
            .write(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |r| r.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(count, 0, "a rolled-back batch left rows behind");

        // And the writer is still usable afterwards.
        w.write(|conn| insert_thread(conn, 7)).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicking_write_does_not_kill_the_writer() {
        // Without catch_unwind one bad closure ends the thread and every later
        // write in the process fails with an error pointing nowhere near the
        // cause.
        let (_d, s) = seeded();
        let task = s.into_writer(4);
        let w = task.handle();

        let panicked = w
            .write(|_conn| -> Result<(), StoreError> { panic!("deliberate") })
            .await;
        assert!(
            matches!(panicked, Err(StoreError::WriterPanicked)),
            "{panicked:?}"
        );

        w.write(|conn| insert_thread(conn, 1))
            .await
            .expect("the writer should have survived");
        let count = w
            .write(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |r| r.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn writes_are_visible_to_an_independent_reader_connection() {
        // WAL's whole promise: readers do not block behind the writer, and they
        // see a write once it commits.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");
        let s = Store::open(&path).unwrap();
        seed_account(s.conn());
        let task = s.into_writer(4);
        let w = task.handle();

        let reader = Store::open(&path).expect("second connection");
        let before: i64 = reader
            .conn()
            .query_row("SELECT count(*) FROM threads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, 0);

        w.write(|conn| insert_thread(conn, 1)).await.unwrap();

        let after: i64 = reader
            .conn()
            .query_row("SELECT count(*) FROM threads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(after, 1, "a committed write was not visible to a reader");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn queued_writes_finish_before_shutdown_returns() {
        // Shutdown must not discard queued work: a write silently thrown away
        // is data loss that looks like a successful exit.
        //
        // The earlier version of this test awaited each write before sending
        // the next, so the queue was ALWAYS EMPTY by the time `shutdown` ran
        // and it could not have failed however the writer behaved — it passed
        // against a loop that dropped every queued job. Getting writes to sit
        // in the queue is the entire point, so this one blocks the writer with
        // one job, piles the rest up behind it, and waits until they are
        // provably queued before shutting down.
        const QUEUED: usize = 24;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");
        let s = Store::open(&path).unwrap();
        seed_account(s.conn());
        let task = s.into_writer(64);
        let w = task.handle();

        // Occupies the writer thread until released, so nothing behind it runs.
        // It reports that it is running, so the queueing below is measured from
        // a known state rather than from a guess about scheduling.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let (started, running) = std::sync::mpsc::channel::<()>();
        let gate = tokio::spawn({
            let w = w.clone();
            async move {
                w.write(move |conn| {
                    let _ = started.send(());
                    let _ = blocked.recv();
                    insert_thread(conn, 0)
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || running.recv())
            .await
            .unwrap()
            .expect("the gate write never reached the writer thread");

        for n in 1..=QUEUED as i64 {
            let w = w.clone();
            tokio::spawn(async move { w.write(move |conn| insert_thread(conn, n)).await });
        }
        // Sends have landed in the buffer once capacity has dropped by QUEUED.
        // This is an observation, not a sleep: the assertion below is only
        // meaningful if these really are queued.
        await_capacity(&w, 64 - QUEUED).await;

        // The flag goes up BEFORE the gate is released, so the writer is
        // guaranteed to meet shutdown with 24 jobs still in the queue. Released
        // first, it would drain them as ordinary work and the test would pass
        // just as well against a shutdown that discards the queue — which is
        // exactly how the previous version of this test managed to prove
        // nothing.
        task.stop.store(true, Ordering::SeqCst);
        let _ = release.send(());
        task.shutdown();
        gate.await.unwrap().unwrap();

        let reader = Store::open(&path).unwrap();
        let count: i64 = reader
            .conn()
            .query_row("SELECT count(*) FROM threads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            count,
            QUEUED as i64 + 1,
            "shutdown discarded queued writes instead of draining them"
        );
    }

    /// Spins until the writer's send buffer has the expected free capacity.
    ///
    /// Tests live inside the module, so they can see `tx` and ask the channel
    /// directly rather than sleeping and hoping.
    async fn await_capacity(w: &Writer, want: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while w.tx.capacity() != want {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for capacity {want}, still at {}",
                w.tx.capacity()
            );
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_write_after_shutdown_errors_rather_than_hanging() {
        let (_d, s) = seeded();
        let task = s.into_writer(4);
        let w = task.handle();
        task.shutdown();

        let r = w.write(|conn| insert_thread(conn, 1)).await;
        assert!(matches!(r, Err(StoreError::WriterGone)), "{r:?}");
    }

    // --- the reader pool and cancellation (02 §4) --------------------------

    /// A seeded store split into its writer and reader halves.
    fn split(readers: usize) -> (TempDir, WriterTask, ReaderPool) {
        let (d, s) = seeded();
        let (w, r) = s
            .split(PoolConfig {
                readers,
                ..PoolConfig::default()
            })
            .expect("split");
        (d, w, r)
    }

    /// A query that will not finish on its own within the life of this test.
    ///
    /// Interrupting something that was about to return anyway proves nothing,
    /// so the cancellation tests need work that genuinely does not stop.
    const ENDLESS: &str =
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_pool_opens_the_number_of_readers_it_was_asked_for() {
        let (_d, _w, pool) = split(8);
        assert_eq!(pool.len(), 8, "02 §4 specifies eight reader threads");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn every_reader_connection_has_the_verified_pragmas_and_they_run_concurrently() {
        // Two properties in one test because proving either alone is weak:
        //
        //  - Checking pragmas on "a" connection says nothing about the other
        //    seven. `foreign_keys` is PER-CONNECTION and off by default, so a
        //    reader that skipped apply_pragmas would read through a schema
        //    whose ON DELETE CASCADE clauses it is not enforcing, and every
        //    query would still look completely normal.
        //  - Holding all eight in flight simultaneously is what forces all
        //    eight connections to be exercised, and it is also the only way to
        //    show the pool is actually parallel rather than one thread with a
        //    queue.
        const N: usize = 8;
        let (_d, _w, pool) = split(N);
        let r = pool.handle();
        let token = CancellationToken::new();

        let arrived = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut joins = Vec::new();
        for _ in 0..N {
            let (r, token, arrived) = (r.clone(), token.clone(), arrived.clone());
            joins.push(tokio::spawn(async move {
                r.read(&token, move |conn| {
                    let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |x| x.get(0))?;
                    let busy: i64 = conn.query_row("PRAGMA busy_timeout", [], |x| x.get(0))?;
                    let sync: i64 = conn.query_row("PRAGMA synchronous", [], |x| x.get(0))?;

                    // Park here until all N have arrived. If the pool ran reads
                    // serially this never completes and the deadline below
                    // fails the test — which is the assertion.
                    arrived.fetch_add(1, Ordering::SeqCst);
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while arrived.load(Ordering::SeqCst) < N {
                        if std::time::Instant::now() > deadline {
                            return Ok((fk, busy, sync, false));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Ok((fk, busy, sync, true))
                })
                .await
            }));
        }

        for j in joins {
            let (fk, busy, sync, concurrent) = j.await.unwrap().unwrap();
            assert_eq!(fk, 1, "a reader connection has foreign_keys OFF");
            assert_eq!(busy, 5000, "a reader connection has no busy_timeout");
            assert_eq!(sync, 1, "a reader connection is not synchronous=NORMAL");
            assert!(concurrent, "the eight readers did not run at the same time");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn foreign_keys_are_enforced_on_a_reader_connection_too() {
        // The pragma readback above proves the flag is set. This proves the
        // flag does what it is set for, through the pool, on a reader.
        let (_d, _w, pool) = split(2);
        let r = pool.handle();
        let token = CancellationToken::new();

        let orphan = r
            .read(&token, |conn| {
                Ok(conn
                    .execute(
                        "INSERT INTO identities (account_id, display_name, email)
                         VALUES (999, 'x', 'x@y.z')",
                        [],
                    )
                    .is_err())
            })
            .await
            .unwrap();
        assert!(orphan, "a reader connection accepted an orphan row");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_reader_sees_a_committed_write_without_waiting_for_the_writer() {
        // WAL's promise, across the split: readers do not queue behind the one
        // writer, and they see a write the moment it commits.
        let (_d, w, pool) = split(4);
        let writer = w.handle();
        let r = pool.handle();
        let token = CancellationToken::new();

        let before = r
            .read(&token, |conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |x| x.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(before, 0);

        writer.write(|conn| insert_thread(conn, 1)).await.unwrap();

        let after = r
            .read(&token, |conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |x| x.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        assert_eq!(after, 1, "a committed write was invisible to the pool");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn reads_proceed_while_the_writer_holds_a_transaction() {
        // The reason the store is split at all. A held write transaction must
        // not stall reads; if it does, every list refresh waits on sync.
        let (_d, w, pool) = split(4);
        let writer = w.handle();
        let r = pool.handle();
        let token = CancellationToken::new();

        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let (started, running) = std::sync::mpsc::channel::<()>();
        let held = tokio::spawn({
            let writer = writer.clone();
            async move {
                writer
                    .write(move |conn| {
                        let tx = conn.transaction()?;
                        tx.execute(
                            "INSERT INTO threads (base_subject, message_count, last_date) \
                             VALUES ('held', 1, 1)",
                            [],
                        )?;
                        let _ = started.send(());
                        let _ = blocked.recv();
                        tx.commit()?;
                        Ok(())
                    })
                    .await
            }
        });
        tokio::task::spawn_blocking(move || running.recv())
            .await
            .unwrap()
            .expect("the write transaction never started");

        // The write transaction is open and uncommitted right now.
        let seen = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            r.read(&token, |conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |x| x.get::<_, i64>(0))?)
            }),
        )
        .await
        .expect("a read blocked behind an open write transaction")
        .unwrap();
        assert_eq!(seen, 0, "a reader saw an uncommitted row");

        let _ = release.send(());
        held.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_read_cancelled_before_it_starts_never_touches_sqlite() {
        // The cheap path, and the common one: search-as-you-type queues a query
        // per keystroke and all but the last are stale before a thread reaches
        // them. The assertion is not "it returned Cancelled" — it is that the
        // caller's closure never ran at all.
        let (_d, _w, pool) = split(2);
        let r = pool.handle();

        let ran = std::sync::Arc::new(AtomicBool::new(false));
        let token = CancellationToken::new();
        token.cancel();
        let flag = ran.clone();
        let out = r
            .read(&token, move |conn| {
                flag.store(true, Ordering::SeqCst);
                Ok(conn.query_row("SELECT 1", [], |x| x.get::<_, i64>(0))?)
            })
            .await;

        assert!(matches!(out, Err(StoreError::Cancelled)), "{out:?}");
        assert!(
            !ran.load(Ordering::SeqCst),
            "a cancelled read still ran its closure against SQLite"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_read_already_running_is_interrupted_mid_query() {
        // The expensive path, and the one that is easy to fake. `ENDLESS` does
        // not finish on its own, so a result here can ONLY have come from the
        // progress handler stopping it — a query that was about to return
        // anyway would prove nothing.
        let (_d, _w, pool) = split(4);
        let r = pool.handle();
        let token = CancellationToken::new();

        let (started, running) = std::sync::mpsc::channel::<()>();
        let query = tokio::spawn({
            let (r, token) = (r.clone(), token.clone());
            async move {
                r.read(&token, move |conn| {
                    let _ = started.send(());
                    Ok(conn.query_row(ENDLESS, [], |x| x.get::<_, i64>(0))?)
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || running.recv())
            .await
            .unwrap()
            .expect("the endless query never started");

        token.cancel();

        // The timeout IS the assertion. Without an armed progress handler this
        // query never returns, so the failure mode is a timeout rather than a
        // hang — a test that hangs reports nothing useful.
        let out = tokio::time::timeout(std::time::Duration::from_secs(20), query)
            .await
            .expect("a cancelled in-flight query was never interrupted")
            .unwrap();

        assert!(
            matches!(out, Err(StoreError::Cancelled)),
            "an interrupted query should surface as Cancelled, not as a SQL error: {out:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancelling_one_read_leaves_the_others_alone() {
        // The progress handler is armed per job on a REUSED connection. If it
        // were left armed, the next query on that thread would inherit a stale
        // token and die for no reason — so this runs a normal read on every
        // thread after a cancellation and requires them all to succeed.
        let (_d, _w, pool) = split(2);
        let r = pool.handle();

        let doomed = CancellationToken::new();
        let (started, running) = std::sync::mpsc::channel::<()>();
        let query = tokio::spawn({
            let (r, doomed) = (r.clone(), doomed.clone());
            async move {
                r.read(&doomed, move |conn| {
                    let _ = started.send(());
                    Ok(conn.query_row(ENDLESS, [], |x| x.get::<_, i64>(0))?)
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || running.recv())
            .await
            .unwrap()
            .unwrap();
        doomed.cancel();
        let out = tokio::time::timeout(std::time::Duration::from_secs(20), query)
            .await
            .expect("never interrupted")
            .unwrap();
        assert!(matches!(out, Err(StoreError::Cancelled)), "{out:?}");

        // Every thread must still serve an uncancelled read.
        let fresh = CancellationToken::new();
        for _ in 0..8 {
            let got = r
                .read(&fresh, |conn| {
                    Ok(conn.query_row("SELECT 42", [], |x| x.get::<_, i64>(0))?)
                })
                .await
                .expect("a later read inherited a stale cancellation");
            assert_eq!(got, 42);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_panicking_read_does_not_kill_its_reader_thread() {
        let (_d, _w, pool) = split(2);
        let r = pool.handle();
        let token = CancellationToken::new();

        let panicked = r
            .read(&token, |_conn| -> Result<(), StoreError> {
                panic!("deliberate")
            })
            .await;
        assert!(
            matches!(panicked, Err(StoreError::ReaderPanicked)),
            "{panicked:?}"
        );

        // Both threads must still work — and enough reads to land on each.
        for _ in 0..16 {
            let got = r
                .read(&token, |conn| {
                    Ok(conn.query_row("SELECT 7", [], |x| x.get::<_, i64>(0))?)
                })
                .await
                .expect("the pool lost a thread to a panicking read");
            assert_eq!(got, 7);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_interrupts_a_running_query_instead_of_waiting_for_it() {
        // Nobody cancels this query — it is shutdown itself that has to stop
        // it. A pathological scan that pins its thread would otherwise make
        // `shutdown` wait for however long the query runs, and process exit
        // would hang indistinguishably from a deadlock.
        let (_d, _w, pool) = split(2);
        let r = pool.handle();
        let token = CancellationToken::new();

        let (started, running) = std::sync::mpsc::channel::<()>();
        tokio::spawn({
            let r = r.clone();
            async move {
                r.read(&token, move |conn| {
                    let _ = started.send(());
                    Ok(conn.query_row(ENDLESS, [], |x| x.get::<_, i64>(0))?)
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || running.recv())
            .await
            .unwrap()
            .expect("the endless query never started");

        // `shutdown` joins the reader threads, so this only returns if the
        // running query was actually interrupted.
        tokio::time::timeout(
            std::time::Duration::from_secs(20),
            tokio::task::spawn_blocking(move || pool.shutdown()),
        )
        .await
        .expect("shutdown waited for a running query instead of interrupting it")
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_read_after_shutdown_errors_rather_than_hanging() {
        let (_d, _w, pool) = split(2);
        let r = pool.handle();
        pool.shutdown();

        let out = r
            .read(&CancellationToken::new(), |conn| {
                Ok(conn.query_row("SELECT 1", [], |x| x.get::<_, i64>(0))?)
            })
            .await;
        assert!(matches!(out, Err(StoreError::ReaderGone)), "{out:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_child_token_is_cancelled_by_its_parent() {
        // 02 §4's "closing a mailbox cancels its outstanding fetches" is a tree
        // of tokens, not a flat one. This is that composition through our API.
        let (_d, _w, pool) = split(2);
        let r = pool.handle();
        let mailbox = CancellationToken::new();
        let fetch = mailbox.child_token();

        let (started, running) = std::sync::mpsc::channel::<()>();
        let query = tokio::spawn({
            let r = r.clone();
            async move {
                r.read(&fetch, move |conn| {
                    let _ = started.send(());
                    Ok(conn.query_row(ENDLESS, [], |x| x.get::<_, i64>(0))?)
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || running.recv())
            .await
            .unwrap()
            .unwrap();

        mailbox.cancel(); // the mailbox closes; the fetch under it must stop

        let out = tokio::time::timeout(std::time::Duration::from_secs(20), query)
            .await
            .expect("cancelling the parent did not stop the child's query")
            .unwrap();
        assert!(matches!(out, Err(StoreError::Cancelled)), "{out:?}");
    }

    #[test]
    fn split_fails_cleanly_when_a_reader_connection_cannot_be_opened() {
        // Note what this does and does not cover. It proves the failure is
        // RETURNED rather than swallowed. It does NOT prove readers are opened
        // before the writer thread is spawned — `split` would return `Err`
        // either way, so a test asserting `is_err()` cannot tell the orderings
        // apart, and naming it after the ordering would have been a check that
        // could not fail. The ordering is a design choice stated on `split`;
        // `WriterTask`'s `Drop` is what actually makes the other order safe.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("store.db");
        let s = Store::open(&path).unwrap();

        // A directory where the reader expects the database file is the
        // simplest thing SQLite cannot open.
        let blocked = dir.path().join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        let s = Store {
            conn: s.conn,
            path: blocked,
        };
        assert!(
            s.split(PoolConfig::default()).is_err(),
            "split reported success with unopenable reader connections"
        );
    }

    // --- the blocking forms (02 §4) ----------------------------------------
    //
    // `read_blocking` and `write_blocking` had **no call site anywhere in this
    // suite** until these four tests, in a crate that is otherwise the most
    // heavily perturbation-tested thing in the workspace. Their contract — "for
    // callers that are not in async context" — was a doc comment and nothing
    // else, which is the one arrangement this project does not accept: a rule
    // that cannot be observed to break.
    //
    // It matters more than an ordinary coverage gap because of *how* the rule
    // fails. Both forms send through `tokio::sync::mpsc::Sender::blocking_send`,
    // which **panics** inside a runtime rather than returning an error. So the
    // first caller to get it wrong finds out in the shipped binary, and the
    // nine-image matrix is where it would be found — not here, which is the
    // wrong way round.

    #[test]
    fn the_blocking_forms_work_when_there_is_no_runtime() {
        // The positive half. Off the runtime both forms are ordinary blocking
        // calls, and a blocking write is visible to a subsequent blocking read.
        // This is also the only place in this suite where both halves of the
        // split are driven with no executor present at all.
        let (_d, w, pool) = split(2);
        let writer = w.handle();
        let r = pool.handle();
        let token = CancellationToken::new();

        writer
            .write_blocking(|conn| insert_thread(conn, 1))
            .expect("write_blocking off the runtime");

        let n = r
            .read_blocking(&token, |conn| {
                Ok(conn.query_row("SELECT count(*) FROM threads", [], |x| x.get::<_, i64>(0))?)
            })
            .expect("read_blocking off the runtime");
        assert_eq!(n, 1, "read_blocking did not see the blocking write");
    }

    #[test]
    fn read_blocking_honours_a_token_cancelled_before_the_call() {
        // `build` is shared between the two forms so that "the cancellation and
        // panic semantics cannot differ between them" — a claim only ever
        // exercised through the async form. Same guarantee, blocking path: a
        // cancelled read never reaches SQLite and reports `Cancelled` rather
        // than returning rows.
        let (_d, _w, pool) = split(2);
        let r = pool.handle();
        let token = CancellationToken::new();
        token.cancel();

        let out = r.read_blocking(&token, |conn| {
            Ok(conn.query_row("SELECT count(*) FROM threads", [], |x| x.get::<_, i64>(0))?)
        });
        assert!(matches!(out, Err(StoreError::Cancelled)), "{out:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[should_panic(expected = "block the current thread")]
    async fn read_blocking_inside_a_runtime_panics_instead_of_stalling_a_worker() {
        // The negative half, and the reason these four exist. The plausible
        // mistake is calling the blocking form from a Tauri command or any
        // other task already on the runtime — the two forms differ by one
        // suffix and the compiler has nothing to say about it.
        //
        // Pinned here because the obvious "fix" for the panic is to reach for
        // `try_send`, which stops the panic AND silently discards the queue
        // bound that `PoolConfig::read_depth` exists to impose. That change
        // must not be able to pass this suite.
        let (_d, _w, pool) = split(2);
        let r = pool.handle();
        let token = CancellationToken::new();
        let _ = r.read_blocking(&token, |conn| {
            Ok(conn.query_row("SELECT 1", [], |x| x.get::<_, i64>(0))?)
        });
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[should_panic(expected = "block the current thread")]
    async fn write_blocking_inside_a_runtime_panics_instead_of_stalling_a_worker() {
        // Same trap on the writer, which is the likelier one to be hit: writes
        // are what application code reaches for first.
        let (_d, w, _pool) = split(2);
        let writer = w.handle();
        let _ = writer.write_blocking(|conn| insert_thread(conn, 1));
    }

    /// The query plan as one string, for asserting on what SQLite decided.
    ///
    /// ⚠ A plan assertion is only worth having because it is checked against
    /// the SQLite this build actually links — `rusqlite` is `bundled`, so it
    /// is the same planner on all nine images, and a plan measured against the
    /// host's SQLite would be a proxy rather than a measurement.
    fn query_plan(conn: &Connection, sql: &str) -> String {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare EXPLAIN QUERY PLAN");
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .expect("run EXPLAIN QUERY PLAN")
            .map(|r| r.expect("plan row"))
            .collect();
        rows.join("\n")
    }

    fn seed_account(conn: &Connection) {
        conn.execute(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1, 'u-1', 'Test', 'me@example.com', 'imap', '{}', 'handle:1',
                     '{}', '{}', 0, 0)",
            [],
        )
        .unwrap();
    }
}
