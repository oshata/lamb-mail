# ADR-0002 — SQLite with a single writer as the local store

**Status:** accepted · **Date:** 2026-08-11

## Context

The store must hold ~200k+ messages with sub-150 ms full-text search (NFR-3), survive `SIGKILL` without loss (NFR-6), support offline mutation with later reconciliation, embed in a desktop app with no server, and remain inspectable and exportable so users are not locked in.

Historically, mail clients that invented their own on-disk format (Maildir-plus-index, custom mbox derivatives, bespoke B-trees) have paid for it in corruption bugs, index/data divergence, and migration pain.

## Decision

**SQLite in WAL mode** as the single store for all structured data, with FTS5 for search and `sqlite-vec` for embeddings. Message bodies and attachments live in a **content-addressed blob directory** keyed by BLAKE3, referenced from the database.

**All writes go through one task.** Reads are concurrent; writes are serialised through an mpsc channel to a dedicated writer.

## Consequences

**Positive**
- One durability model for everything. Transactions are the mechanism, not a convention.
- FTS5 gives BM25-ranked full-text search inside the same transaction as the data write, so index and data cannot diverge.
- WAL means readers never block on the writer — the message list stays at 60 fps during a sync (NFR-2).
- The single-writer rule eliminates `SQLITE_BUSY` handling as a class of bug and makes every transaction boundary reviewable in one file.
- Blobs outside the database keep it small and fast, deduplicate repeated attachments, and let the OS page cache do its job.
- Content addressing makes attachment dedup free and integrity checking trivial.
- The store is inspectable with `sqlite3`, which is worth a great deal during support and debugging.

**Negative**
- Write throughput is bounded by one thread. Measured at ~50k rows/s with batching, which is far above the ~1k/s a fast initial sync produces. Acceptable.
- Two things to keep consistent (database and blob directory), handled by refcount-driven sweeping with a 24-hour delay to avoid racing an in-flight insert.
- `sqlite-vec` is a younger extension than the rest of the stack; brute-force vector search over ~200k rows is ~50 ms, which is acceptable, and the component is isolated enough to replace.

**Neutral**
- Schema migrations are forward-only. Downgrade is refused explicitly at open rather than attempted.

## Alternatives considered

**Maildir + a separate index.** Standard, tool-compatible, human-inspectable. Rejected because index/store divergence is *the* classic failure mode of this design, per-message files perform badly at 200k+ on some filesystems, and atomic multi-message operations require a transaction mechanism you then have to build.

**Embedded key-value store (`redb`, `sled`, RocksDB).** Fast writes, simple API. Rejected because full-text search, secondary indices, and ad-hoc query would all have to be built on top — reimplementing the parts of SQLite that this application most depends on.

**DuckDB.** Excellent analytical performance. Rejected: optimised for OLAP, not for the many-small-transactions OLTP pattern of a mail client, and its FTS is less mature.

**Multi-writer SQLite with `BEGIN IMMEDIATE`.** Would allow parallel writes. Rejected because the added throughput is not needed and the cost is `SQLITE_BUSY` retry logic scattered across every call site — a well-known source of subtle, timing-dependent corruption.

**One database per account.** Simpler deletion, natural isolation. Rejected because unified inbox, cross-account threading, and global search would all require cross-database queries, and `ATTACH` limits and query planning across attached databases would make the hottest paths in the app the most awkward ones.
