-- 0010 — one row per (mailbox, thread), because collapsing threads in a query
-- costs 350 ms a page and NFR-2's budget for a whole frame is 16.67 ms.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ WHY: THE COST IS MEASURED, NOT SUSPECTED
-- ---------------------------------------------------------------------------
--
-- 03 §5's list shows one row per THREAD and it is ON BY DEFAULT, while
-- `list::page` pages MESSAGES. So the row set the user sees was never the row
-- set the store could page, and the virtualiser was switched off for the
-- default view — leaving it fetching one page of a 200,000-message mailbox.
--
-- `list::thread_page` closed that with a window function, and was measured on
-- 2026-09-01 (docs/spike/threadpage-cost-2026-09-01-s31.log):
--
--     30-row page, 200k store   offset 0    1000     5000
--     flat                      0.000 s   0.001 s  0.004 s
--     thread-collapsed          0.344 s   0.356 s  0.359 s
--
-- FLAT ACROSS OFFSETS, because the cost is not the offset: the window function
-- must sort the whole mailbox before it can take thirty rows. `EXPLAIN QUERY
-- PLAN` shows two `USE TEMP B-TREE FOR ORDER BY`. That is twenty-one frames of
-- NFR-2's budget per page fetch, while the user is scrolling.
--
-- So the collapse is materialised here instead, and the page becomes an index
-- scan like the flat one.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ WHY TRIGGERS AND NOT CALL SITES
-- ---------------------------------------------------------------------------
--
-- `message_mailboxes` is written from FIVE places: `lm-ingest`, `lm-sync`'s
-- `reconcile`, `reset` and `mailbox`, and `lm-store`'s `retention`. A
-- hand-maintained index that one of them forgets is not broken loudly — it
-- silently shows the wrong count, or drops a thread out of the list. This
-- project has paid for "two copies that drift" more than once.
--
-- ⚠ The cost is a real one and is named rather than hidden: these triggers fire
-- on every membership insert, so ingest does more work per message than it did.
-- Ingest linearity is a property session 26 spent a whole session establishing,
-- and it MUST be re-measured against this change rather than assumed.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ WHAT A "THREAD" IS, AND WHY THE KEY IS NEGATIVE FOR SINGLETONS
-- ---------------------------------------------------------------------------
--
-- `COALESCE(thread_id, -id)`. A message the threader never joined to anything
-- is its own thread of one, rather than being dropped or bucketed with every
-- other NULL. Thread ids are positive (`INTEGER PRIMARY KEY`), so negating a
-- message id cannot collide with one.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ SCOPED TO THE MAILBOX, NOT TO THE STORE
-- ---------------------------------------------------------------------------
--
-- `last_date` is the newest message of this thread **in this mailbox**, and
-- `message_count` counts only members of this mailbox. `threads.last_date` is
-- the store-wide figure and is deliberately NOT what this is: ordering INBOX by
-- a date belonging to a message in Archive sorts the list by something the user
-- cannot see, and a chevron reading 12 that opens to show 3 is a promise the
-- view cannot keep.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ THE DELETE PATH, WHICH IS WHERE THIS DESIGN WAS DECIDED BY MEASUREMENT
-- ---------------------------------------------------------------------------
--
-- Measured on 2026-09-01 with a throwaway SQLite fixture, because the answer
-- decides the whole shape:
--
--   * deleting a `message_mailboxes` row DIRECTLY  -> the `messages` parent IS
--     still visible from an AFTER DELETE trigger (thread_id readable);
--   * deleting the MESSAGE, so the cascade removes the membership row -> the
--     trigger still fires, but the parent is ALREADY GONE and the lookup
--     returns NULL.
--
-- So the delete path must NOT depend on reading `messages` from the membership
-- trigger. Instead `BEFORE DELETE ON messages` does that work — measured to fire
-- FIRST, while the row and all its memberships are still there — and the
-- cascade's own membership triggers then find a NULL key, match no row, and are
-- a no-op BY CONSTRUCTION rather than by luck.
--
-- ⚠ The alternative was denormalising `thread_key` onto `message_mailboxes`,
-- which would have cost an extra UPDATE per inserted message on the ingest path
-- this migration is already making more expensive.

CREATE TABLE mailbox_threads (
  mailbox_id    INTEGER NOT NULL REFERENCES mailboxes(id) ON DELETE CASCADE,
  -- COALESCE(messages.thread_id, -messages.id) — see the header.
  thread_key    INTEGER NOT NULL,
  -- Newest `message_mailboxes.date_received` for this thread IN THIS MAILBOX.
  last_date     INTEGER NOT NULL,
  -- The message that date belongs to: 03 §5's "a threaded row shows the LATEST
  -- message". Ties broken by the larger id, matching `order_by`'s tiebreak so
  -- the collapsed list cannot disagree with the flat one about which is newest.
  last_message  INTEGER NOT NULL,
  -- Members of this thread IN THIS MAILBOX — the count chevron.
  message_count INTEGER NOT NULL,
  PRIMARY KEY (mailbox_id, thread_key)
);

