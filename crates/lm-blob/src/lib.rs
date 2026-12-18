//! The content-addressed blob store — [06 §1](../../../docs/06-data-model.md#1-storage-layout).
//!
//! Bodies and attachments do not live in SQLite. They live on disk under
//! `$XDG_DATA_HOME/lm-mail/blobs/`, addressed by the BLAKE3 of their bytes with
//! a two-level fanout, so *"the same attachment forwarded through twenty
//! messages is stored once"* is a property of the naming rather than of a
//! deduplication pass.
//!
//! # The three things that are easy to get wrong
//!
//! **1. The 24-hour sweep delay is not politeness — it is the only thing
//! standing between a write and a race.** A blob is written to disk *before*
//! the row that references it is committed, because the alternative is a row
//! naming a file that does not exist. Between those two moments the blob has
//! zero references and is indistinguishable from garbage. 06 §1 says the delay
//! exists "to avoid racing an in-flight insert"; [`Blobs::sweep`] therefore
//! refuses to delete anything younger than [`SWEEP_MIN_AGE`], and that is a
//! correctness bound, not a tuning knob.
//!
//! **2. ⚠⚠ Content addressing breaks that delay unless every `put` touches
//! mtime.** The obvious dedup is *"the file is already there, return the
//! hash"* — and it leaves the mtime of the FIRST write. So: an attachment
//! stored last week, its message deleted, the blob now unreferenced and eight
//! days old; the same attachment arrives again; `put` returns early; the
//! insert has not committed yet; the sweep runs and finds an unreferenced blob
//! eight days old and deletes it. The new row then names a file that is gone.
//! The window is the same one the delay exists to close, and the dedup walks
//! straight through it. [`Blobs::put`] touches mtime on **every** call
//! including a dedup hit, and `sweep_will_not_delete_a_blob_a_dedup_hit_just_refreshed`
//! is the test that fails when someone optimises the touch away.
//!
//! **3. ⚠ The reference set is a UNION of two columns, and 06 §1 names only
//! one.** §1 says reference counting is "by row count in `message_parts`" —
//! but §3.2 also puts `raw_blob` on `messages`, the BLAKE3 of the full RFC822
//! source. `raw_blob` is not in `message_parts` and never will be. A sweep
//! implemented exactly as §1 words it counts zero references to every retained
//! raw source and deletes all of them 24 hours after they are written: no
//! error, and a reading pane that works for a day. [`referenced`] unions both
//! columns. The correction is recorded in 06 §1 rather than left to be
//! rediscovered.
//!
//! # What this crate deliberately does not do
//!
//! **It does not write to the database.** Blob hashes reach `message_parts`
//! and `messages` through `lm-ingest`, in the same transaction as the row they
//! belong to; a store that wrote both sides would own an invariant split
//! across two media with no transaction spanning them. The sweep reads the
//! reference set and unlinks files. That is the whole coupling.
//!
//! **It does not implement the LRU cap.** 06 §5 caps the attachment cache at a
//! configurable 5 GB. That is a second, independent eviction policy over the
//! same directory and it needs an access record this crate does not keep.
//! Named here so its absence is not mistaken for the sweep covering it.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

/// 06 §1: unreferenced blobs are swept once they are older than 24 hours.
///
/// ⚠ A lower bound on safety, not a preference. See the module docs.
pub const SWEEP_MIN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// The scratch subdirectory. A partial write lands here and is renamed into
/// place, so a reader never sees a half-written blob under its final name —
/// and, because the name IS the hash of the complete contents, a half-written
/// blob under its final name would be an actively wrong answer rather than a
/// missing one.
const TMP_DIR: &str = "tmp";

#[derive(Debug)]
pub enum BlobError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    /// The bytes on disk do not hash to the name they are stored under.
    /// Corruption, or a file somebody else wrote into the directory.
    Corrupt {
        hash: String,
    },
    /// A hash that is not 64 lowercase hex characters. Refused before it can
    /// be turned into a path — see [`fanout`].
    BadHash {
        hash: String,
    },
    Sql(rusqlite::Error),
}

