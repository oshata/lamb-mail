-- 0006 — `to:` and `cc:` stop sharing a column, and the index stops storing
-- JSON.
--
-- Two defects, one column, one rewrite. Both are in `messages_fts.recipients`,
-- which 0001 created and which nothing has been able to change since without a
-- re-index.
--
-- ⚠⚠ THIS IS THE LAST MIGRATION THAT CAN DO THIS FOR FREE, AND THAT IS THE
-- ONLY REASON IT IS HAPPENING NOW. 0005 emptied the index four commits ago on
-- the reasoning that the search layer did not exist yet. The search layer now
-- does, so the window is already closing: everything indexed between 0005 and
-- this migration is a message whose body text has no other home — `fts_body`
-- comes from a decode at ingest time and is not stored anywhere else, so a
-- rebuild can recover every header column from `messages` and cannot recover
-- the body for any message whose raw source was not retained. Today that is at
-- most the mail synced since 0005. After the first backfill lands it is the
-- whole store, and the same change costs a re-parse of every retained body and
-- silently loses body search for every message that has none.
--
-- ---------------------------------------------------------------------------
-- 1. `to:` matched Cc, and `cc:` matched To.
-- ---------------------------------------------------------------------------
--
-- `lm-ingest` joined To and Cc into one `recipients` column, so the index
-- could not tell them apart and 04 §6.2's two fields compiled to the same
-- thing. A field that means something other than it says is worse than a field
-- that is missing: `cc:alex`, used to find the threads Alex was only copied
-- on, returned every thread addressed TO Alex as well.
--
-- ⚠ Splitting the column is not enough on its own — see `fts_column` in
-- `lm-search`, where the two fields have to stop mapping to one name, and
-- `BM25_WEIGHTS`, which is POSITIONAL and silently reweights every column
-- after any column added without a weight beside it.
--
-- ---------------------------------------------------------------------------
-- 2. The index stored JSON, so `to:name` and `to:addr` matched everything.
-- ---------------------------------------------------------------------------
--
-- ⚠⚠ 06 §3.2 stores `messages.to_addrs` as a JSON array of `{name, addr}`, and
-- the FTS row was given that string LITERALLY. `unicode61` does not know it is
-- JSON; it tokenises the punctuation away and keeps the words, so every
-- message with any recipient carried the tokens `name` and `addr`, and every
-- message with a recipient that had no display name carried `null`.
--
-- Measured, not reasoned: against a two-row index, `recipients : "name"*` and
-- `recipients : "addr"*` each returned BOTH rows, and `recipients : "null"*`
-- returned the row whose recipient had no display name.
--
-- ❗ That last one is not merely noise. 03 §272 makes *"was there a display
-- name at all?"* a security fact about a message; storing it as the literal
-- token `null` made it queryable by anyone who typed a common surname. And
-- `to:name` returning the entire mailbox reads to a user as a search that is
-- broken, not as a search that is matching a JSON key.
--
-- The columns now hold what `sender` has always held: the display form and the
-- address, per recipient. `lm_ingest::addresses_fts` is the single place that
-- renders it, and it renders from the stored JSON rather than from a second
-- field on `IngestMessage` — a second field would have to be filled by every
-- caller that fills `to_addrs`, and the one that forgot would produce a
-- message that is stored, listed, threaded, and invisible to search.
-- ---------------------------------------------------------------------------

DROP TABLE messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, sender, to_addrs, cc_addrs, body, attachment_text,
  content='',
  contentless_delete=1,
  tokenize="unicode61 remove_diacritics 2",
  prefix='2 3 4'
);

-- ⚠ As in 0005: an `fts_map` row against an empty index is a message claiming
-- an index entry that is not there.
DELETE FROM fts_map;