-- ⚠ The page's whole ORDER BY, so the collapsed list is an index scan and not a
-- sort. `DESC` on both to match `order_by`'s `date_received DESC, id DESC`.
CREATE INDEX idx_mbt_page ON mailbox_threads(mailbox_id, last_date DESC, last_message DESC);

-- ── backfill ────────────────────────────────────────────────────────────────
-- ⚠ A window function rather than a bare column beside MAX(): SQLite's
-- pick-the-max-row behaviour is documented for min/max but says nothing about
-- how a TIE is broken, and the tiebreak is exactly what keeps this table
-- agreeing with `order_by`.
INSERT INTO mailbox_threads (mailbox_id, thread_key, last_date, last_message, message_count)
SELECT mailbox_id, thread_key, last_date, last_message, message_count
  FROM (
    SELECT mm.mailbox_id                                     AS mailbox_id,
           COALESCE(m.thread_id, -m.id)                      AS thread_key,
           COALESCE(mm.date_received, 0)                     AS last_date,
           mm.message_id                                     AS last_message,
           COUNT(*)  OVER (PARTITION BY mm.mailbox_id, COALESCE(m.thread_id, -m.id)) AS message_count,
           ROW_NUMBER() OVER (PARTITION BY mm.mailbox_id, COALESCE(m.thread_id, -m.id)
                              ORDER BY COALESCE(mm.date_received, 0) DESC, mm.message_id DESC) AS rn
      FROM message_mailboxes mm
      JOIN messages m ON m.id = mm.message_id
  )
 WHERE rn = 1;

-- ── maintenance ─────────────────────────────────────────────────────────────
-- Four triggers, and each one names the case it owns. Between them they cover
-- every way a (mailbox, thread) membership can change:
--
--   1. a message JOINS a mailbox            -> mbt_join
--   2. a message LEAVES a mailbox directly  -> mbt_leave
--   3. a message is DELETED                 -> mbt_message_gone   (see header)
--   4. a message is RE-THREADED             -> mbt_rethread
--
-- ⚠ `date_received` on `message_mailboxes` is nullable, and every read of it
-- here goes through `COALESCE(..., 0)` — `last_date` is NOT NULL, and a NULL
-- arriving in it would make the ORDER BY put that thread in an arbitrary place
-- that still LOOKS sorted.

-- 1. JOIN. Upsert: create the thread's row, or fold this message into it.
-- ⚠ The SET expressions read the PRE-UPDATE row — verified against SQLite
-- 3.53.3 before relying on it — which is what lets `last_date` be compared and
-- reassigned in the same statement.
CREATE TRIGGER mbt_join AFTER INSERT ON message_mailboxes
BEGIN
  INSERT INTO mailbox_threads (mailbox_id, thread_key, last_date, last_message, message_count)
  SELECT NEW.mailbox_id,
         COALESCE(m.thread_id, -m.id),
         COALESCE(NEW.date_received, 0),
         NEW.message_id,
         1
    FROM messages m
   WHERE m.id = NEW.message_id
  ON CONFLICT(mailbox_id, thread_key) DO UPDATE SET
    message_count = message_count + 1,
    -- The newest message represents the thread; ties go to the larger id.
    last_message  = CASE
                      WHEN excluded.last_date > last_date
                        OR (excluded.last_date = last_date
                            AND excluded.last_message > last_message)
                      THEN excluded.last_message
                      ELSE last_message
                    END,
    last_date     = MAX(last_date, excluded.last_date);
END;

-- 2. LEAVE — a membership row removed on its own (a move, an unfile).
-- ⚠ The `messages` parent IS visible here; measured. The cascade case looks
-- identical but is NOT, and is handled by trigger 3.
CREATE TRIGGER mbt_leave AFTER DELETE ON message_mailboxes
BEGIN
  -- Last member: the thread no longer exists in this mailbox.
  DELETE FROM mailbox_threads
   WHERE mailbox_id = OLD.mailbox_id
     AND thread_key = (SELECT COALESCE(m.thread_id, -m.id) FROM messages m WHERE m.id = OLD.message_id)
     AND message_count <= 1;
  -- Otherwise decrement and recompute the representative from what is LEFT.
  -- ⚠ `message_id <> OLD.message_id` matters for trigger 3's path, where the
  -- membership rows still exist when the recompute runs. Harmless here.
  UPDATE mailbox_threads
     SET message_count = message_count - 1,
         last_date = COALESCE((
           SELECT MAX(COALESCE(mm.date_received, 0))
             FROM message_mailboxes mm JOIN messages x ON x.id = mm.message_id
            WHERE mm.mailbox_id = OLD.mailbox_id
              AND COALESCE(x.thread_id, -x.id) = mailbox_threads.thread_key
              AND mm.message_id <> OLD.message_id), 0),
         last_message = COALESCE((
           SELECT mm.message_id
             FROM message_mailboxes mm JOIN messages x ON x.id = mm.message_id
            WHERE mm.mailbox_id = OLD.mailbox_id
              AND COALESCE(x.thread_id, -x.id) = mailbox_threads.thread_key
              AND mm.message_id <> OLD.message_id
            ORDER BY COALESCE(mm.date_received, 0) DESC, mm.message_id DESC
            LIMIT 1), last_message)
   WHERE mailbox_id = OLD.mailbox_id
     AND thread_key = (SELECT COALESCE(m.thread_id, -m.id) FROM messages m WHERE m.id = OLD.message_id);
