-- 0009 — the References graph, normalised, because a double-wildcard LIKE
-- cannot be served by an index and that is 86% of ingest.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ WHY: THE COST IS MEASURED, NOT SUSPECTED
-- ---------------------------------------------------------------------------
--
-- `lm_ingest::threading_closure` step 1 asks, for every stored message, whether
-- its `Message-ID` appears anywhere inside the `References`/`In-Reply-To` of the
-- batch, and the reverse. Written as `LIKE '%' || m.message_id_hdr || '%'` it
-- is a substring search with a leading wildcard, which no index can serve, over
-- the whole `messages` table, once per pass with every id of the pass.
--
-- Measured 2026-08-30 (docs/spike/closure-query-2026-08-30-s26-allids.log):
-- **85.7% of ingest at N=5000, exponent 2.16, one call per pass.** Session 26
-- located it after two wrong explanations, and the surviving one is the one
-- that was timed.
--
-- ---------------------------------------------------------------------------
-- ⚠ WHAT THIS CHANGES ABOUT MATCHING, STATED PLAINLY
-- ---------------------------------------------------------------------------
--
-- Substring matching is LOOSER than the threading algorithm it feeds.
-- `lm_thread` splits `References` on whitespace and strips angle brackets --
-- `summaries_for` has always done exactly that -- so the closure could pull in
-- messages the threader would then never link. Going through this table makes
-- the two agree BY CONSTRUCTION: the same tokens decide who is in the closure
-- and who gets threaded.
--
-- ⚠ It is not a pure narrowing. A `References` header written with commas and
-- no spaces (malformed, but real) yields one unusable token here and matched by
-- substring before. Such a message was already unthreadable by `lm_thread` for
-- the same reason, so the closure was doing work that could not produce a link.
-- Recorded because it IS a behaviour change, not because it is a regression.
--
-- ---------------------------------------------------------------------------
-- THE TABLE
-- ---------------------------------------------------------------------------
--
-- ⚠ `WITHOUT ROWID`: every access is by one of the two keys and the row is two
-- columns wide. A rowid table here would store the pair twice -- once in the
-- index, once in the table -- to serve lookups that never use a rowid.
--
-- ⚠ `ON DELETE CASCADE` is real here rather than decorative: `lm-store` sets
-- AND VERIFIES `foreign_keys=ON` per connection (see its `open`), and 06 §5's
-- retention sweep is a bare `DELETE FROM messages WHERE id IN (...)`. Without
-- the cascade that sweep would leave rows pointing at messages that no longer
-- exist, and step 1 would resurrect them into a closure.
CREATE TABLE message_refs (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  ref_msgid  TEXT    NOT NULL,
  PRIMARY KEY (message_id, ref_msgid)
) WITHOUT ROWID;

-- The direction the old query could not index: "who references THIS id".
CREATE INDEX idx_message_refs_ref ON message_refs(ref_msgid);

-- ---------------------------------------------------------------------------
-- THE BACKFILL
-- ---------------------------------------------------------------------------
--
-- ⚠⚠ THIS SPLIT MUST AGREE WITH `lm_ingest::split_refs`, WHICH IS RUST. Two
-- tokenisers for one string is two things that can disagree, and the
-- disagreement would look like a message that silently stops threading. The
-- Rust side is `split_whitespace()` then `unwrap_msgid` (`trim()` then
-- `trim_matches(['<','>'])`); this is the same operation:
--
--   · tabs, newlines and carriage returns become spaces, so a folded header
--     splits the same way `split_whitespace` splits it;
--   · empty tokens (runs of spaces) are dropped, which is what
--     `split_whitespace` does and what a naive `split(' ')` does not;
--   · `trim(tok,'<>')` strips any number of `<` and `>` from both ends, which
--     is `trim_matches(['<','>'])`.
--
-- ❗ There is a test that holds them together rather than a comment asking the
-- next session to be careful: `backfill_agrees_with_the_rust_tokeniser` builds
-- a store, applies this migration, and compares this table against
-- `split_refs` for every message.
INSERT OR IGNORE INTO message_refs (message_id, ref_msgid)
WITH RECURSIVE toks(id, tok, rest) AS (
  SELECT id,
         '',
         replace(replace(replace(
           coalesce(references_hdr, '') || ' ' || coalesce(in_reply_to, ''),
           char(9), ' '), char(10), ' '), char(13), ' ') || ' '
    FROM messages
  UNION ALL
  SELECT id,
         substr(rest, 1, instr(rest, ' ') - 1),
         substr(rest, instr(rest, ' ') + 1)
    FROM toks
   WHERE rest <> ''
)
SELECT id, trim(tok, '<>')
  FROM toks
 WHERE tok <> '' AND trim(tok, '<>') <> '';