impl std::fmt::Display for BlobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BlobError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            BlobError::Corrupt { hash } => {
                write!(f, "blob {hash} does not hash to its own name")
            }
            BlobError::BadHash { hash } => write!(f, "not a blob hash: {hash:?}"),
            BlobError::Sql(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BlobError {}

impl From<rusqlite::Error> for BlobError {
    fn from(e: rusqlite::Error) -> Self {
        BlobError::Sql(e)
    }
}

/// The hash of `bytes`, as 64 lowercase hex characters.
///
/// This is the whole naming scheme, exposed because callers need to ask "would
/// this be a dedup hit?" without writing anything.
pub fn hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// `<root>/ab/cd/abcd…` — 06 §1's two-level fanout.
///
/// ⚠ Refuses anything that is not 64 lowercase hex characters, and that refusal
/// is a path-traversal guard as much as a validation: a hash reaches this
/// function from `message_parts.blob_hash`, which is a `TEXT` column, and a
/// value like `../../../etc/passwd` in it must not become a path. The check is
/// here rather than at the call sites because there is exactly one way to turn
/// a hash into a path and this is it.
pub fn fanout(root: &Path, hash: &str) -> Result<PathBuf, BlobError> {
    let ok = hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !ok {
        return Err(BlobError::BadHash {
            hash: hash.to_string(),
        });
    }
    Ok(root.join(&hash[0..2]).join(&hash[2..4]).join(hash))
}

/// What a sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Blobs on disk when the sweep started.
    pub examined: usize,
    /// Unlinked: unreferenced *and* older than [`SWEEP_MIN_AGE`].
    pub removed: usize,
    /// Bytes reclaimed.
    pub bytes_freed: u64,
    /// Unreferenced but too young to touch. ⚠ This number being non-zero is
    /// the delay doing its job, not a backlog.
    pub too_young: usize,
    /// Files under the blob root whose name is not a blob hash. Never removed —
    /// this store does not delete files it cannot explain.
    pub unrecognised: usize,
}

/// A blob directory.
#[derive(Debug, Clone)]
pub struct Blobs {
    root: PathBuf,
}

