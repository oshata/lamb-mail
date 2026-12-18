-- 0011 — 04 §8's durable operation queue. "Every mutation the user makes while
-- offline — and in fact every mutation, period, since the queue is the only
-- write path — becomes an operation record."
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ SEQ IS PER-ACCOUNT. ORDERING IS PER-MAILBOX. THOSE ARE TWO THINGS.
-- ---------------------------------------------------------------------------
--
-- §8 says both, in adjacent bullets — "monotonic, per-account" and "Ordering is
-- per-mailbox. Operations on different mailboxes replay in parallel" — and they
-- collapse into one wrong thing very easily. There is ONE counter per account;
-- the per-mailbox order is that counter READ BACK filtered by mailbox. A
-- per-mailbox counter would make two mailboxes' operations incomparable, and
-- the account-wide barrier below needs them comparable.
--
-- ⚠ MAX(seq)+1 is safe here ONLY because the store is single-writer (06 §2). It
-- is not a general pattern and it is not safe if that ever changes.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ mailbox_id IS NULL MEANS ACCOUNT-WIDE BARRIER, NOT "UNORDERED"
-- ---------------------------------------------------------------------------
--
-- CreateMailbox has no mailbox yet. The conservative reading is the safe one: a
-- NULL-mailbox operation waits for everything before it and blocks everything
-- after it. Rare enough that serialising costs nothing, and "unordered" would
-- let a Move into a mailbox overtake the CreateMailbox that makes it exist.
--
-- ---------------------------------------------------------------------------
-- ⚠ not_before IS NOT IN §8's STRUCT, AND IS NEEDED ANYWAY
-- ---------------------------------------------------------------------------
--
-- §8 has `attempts` but no deadline, and a retry schedule with no deadline
-- busy-loops on a failed operation. The curve is NOT invented here: it is
-- lm_sync::schedule::BACKOFF, 30 s → 1 m → 5 m → 15 m capped, already tested.
--
-- ⚠⚠ BUT lm-store CANNOT IMPORT IT. This crate is a LEAF — zero lm-* deps, by
-- design, checked 2026-09-04 — so the curve cannot live here. This column
-- stores an ABSOLUTE DEADLINE the caller computed; the policy stays in lm-sync
-- and lm-app, which depends on both, applies it. That is exactly how retention
-- already works: `sync_engine.rs` computes `secs` and passes it in.
--
-- ---------------------------------------------------------------------------
-- ⚠ THE mailbox_id CASCADE IS DELIBERATE AND HAS A LATENT EDGE
-- ---------------------------------------------------------------------------
--
-- Nothing in crates/ issues `DELETE FROM mailboxes` today — checked 2026-09-04,
-- and stamped because an absence-claim without a date is indistinguishable from
-- one nobody has re-checked. So the cascade never fires. IF a future resync
-- starts dropping and recreating mailboxes, it would silently discard queued
-- user intent. Recorded rather than defended against, because the defence
-- (ON DELETE SET NULL) would turn a Move into an account-wide barrier pointing
-- at nothing, which is worse.
--
-- ⚠ Additive in the same sense as 0009 and 0010: one table and three indexes.
-- It reads nothing and writes nothing that already exists, so a store that
-- fails part-way through leaves the mail untouched. No triggers, unlike 0010 —
-- this table has exactly one writer and shadows nothing.

CREATE TABLE operations (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER NOT NULL REFERENCES accounts(id)  ON DELETE CASCADE,
  seq               INTEGER NOT NULL,
  mailbox_id        INTEGER          REFERENCES mailboxes(id) ON DELETE CASCADE,
  kind              TEXT    NOT NULL,
  target            TEXT    NOT NULL,
  payload           BLOB    NOT NULL,
  idempotency_key   TEXT    NOT NULL UNIQUE,
  attempts          INTEGER NOT NULL DEFAULT 0,
  state             TEXT    NOT NULL DEFAULT 'Pending'
                      CHECK (state IN ('Pending','InFlight','Done','Failed')),
  created_at        INTEGER NOT NULL,
  not_before        INTEGER,
  last_error        TEXT
);

-- The per-account counter must be dense and unique, or the ordering is not a
-- total order and the barrier cannot be expressed.
CREATE UNIQUE INDEX idx_ops_account_seq ON operations(account_id, seq);

-- The dispatcher's only hot query. Partial, because Done and Failed rows stay
-- for the UI and would otherwise dominate the index.
-- ⚠ Covers BOTH live states, not just Pending: the head-of-queue test has to see
-- InFlight rows or an operation whose predecessor is in flight looks like the
-- head. See `lm_store::operations::ready`.
CREATE INDEX idx_ops_live ON operations(account_id, mailbox_id, seq)
  WHERE state IN ('Pending','InFlight');

-- ⚠ Surfacing failure is a REQUIREMENT, not a UI nicety: §8's "Failure is
-- visible ... and it does not block the rest of the queue."
CREATE INDEX idx_ops_failed ON operations(account_id) WHERE state = 'Failed';
