-- 0008 — persist the indexed body text, so an FTS row can be REBUILT.
--
-- Groundwork for 04 §172's attachment-text extraction. Nothing about this
-- migration is about attachments; it is about the constraint that makes filling
-- `attachment_text` impossible without it.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ WHY: A CONTENTLESS FTS5 ROW CANNOT BE PART-UPDATED, AND CANNOT BE READ.
-- ---------------------------------------------------------------------------
--
-- Measured against the BUNDLED SQLite (3.50.2), not reasoned about:
--
--   UPDATE messages_fts SET attachment_text=? WHERE rowid=?
--     -> "cannot UPDATE a subset of columns on fts5 contentless-delete table"
--   DELETE then INSERT
--     -> allowed (this is what `contentless_delete=1` bought in 0005)
--   SELECT body FROM messages_fts
--     -> NULL. A contentless table stores the INDEX, not the text.
--
-- So writing attachment text means rewriting the whole six-column row, and the
-- rewrite has to supply every other column from somewhere. Five come back off
-- `messages`: `subject`, `sender_name`/`sender_addr`, `to_addrs`, `cc_addrs`.
--
-- ❗ THE SIXTH DOES NOT. The indexed body is a DECODE performed at ingest
-- (`lm_ingest`'s `fts_body`) and it is written straight into the index and
-- nowhere else. `messages.preview` is ~200 characters for the list, not the
-- indexed text, and `raw_blob` is a hash that is nullable *"if retained"*.
--
-- ⚠⚠ WITHOUT THIS COLUMN THE FAILURE IS SILENT AND IT IS THE WORST SHAPE HERE.
-- Rewriting the row to add attachment text while supplying an empty body would
-- DESTROY the body indexing for that message. Nothing errors. The message stays
-- in the list, opens normally, and simply stops matching searches for words in
-- its own body — a search that quietly returns less is indistinguishable from a
-- search that found less.
--
-- ---------------------------------------------------------------------------
-- ⚠ WHAT THIS ALSO FIXES, AND IT IS NOT A SIDE EFFECT WORTH HIDING
-- ---------------------------------------------------------------------------
--
-- 0005 and 0006 both emptied `messages_fts` and NEITHER COULD REPOPULATE IT,
-- because the text had no home outside the index. That is why every store made
-- before 2026-08-21 finds nothing for existing mail, why `search_messages`
-- returns `usedIndex`, and why 03 §5 needed a third empty state to say so.
-- With the body persisted, a rebuild becomes possible for the first time.
-- ❗ This migration does NOT perform one — there is nothing to rebuild FROM for
-- existing rows, and inventing a backfill here would write empty bodies over
-- rows that still have real indexed text. See `attach_text_state = 'blocked'`.

ALTER TABLE messages ADD COLUMN fts_body TEXT;

-- The lazy queue's state — 04 §172 extracts "on a low-priority queue rather
-- than during sync", so a message has to carry where it got to.
--
--   'pending'  has attachments, not looked at yet          -> the queue's work
--   'done'     extracted (possibly to an empty string)
--   'none'     no attachment this build can extract text from
--   'failed'   extraction was attempted and refused        -> NOT retried
--   'blocked'  ⚠ pre-0008 row: `fts_body` is NULL, so the FTS row cannot be
--              rewritten without destroying its body indexing. Declared rather
--              than silently skipped, so the count is visible and a future
--              reindex has something to select on.
--
-- ⚠ 'failed' is terminal ON PURPOSE. A malformed PDF fails the same way every
-- time, and a queue that retries it forever is a background loop that never
-- drains — the sweep equivalent of an animation that never stops.
ALTER TABLE messages ADD COLUMN attach_text_state TEXT NOT NULL DEFAULT 'pending';

-- ⚠⚠ EVERY EXISTING ROW IS 'blocked', NOT 'pending'. They predate `fts_body`,
-- so this migration cannot supply one, and their FTS row must not be rewritten.
-- Marking them 'pending' would hand the queue a work item whose only possible
-- outcome is the silent data loss this whole migration exists to prevent.
--
-- ⚠ CORRECTED 2026-08-29. This said their body text is "UNRECOVERABLE", full
-- stop, and that is too strong — it is unrecoverable *from here*. A migration
-- is SQL and cannot reach the blob store, but `message_parts.blob_hash` dates
-- from 0001, so a pre-0008 store already holds every part's DECODED bytes on
-- disk. An application-level reindex CAN re-derive `fts_body` from them.
-- ❗ MEASURED, not argued: `cargo run --example reindex-feasibility -p lm-ingest`
-- ingests through the real path, simulates this very UPDATE, and reads each
-- blocked row's body back out — 12 of 12, each verified to be that message's
-- OWN body rather than merely readable bytes. See
-- `docs/spike/reindex-feasibility-2026-08-29-s24.log`.
-- ⚠ The objection this comment makes is still right: doing it IN A MIGRATION
-- would write empty bodies. The correction is only that "not here" was written
-- as "not possible", and a future session reading it would have been told the
-- reindex path is impossible when it is merely unbuilt.
UPDATE messages SET attach_text_state = 'blocked';

-- ⚠ Partial index: the queue asks "what is left to do", which is a tiny subset
-- of a table that can hold 200k rows. Indexing every state would be indexing
-- mostly 'done'.
CREATE INDEX idx_msg_attach_pending
    ON messages (id)
    WHERE attach_text_state = 'pending';