impl Blobs {
    /// Opens (and creates) the blob root and its scratch directory.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, BlobError> {
        let root = root.as_ref().to_path_buf();
        let tmp = root.join(TMP_DIR);
        fs::create_dir_all(&tmp).map_err(|e| BlobError::Io {
            path: tmp,
            source: e,
        })?;
        Ok(Blobs { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_of(&self, hash: &str) -> Result<PathBuf, BlobError> {
        fanout(&self.root, hash)
    }

    pub fn contains(&self, hash: &str) -> bool {
        self.path_of(hash).is_ok_and(|p| p.exists())
    }

    /// Stores `bytes` and returns their hash.
    ///
    /// ⚠⚠ Touches mtime even when the blob is already present. That line looks
    /// like a redundant syscall on a hot dedup path and it is the reason the
    /// sweep cannot delete a blob an in-flight insert is about to reference.
    /// See the module docs, point 2.
    pub fn put(&self, bytes: &[u8]) -> Result<String, BlobError> {
        let hash = hash(bytes);
        let path = self.path_of(&hash)?;

        if path.exists() {
            touch(&path)?;
            return Ok(hash);
        }

        let dir = path.parent().expect("fanout always yields a parent");
        fs::create_dir_all(dir).map_err(|e| BlobError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;

        // The temp name carries the hash, so two processes storing the same
        // bytes do not collide on the scratch file, and a crashed run leaves a
        // name that says what it was.
        let tmp = self.root.join(TMP_DIR).join(format!("{hash}.partial"));
        let io = |p: &Path, e: io::Error| BlobError::Io {
            path: p.to_path_buf(),
            source: e,
        };
        {
            use std::io::Write;
            let mut f = fs::File::create(&tmp).map_err(|e| io(&tmp, e))?;
            f.write_all(bytes).map_err(|e| io(&tmp, e))?;
            // Durable before it is visible. A rename that lands ahead of the
            // data gives a correctly-named file with the wrong contents after a
            // crash, which content addressing turns from "missing" into "lying".
            f.sync_all().map_err(|e| io(&tmp, e))?;
        }
        fs::rename(&tmp, &path).map_err(|e| io(&path, e))?;
        Ok(hash)
    }

    /// Reads a blob, verifying it hashes to its own name.
    ///
    /// ⚠ The verification is not paranoia about disk errors. The name is a
    /// claim about the contents, and every consumer downstream — the sanitiser,
    /// the `lmmail-cid:` handler — treats the bytes as being the ones that were
    /// parsed and sized. A silently wrong body is worse than a missing one.
    pub fn get(&self, hash: &str) -> Result<Vec<u8>, BlobError> {
        let path = self.path_of(hash)?;
        let bytes = fs::read(&path).map_err(|e| BlobError::Io {
            path: path.clone(),
            source: e,
        })?;
        if blake3::hash(&bytes).to_hex().as_str() != hash {
            return Err(BlobError::Corrupt {
                hash: hash.to_string(),
            });
        }
        Ok(bytes)
    }

    /// Removes unreferenced blobs older than [`SWEEP_MIN_AGE`] — 06 §1, 06 §5.
    ///
    /// `now` is passed in rather than read from the clock so the delay can be
    /// tested without sleeping for a day.
    pub fn sweep(&self, conn: &Connection, now: SystemTime) -> Result<SweepReport, BlobError> {
        let live = referenced(conn)?;
        let mut report = SweepReport::default();
        let cutoff = now
            .checked_sub(SWEEP_MIN_AGE)
            .unwrap_or(SystemTime::UNIX_EPOCH);

        for entry in self.walk()? {
            let (path, name) = entry;
            // A name that is not a hash is not ours. Counting it and moving on
            // is deliberate: a sweep that deletes what it cannot explain is a
            // sweep that eventually deletes something that mattered.
            if fanout(&self.root, &name).is_err() {
                report.unrecognised += 1;
                continue;
            }
            report.examined += 1;
            if live.contains(&name) {
                continue;
            }
            let meta = match fs::metadata(&path) {
                Ok(m) => m,
                // Vanished under us. Nothing to sweep and nothing wrong.
                Err(_) => continue,
            };
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if mtime > cutoff {
                report.too_young += 1;
                continue;
            }
            if fs::remove_file(&path).is_ok() {
                report.removed += 1;
                report.bytes_freed += meta.len();
            }
        }
        Ok(report)
    }

    /// Every file under the two-level fanout, as `(path, file name)`.
    ///
    /// ⚠⚠ The `tmp/` skip below is **currently unreachable, and is kept
    /// deliberately** — measured 2026-08-19 by removing it and watching
    /// `the_scratch_directory_is_not_swept` stay green. The walk requires
    /// **two** directory levels before it looks at a file, and `tmp/` contains
    /// files directly, so its contents are already out of reach. That makes the
    /// skip defence against a future walk that flattens or deepens, not against
    /// anything today.
    ///
    /// It is stated rather than left as a comment claiming a guard that guards
    /// nothing — and `perturb-blob.sh` carries no row for it for the same
    /// reason: a control that cannot fail is not a control.
    fn walk(&self) -> Result<Vec<(PathBuf, String)>, BlobError> {
        let mut out = Vec::new();
        let io = |p: &Path, e: io::Error| BlobError::Io {
            path: p.to_path_buf(),
            source: e,
        };
        let top = match fs::read_dir(&self.root) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(io(&self.root, e)),
        };
        for a in top {
            let a = a.map_err(|e| io(&self.root, e))?;
            if !a.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            if a.file_name() == TMP_DIR {
                continue;
            }
            for b in fs::read_dir(a.path()).map_err(|e| io(&a.path(), e))? {
                let b = b.map_err(|e| io(&a.path(), e))?;
                if !b.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                for f in fs::read_dir(b.path()).map_err(|e| io(&b.path(), e))? {
                    let f = f.map_err(|e| io(&b.path(), e))?;
                    if f.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        let name = f.file_name().to_string_lossy().into_owned();
                        out.push((f.path(), name));
                    }
                }
            }
        }
        Ok(out)
    }
}

/// Every blob hash the store references.
///
/// ⚠⚠ TWO columns, and 06 §1 names one. `message_parts.blob_hash` is the
/// refcount §1 describes; `messages.raw_blob` is the full RFC822 source from
/// §3.2, which lives on a different table and would be swept 24 hours after it
/// was written by a sweep that took §1 literally. See the module docs, point 3.
pub fn referenced(conn: &Connection) -> Result<HashSet<String>, BlobError> {
    let mut set = HashSet::new();
    let mut stmt = conn.prepare(
        "SELECT blob_hash FROM message_parts WHERE blob_hash IS NOT NULL
         UNION
         SELECT raw_blob FROM messages WHERE raw_blob IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for r in rows {
        set.insert(r?);
    }
    Ok(set)
}

/// Sets mtime to now without rewriting the contents.
///
/// `File::set_times` rather than a rewrite: the bytes are already correct by
/// construction and rewriting them would be a second chance to write them
/// wrongly.
fn touch(path: &Path) -> Result<(), BlobError> {
    let io = |e: io::Error| BlobError::Io {
        path: path.to_path_buf(),
        source: e,
    };
    let f = fs::File::options().write(true).open(path).map_err(io)?;
    let now = SystemTime::now();
    f.set_times(fs::FileTimes::new().set_accessed(now).set_modified(now))
        .map_err(io)?;
    Ok(())
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tempfile::TempDir;

    fn blobs() -> (TempDir, Blobs) {
        let dir = TempDir::new().unwrap();
        let b = Blobs::open(dir.path().join("blobs")).unwrap();
        (dir, b)
    }

    /// A store with the two columns the reference set unions, and nothing else.
    /// Deliberately not `lm_store::Store`: this crate must not depend on the
    /// migration to be testable, and the query only touches two columns.
    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE messages (id INTEGER PRIMARY KEY, raw_blob TEXT);
             CREATE TABLE message_parts (id INTEGER PRIMARY KEY, blob_hash TEXT);",
        )
        .unwrap();
        c
    }