END;

-- 3. THE MESSAGE ITSELF IS GOING. Fires BEFORE the row disappears — measured to
-- run first, while `OLD.thread_id` and every membership row are still readable.
-- The cascade's `mbt_leave` firings that follow find a NULL key, match nothing,
-- and do nothing.
CREATE TRIGGER mbt_message_gone BEFORE DELETE ON messages
BEGIN
  DELETE FROM mailbox_threads
   WHERE thread_key = COALESCE(OLD.thread_id, -OLD.id)
     AND message_count <= 1
     AND mailbox_id IN (SELECT mailbox_id FROM message_mailboxes WHERE message_id = OLD.id);

  UPDATE mailbox_threads
     SET message_count = message_count - 1,
         last_date = COALESCE((
           SELECT MAX(COALESCE(mm.date_received, 0))
             FROM message_mailboxes mm JOIN messages x ON x.id = mm.message_id
            WHERE mm.mailbox_id = mailbox_threads.mailbox_id
              AND COALESCE(x.thread_id, -x.id) = mailbox_threads.thread_key
              AND mm.message_id <> OLD.id), 0),
         last_message = COALESCE((
           SELECT mm.message_id
             FROM message_mailboxes mm JOIN messages x ON x.id = mm.message_id
            WHERE mm.mailbox_id = mailbox_threads.mailbox_id
              AND COALESCE(x.thread_id, -x.id) = mailbox_threads.thread_key
              AND mm.message_id <> OLD.id
            ORDER BY COALESCE(mm.date_received, 0) DESC, mm.message_id DESC
            LIMIT 1), last_message)
   WHERE thread_key = COALESCE(OLD.thread_id, -OLD.id)
     AND mailbox_id IN (SELECT mailbox_id FROM message_mailboxes WHERE message_id = OLD.id);
END;

-- 4. RE-THREADED. `lm-ingest` assigns and reassigns `thread_id` as a
-- conversation is discovered, so a message moves from one thread to another —
-- in every mailbox it belongs to. Modelled as leave-then-join rather than as a
-- patch, because a patch would have to get both sides right and this cannot.
-- ⚠ Guarded on the value actually CHANGING: `lm-ingest` rewrites `thread_id`
-- during threading whether or not it differs, and an unguarded trigger would
-- decrement a count it then re-increments — correct on average and wrong at
-- every instant a reader looks.
CREATE TRIGGER mbt_rethread AFTER UPDATE OF thread_id ON messages
WHEN COALESCE(OLD.thread_id, -OLD.id) <> COALESCE(NEW.thread_id, -NEW.id)
BEGIN
  -- Leave the old thread, in every mailbox holding this message.
  DELETE FROM mailbox_threads
   WHERE thread_key = COALESCE(OLD.thread_id, -OLD.id)
     AND message_count <= 1
     AND mailbox_id IN (SELECT mailbox_id FROM message_mailboxes WHERE message_id = OLD.id);
  UPDATE mailbox_threads
     SET message_count = message_count - 1,
         last_date = COALESCE((
           SELECT MAX(COALESCE(mm.date_received, 0))
             FROM message_mailboxes mm JOIN messages x ON x.id = mm.message_id
            WHERE mm.mailbox_id = mailbox_threads.mailbox_id
              AND COALESCE(x.thread_id, -x.id) = mailbox_threads.thread_key
              AND mm.message_id <> OLD.id), 0),
         last_message = COALESCE((
           SELECT mm.message_id
             FROM message_mailboxes mm JOIN messages x ON x.id = mm.message_id
            WHERE mm.mailbox_id = mailbox_threads.mailbox_id
              AND COALESCE(x.thread_id, -x.id) = mailbox_threads.thread_key
              AND mm.message_id <> OLD.id
            ORDER BY COALESCE(mm.date_received, 0) DESC, mm.message_id DESC
            LIMIT 1), last_message)
   WHERE thread_key = COALESCE(OLD.thread_id, -OLD.id)
     AND mailbox_id IN (SELECT mailbox_id FROM message_mailboxes WHERE message_id = OLD.id);

  -- Join the new one, once per mailbox.
  INSERT INTO mailbox_threads (mailbox_id, thread_key, last_date, last_message, message_count)
  SELECT mm.mailbox_id,
         COALESCE(NEW.thread_id, -NEW.id),
         COALESCE(mm.date_received, 0),
         mm.message_id,
         1
    FROM message_mailboxes mm
   WHERE mm.message_id = NEW.id
  ON CONFLICT(mailbox_id, thread_key) DO UPDATE SET
    message_count = message_count + 1,
    last_message  = CASE
                      WHEN excluded.last_date > last_date
                        OR (excluded.last_date = last_date
                            AND excluded.last_message > last_message)
                      THEN excluded.last_message
                      ELSE last_message
                    END,
    last_date     = MAX(last_date, excluded.last_date);
END;
