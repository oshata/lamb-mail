-- 0005 — the two things a retention sweep cannot be written without.
--
-- Transcribed from docs/06-data-model.md §5, whose `messages` row makes message
-- lifetime a RETENTION policy, and from the deletion policy recorded in
-- docs/04-mail-engine.md §2.3, which chose "unfile, do not delete" twice — once
-- for `VANISHED` and once for a `UIDVALIDITY` reset — on the explicit reasoning
-- that a background sweep would collect the orphans. Until now that sweep did
-- not exist, so orphaned `messages` rows accumulated from both sources and
-- nothing removed them. This migration is what makes the sweep possible; it is
-- not the sweep.
--
-- ⚠⚠ THIS IS THE FIRST DESTRUCTIVE MIGRATION IN THE TREE, AND 06 §4 HAS A RULE
-- FOR THAT WHICH NOTHING IMPLEMENTED. *"Any migration that drops or rewrites a
-- column copies `store.db` to `store.db.pre-NNNN` first and keeps it for 7
-- days."* 0002 rebuilt two tables and escaped the rule by proving they were
-- empty; 0003 and 0004 were additive. This one drops a table with contents, so
-- the rule finally binds. `Store::snapshot_before` is the implementation, and
-- it uses `VACUUM INTO` rather than a file copy — see the note there, because a
-- file copy of a WAL-mode database is the failure this whole file is a lesson
-- about: it succeeds, produces a file, and omits every uncommitted page.
--
-- ---------------------------------------------------------------------------
-- 1. `messages_fts` gains `contentless_delete=1`.
-- ---------------------------------------------------------------------------
--
-- FTS5 with `content=''` stores no copy of the source text and, without this
-- option, REFUSES a `DELETE` outright. So the deletion policy in 04 §2.3 was
-- not merely a preference: a sweep that removed a `messages` row would leave
-- the indexed TEXT of deleted mail on disk, reachable by nothing and removable
-- by nothing. `fts_map` cascades away and the FTS row does not.
--
-- ⚠⚠ THE OPTION CANNOT BE ADDED TO AN EXISTING TABLE. There is no
-- `ALTER TABLE ... SET` for an FTS5 option; the table has to be dropped and
-- recreated. And because `content=''` means the index holds the ONLY copy of
-- the tokens, dropping it destroys them — they cannot be rebuilt from
-- `messages`, whose `body` text is derived at parse time by `lm-ingest`
-- (`Insert::fts_body`) from the MIME body and is not stored in any column.
-- Re-indexing means re-parsing every message from its blobs, and it is
-- IMPOSSIBLE for a message whose `body_state` is 'none'.
--
-- ✅ SO IT IS DROPPED AND RECREATED EMPTY, AND THE REASON THAT IS ACCEPTABLE IS
-- MEASURED RATHER THAN HOPED: nothing in the product queries this index. The
-- only non-test reference is `Store::fts5_probe`, which inserts, counts and
-- rolls back. `lm-ingest` writes the index and no reader exists — 04 §6 and
-- 03 §9's search layer are unbuilt. The index is write-only today, so emptying
-- it regresses nothing that any user can observe.
-- ⚠ This is therefore the CHEAPEST this migration will ever be. The day the
-- search layer lands, the same change costs a re-index pass over every stored
-- message and still cannot recover the bodies it has no source for. Doing it
-- now is the whole reason it is a two-statement migration instead of a slice.
--
-- ⚠ `fts_map` is emptied with it. Its rows map an FTS rowid to a message, and
-- against an empty index every one of them is a message claiming an index
-- entry that is not there — the "a table says yes and the thing it points at
-- is gone" state this tree keeps finding. `message_id` is UNIQUE, so leaving
-- them would also make a future re-index an UPSERT for no reason.
DROP TABLE messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, sender, recipients, body, attachment_text,
  content='',
  contentless_delete=1,
  tokenize="unicode61 remove_diacritics 2",
  prefix='2 3 4'
);

DELETE FROM fts_map;

-- ---------------------------------------------------------------------------
-- 2. `messages.unfiled_at` — when the sweep first saw this message orphaned.
-- ---------------------------------------------------------------------------
--
-- ⚠⚠ THE SWEEP NEEDS A DELAY, AND THE DELAY MUST BE MEASURED FROM WHEN THE ROW
-- BECAME GARBAGE — NOT FROM WHEN IT WAS WRITTEN. `messages.updated_at` is the
-- obvious column and it is the wrong one, for exactly the reason 06 §1 records
-- about blob mtimes: a message stored last year and unfiled thirty seconds ago
-- carries a year-old `updated_at`, so a sweep reading it collects the row
-- immediately.
--
-- That is not hypothetical. 04 §2.3 step 2 drops a mailbox's local UIDs and
-- then re-links the bodies by `Message-ID` + `INTERNALDATE` + `RFC822.SIZE`.
-- Between those two moments every message in that mailbox is orphaned. A sweep
-- reading `updated_at` deletes them mid-reset, the re-link finds nothing, and
-- every message is re-downloaded — the optimisation lost, silently, with
-- identical row counts either way.
--
-- ❗ THIS COLUMN IS WRITTEN BY THE SWEEP, NOT BY THE CODE THAT UNFILES. That
-- was the other way round for one draft, and the reason it changed is worth
-- recording: there are two production sites that FILE a message
-- (`lm_ingest::insert` and `lm_sync::reset::relink`) and two that UNFILE one
-- (`lm_sync::reconcile::apply_vanished` and `lm_sync::reset::drop_local_uids`),
-- and stamping at each of the four is the arrangement where the fifth site
-- added later forgets. `lm_store::retention` instead MARKS on one visit and
-- COLLECTS on a later one, so the rule lives in one function and any future
-- path that files or unfiles a message is covered without knowing this column
-- exists.
--
-- ⚠ The cost, stated: the delay starts when the sweep first NOTICES, so a
-- message is collected up to one sweep interval later than the pure reading of
-- 06 §5 would have it. That is the direction that cannot lose mail.
--
-- ⚠⚠ AND THE COLUMN MUST BE CLEARED WHEN A MESSAGE IS RE-FILED — which is
-- subtler than it looks, because collection re-checks membership anyway, so a
-- stale stamp cannot by itself delete a filed message. What it does is restart
-- the clock in the wrong place: a message unfiled Monday, re-filed Tuesday and
-- unfiled again Wednesday still carries Monday's stamp and is collected two
-- days early. This is `lm_blob::Blobs::put`'s mtime touch in SQL — the
-- dedup-shaped bug is a timestamp that records the first event rather than the
-- latest one. `a_refiled_message_does_not_keep_its_unfiled_stamp` is the test
-- that fails when someone drops the clear.
--
-- ⚠ NULL means "filed, or not yet marked", which is the direction that cannot
-- lose mail: an orphan nothing marked is never collected, which costs disk.
-- The reverse — a stamp on a filed message — loses the message.
--
-- ⚠ ADDITIVE. One nullable column and one partial index, no table rebuilt. The
-- destructive half of this migration is the FTS drop above; this half would not
-- have needed the snapshot on its own.
ALTER TABLE messages ADD COLUMN unfiled_at INTEGER;

-- Both halves of the sweep read exactly this set — "the marked messages" — and
-- it is a handful of rows in a table with every message in it. Partial for the
-- reason 06 §3.2's other partial indexes are: the predicate IS the query.
CREATE INDEX idx_msg_unfiled ON messages(unfiled_at) WHERE unfiled_at IS NOT NULL;