    fn age(path: &Path, by: Duration) {
        let f = fs::File::options().write(true).open(path).unwrap();
        let then = SystemTime::now() - by;
        f.set_times(fs::FileTimes::new().set_accessed(then).set_modified(then))
            .unwrap();
    }

    #[test]
    fn the_hash_is_blake3_of_the_bytes_and_the_path_is_the_spec_fanout() {
        let (_d, b) = blobs();
        let h = b.put(b"hello").unwrap();
        // Not self-referential: BLAKE3 of "hello" is a published value, so this
        // asserts the algorithm rather than asserting `hash` equals `hash`.
        assert_eq!(
            h, "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f",
            "06 §1 names BLAKE3; a different digest here is a different spec"
        );
        let p = b.path_of(&h).unwrap();
        assert_eq!(p, b.root().join("ea").join("8f").join(&h));
        assert!(p.is_file());
        assert_eq!(b.get(&h).unwrap(), b"hello");
    }

    #[test]
    fn identical_bytes_are_stored_once() {
        // 06 §1: "The same attachment forwarded through twenty messages is
        // stored once."
        let (_d, b) = blobs();
        let mut seen = Vec::new();
        for _ in 0..20 {
            seen.push(b.put(b"an attachment").unwrap());
        }
        assert!(seen.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(b.walk().unwrap().len(), 1);
    }

    #[test]
    fn a_hash_that_is_not_a_hash_never_becomes_a_path() {
        let (_d, b) = blobs();
        for bad in [
            "../../../etc/passwd",
            "",
            "ABCDEF",
            &"z".repeat(64),
            &"a".repeat(63),
            &"a".repeat(65),
            // Uppercase hex is a *valid* digest written the other way and is
            // still refused: one spelling per blob, or dedup silently doubles.
            &"A".repeat(64),
        ] {
            assert!(
                matches!(b.path_of(bad), Err(BlobError::BadHash { .. })),
                "{bad:?} must not resolve to a path"
            );
        }
    }

    #[test]
    fn a_blob_whose_contents_changed_is_refused_rather_than_returned() {
        let (_d, b) = blobs();
        let h = b.put(b"the real body").unwrap();
        fs::write(b.path_of(&h).unwrap(), b"something else entirely").unwrap();
        assert!(matches!(b.get(&h), Err(BlobError::Corrupt { .. })));
    }

    #[test]
    fn the_sweep_removes_only_what_is_unreferenced_and_old() {
        let (_d, b) = blobs();
        let c = conn();

        let referenced_part = b.put(b"part bytes").unwrap();
        let referenced_raw = b.put(b"rfc822 source").unwrap();
        let orphan_old = b.put(b"nobody wants this").unwrap();
        let orphan_new = b.put(b"written a moment ago").unwrap();

        c.execute(
            "INSERT INTO message_parts (blob_hash) VALUES (?1)",
            [&referenced_part],
        )
        .unwrap();
        c.execute(
            "INSERT INTO messages (raw_blob) VALUES (?1)",
            [&referenced_raw],
        )
        .unwrap();

        // Age everything except `orphan_new` past the delay.
        for h in [&referenced_part, &referenced_raw, &orphan_old] {
            age(
                &b.path_of(h).unwrap(),
                SWEEP_MIN_AGE + Duration::from_secs(60),
            );
        }

        let r = b.sweep(&c, SystemTime::now()).unwrap();
        assert_eq!(r.examined, 4);
        // ⚠ Ordered so each fault names itself. A sweep with no minimum age
        // takes the young orphan; an inverted comparison takes the young one
        // and spares the old. Asserting the counts first would print
        // `left: 2, right: 1` for both.
        assert!(
            b.contains(&orphan_new),
            "the young orphan was swept — the 24-hour delay is not holding"
        );
        assert!(
            !b.contains(&orphan_old),
            "an old unreferenced blob survived — nothing is ever reclaimed"
        );
        assert!(b.contains(&referenced_part), "swept a referenced part");
        assert!(b.contains(&referenced_raw), "swept a referenced raw source");
        assert_eq!(r.removed, 1, "exactly the old orphan");
        assert_eq!(r.too_young, 1, "the young orphan is protected by the delay");
    }

    /// ⚠⚠ THE ONE 06 §1's WORDING GETS WRONG.
    ///
    /// §1 defines the refcount as row counts in `message_parts`. `raw_blob` is
    /// on `messages`. A sweep that counts only what §1 names deletes every
    /// retained RFC822 source 24 hours after it is written — the app works for
    /// a day and then the bodies are gone.
    ///
    /// This test is the difference, stated as a failure: it holds a raw blob
    /// referenced by NOTHING in `message_parts` and asserts it survives.
    #[test]
    fn a_raw_blob_referenced_only_from_messages_survives_the_sweep() {
        let (_d, b) = blobs();
        let c = conn();
        let raw = b.put(b"From: a@b\r\n\r\nthe whole message").unwrap();
        c.execute("INSERT INTO messages (raw_blob) VALUES (?1)", [&raw])
            .unwrap();
        assert_eq!(
            c.query_row("SELECT count(*) FROM message_parts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0,
            "the point of this test is that message_parts is empty"
        );
        age(
            &b.path_of(&raw).unwrap(),
            SWEEP_MIN_AGE + Duration::from_secs(60),
        );

        let r = b.sweep(&c, SystemTime::now()).unwrap();
        // ⚠ The NAMED assertion first. `assert_eq!(r.removed, 0)` fires on the
        // same fault and prints `left: 1, right: 0`, which says nothing about
        // what broke — and a perturbation harness scores on the message.
        assert!(
            b.contains(&raw),
            "swept a referenced raw source: `referenced` has stopped unioning messages.raw_blob"
        );
        assert_eq!(r.removed, 0);
    }

    /// ⚠⚠ THE ONE CONTENT ADDRESSING GETS WRONG.
    ///
    /// A dedup hit that returns early without touching mtime leaves the blob
    /// carrying the age of the FIRST write. If that write was long ago and its
    /// references have since gone, the blob is old and unreferenced at exactly
    /// the moment a new insert is about to reference it — which is the race the
    /// 24-hour delay exists to close, walked straight through.
    ///
    /// Removing the `touch(&path)?` in `put` turns this red and nothing else.
    #[test]
    fn sweep_will_not_delete_a_blob_a_dedup_hit_just_refreshed() {
        let (_d, b) = blobs();
        let c = conn();
        let bytes = b"an attachment forwarded again";

        // Stored long ago; whatever referenced it is gone.
        let h = b.put(bytes).unwrap();
        age(&b.path_of(&h).unwrap(), SWEEP_MIN_AGE * 8);

        // It arrives again. The insert that will reference it has not
        // committed — this is the in-flight window 06 §1 names.
        let again = b.put(bytes).unwrap();
        assert_eq!(again, h, "same bytes, same name");

        let r = b.sweep(&c, SystemTime::now()).unwrap();
        assert_eq!(
            r.removed, 0,
            "the sweep deleted a blob an uncommitted insert is about to \
             reference — `put` is not touching mtime on a dedup hit"
        );
        assert_eq!(r.too_young, 1);
        assert!(b.contains(&h));
    }

    #[test]
    fn the_sweep_never_deletes_a_file_it_cannot_explain() {
        let (_d, b) = blobs();
        let c = conn();
        let stray = b.root().join("ab").join("cd");
        fs::create_dir_all(&stray).unwrap();
        let path = stray.join("README");
        fs::write(&path, b"not a blob").unwrap();
        age(&path, SWEEP_MIN_AGE * 8);

        let r = b.sweep(&c, SystemTime::now()).unwrap();
        assert_eq!(r.unrecognised, 1);
        assert_eq!(r.examined, 0, "a non-hash name is not a blob to examine");
        assert_eq!(r.removed, 0);
        assert!(path.is_file());
    }

    #[test]
    fn the_scratch_directory_is_not_swept() {
        let (_d, b) = blobs();
        let c = conn();
        // A crashed write leaves this behind. It is not referenced and it can
        // be arbitrarily old; the sweep must still not walk into `tmp/`.
        let partial = b
            .root()
            .join(TMP_DIR)
            .join(format!("{}.partial", "a".repeat(64)));
        fs::write(&partial, b"half a blob").unwrap();
        age(&partial, SWEEP_MIN_AGE * 8);

        let r = b.sweep(&c, SystemTime::now()).unwrap();
        assert_eq!(r, SweepReport::default(), "tmp/ is not part of the walk");
        assert!(partial.is_file());
    }

    #[test]
    fn a_partial_write_is_never_visible_under_the_final_name() {
        // The rename is what guarantees this; the assertion is that nothing is
        // left in tmp/ afterwards, so a reader either sees the whole blob or
        // no file at all.
        let (_d, b) = blobs();
        let h = b.put(&vec![7u8; 512 * 1024]).unwrap();
        assert!(b.contains(&h));
        assert_eq!(
            fs::read_dir(b.root().join(TMP_DIR)).unwrap().count(),
            0,
            "scratch left behind"
        );
    }

    #[test]
    fn an_empty_blob_root_sweeps_to_nothing_rather_than_erroring() {
        let dir = TempDir::new().unwrap();
        let b = Blobs::open(dir.path().join("blobs")).unwrap();
        assert_eq!(
            b.sweep(&conn(), SystemTime::now()).unwrap(),
            SweepReport::default()
        );
    }

    #[test]
    fn zero_length_bytes_are_a_blob_like_any_other() {
        // An empty attachment is legal MIME and hashes to a real name. Treating
        // it as "nothing to store" would leave `blob_hash` NULL and make an
        // empty part indistinguishable from an undownloaded one.
        let (_d, b) = blobs();
        let h = b.put(b"").unwrap();
        assert!(b.contains(&h));
        assert_eq!(b.get(&h).unwrap(), b"");
    }
}
