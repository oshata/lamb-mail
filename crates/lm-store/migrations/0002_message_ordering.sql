-- 0002 — the ordering columns, their indexes, and the collation stamp.
--
-- Transcribed from docs/06-data-model.md §3.2 and its "Ordering, and the
-- `collation_state` stamp" section, which five probes and four settled
-- sub-decisions arrived at and which no migration created until now. It lands
-- WITH `lm-ingest` — the code that writes these columns — because a sort-key
-- column nothing populates and a stamp with nothing to stamp are exactly the
-- empty tables 06 §4's rule is about.
--
-- WHY THIS REBUILDS TWO TABLES RATHER THAN ALTERING THEM.
--
-- `messages.sender_display` is `TEXT NOT NULL` in 06 §3, and SQLite's
-- `ALTER TABLE ... ADD COLUMN` cannot add a NOT NULL column without a DEFAULT.
-- A `DEFAULT ''` would linger in the shipped schema forever and would let an
-- INSERT that forgets the column succeed with an empty display name — which is
-- the one thing sub-decision 1 made a NOT NULL column to prevent, since
-- `sender_sort_key == ICU(sender_display)` is only checkable in SQL when the
-- right-hand side cannot be silently absent. The rebuilt tables therefore carry
-- exactly 06 §3's text, with no default that the spec does not have.
--
-- REBUILDING IS ONLY SAFE BECAUSE THESE TABLES ARE EMPTY, AND THAT IS CHECKED
-- RATHER THAN ASSUMED. At v1 the application has no code path that inserts a
-- message: `messages`, and therefore every table holding a NOT NULL reference
-- to it, can only be empty. That is true today and is a bad thing to leave as a
-- comment, so the guard below states it as a constraint. If it is ever false,
-- this migration aborts its transaction and the store stays at v1 — a loud
-- refusal instead of a silent `DROP TABLE`.
CREATE TABLE _0002_guard (
  n INTEGER NOT NULL
    CONSTRAINT tables_rebuilt_by_0002_must_be_empty CHECK (n = 0)
);
INSERT INTO _0002_guard SELECT count(*) FROM messages;
INSERT INTO _0002_guard SELECT count(*) FROM message_mailboxes;
DROP TABLE _0002_guard;

-- With `foreign_keys = ON` — which lm-store sets AND verifies — a DROP performs
-- an implicit DELETE that fires the four ON DELETE CASCADE clauses pointing at
-- `messages`. The guard above is what makes that a no-op rather than a data
-- loss; the recompute spike demonstrated the same mechanism deleting rows when
-- the target was not empty (docs/spike/recompute-schedule-2026-08-13.md).
DROP INDEX idx_msg_mailbox_date;
DROP TABLE message_mailboxes;

DROP INDEX idx_msg_date_recv;
DROP INDEX idx_msg_thread;
DROP INDEX idx_msg_msgid;
DROP INDEX idx_msg_sender;
DROP INDEX idx_msg_unread;
DROP INDEX idx_msg_flagged;
DROP TABLE messages;

CREATE TABLE messages (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  thread_id         INTEGER REFERENCES threads(id),
  message_id_hdr    TEXT,                 -- RFC 5322 Message-ID, unwrapped
  in_reply_to       TEXT,
  references_hdr    TEXT,                 -- space-joined
  subject           TEXT,
  base_subject      TEXT,                 -- RFC 5256 normalised, for threading + grouping
  -- ⚠ `sender_name` stays nullable and faithful to the header. 03 §272 makes
  -- "was there a display name at all?" a SECURITY fact — the address is omitted
  -- when it merely repeats the name — and collapsing the two here would destroy
  -- that distinction irreversibly on a field the threat model treats as
  -- attacker-controlled. `sender_display` is the collapse, kept beside it.
  sender_name       TEXT,                 -- faithful to the header; NULL when absent
  sender_addr       TEXT,
  sender_display    TEXT NOT NULL,        -- sender_name, or sender_addr when NULL — what the UI shows
  -- TWO key slots, not one. collation_state.active_key names the live one; a
  -- recompute fills the other and publishes it with a single-row update, so the
  -- list is never ordered by a half-rewritten column.
  sender_sort_key_a BLOB,                 -- ICU key over sender_display
  sender_sort_key_b BLOB,                 -- the same, under the other collation generation
  to_addrs          TEXT,                 -- JSON array of {name, addr}
  cc_addrs          TEXT,
  bcc_addrs         TEXT,
  reply_to_addrs    TEXT,
  date_sent         INTEGER,              -- from Date:, epoch seconds
  date_received     INTEGER NOT NULL,     -- INTERNALDATE / receivedAt
  size_bytes        INTEGER NOT NULL DEFAULT 0,
  flags             INTEGER NOT NULL DEFAULT 0,   -- bitfield: seen, answered, flagged, draft, deleted, forwarded
  flag_colours      INTEGER NOT NULL DEFAULT 0,   -- 7-bit colour mask
  category          TEXT,                 -- FR-4.9, nullable
  category_source   TEXT,                 -- 'model'|'rule'|'user'
  has_attachments   INTEGER NOT NULL DEFAULT 0,
  is_vip            INTEGER NOT NULL DEFAULT 0,
  security          TEXT,                 -- JSON: {signed, sig_valid, encrypted, signer}
  preview           TEXT,                 -- first ~200 chars of text body, for the list
  body_state        TEXT NOT NULL,        -- 'none'|'partial'|'full'
  quirks            INTEGER NOT NULL DEFAULT 0,   -- parse-anomaly bitmask
  raw_blob          TEXT,                 -- BLAKE3 of full RFC822 source, if retained
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL
);

-- A message can be in several mailboxes (Gmail labels, JMAP mailboxIds).
--
-- THIS IS THE LIST-QUERY TABLE. It carries whatever the message list orders by,
-- duplicated from `messages`, because the list always filters by mailbox and an
-- index on `messages` alone cannot serve "this mailbox, ordered by X" — the
-- filter and the ordering column live on opposite sides of the join. Measured:
-- ordering a mailbox without these costs 32-140 ms per page against 1.6 ms with
-- them. See docs/spike/offset-mailbox-2026-08-13.md.
--
-- Adding a column here is therefore a deliberate act with a stated rule, not a
-- convenience: a new list sort order needs its column here, and every column
-- here has to be maintained by ingest and rewritten on the moves and recomputes
-- measured in docs/spike/mm-churn-2026-08-13.md.
CREATE TABLE message_mailboxes (
  message_id        INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  mailbox_id        INTEGER NOT NULL REFERENCES mailboxes(id) ON DELETE CASCADE,
  -- Denormalised from messages, solely so the list can be ordered in the query.
  sender_sort_key_a BLOB,                 -- ICU key over sender_display; two slots, as above
  sender_sort_key_b BLOB,
  sender_display    TEXT,                 -- what the UI shows: name, or address
  date_received     INTEGER,              -- the default ordering
  PRIMARY KEY (message_id, mailbox_id)
);

-- One row. The sort keys in both tables are only valid under these, and nothing
-- about the stored bytes announces it when they are not — which is why the
-- invalidation key is (locale, ICU version) and not locale alone.
--
-- ⚠ `locale` is the tag the UI resolved, NEVER one Rust derived. ICU's
-- `uloc_getDefault` reads the POSIX environment while WebKitGTK feeds JSC from
-- GLib's language list; a Rust side that resolved its own would generate keys
-- in an order the webview does not use, silently (spike Finding 15).
CREATE TABLE collation_state (
  id                INTEGER PRIMARY KEY CHECK (id = 1),
  locale            TEXT NOT NULL,    -- the tag the UI resolved, never one Rust derived
  icu_version       TEXT NOT NULL,    -- sort keys are NOT stable across ICU/CLDR versions
  active_key        TEXT NOT NULL     -- which slot the list orders by: 'a' or 'b'
                      CHECK (active_key IN ('a','b')),
  updated_at        INTEGER NOT NULL
);

-- Membership lookup, and the two list orderings. ⚠ The first of these used to be
-- named idx_msg_mailbox_date and indexed mailbox_id alone — a name promising an
-- ordering the definition could not supply, which is why "this mailbox, newest
-- first" sorted the entire mailbox on every open (32 ms for page ZERO).
CREATE INDEX idx_mm_mailbox         ON message_mailboxes(mailbox_id);
CREATE INDEX idx_mm_mailbox_date    ON message_mailboxes(mailbox_id, date_received, message_id);
-- One per key slot, so a recompute can build the inactive index without the live
-- one changing under a reader.
CREATE INDEX idx_mm_sender_a        ON message_mailboxes(mailbox_id, sender_sort_key_a,
                                                         sender_display, message_id);
CREATE INDEX idx_mm_sender_b        ON message_mailboxes(mailbox_id, sender_sort_key_b,
                                                         sender_display, message_id);
-- The same orderings for the unfiltered "all mail" view, which cannot be served
-- from message_mailboxes: a message in two mailboxes has two rows there.
CREATE INDEX idx_msg_date_recv      ON messages(date_received DESC);
CREATE INDEX idx_msg_sender_a       ON messages(sender_sort_key_a, sender_display, id);
CREATE INDEX idx_msg_sender_b       ON messages(sender_sort_key_b, sender_display, id);
CREATE INDEX idx_msg_thread         ON messages(thread_id, date_received);
CREATE INDEX idx_msg_msgid          ON messages(message_id_hdr);
CREATE INDEX idx_msg_sender         ON messages(sender_addr);
-- The partial indices are the point: "unread across all accounts, newest
-- first" is the most common query in the app and must not scan.
CREATE INDEX idx_msg_unread         ON messages(account_id, date_received DESC)
                                     WHERE (flags & 1) = 0;
CREATE INDEX idx_msg_flagged        ON messages(date_received DESC) WHERE flag_colours != 0;
