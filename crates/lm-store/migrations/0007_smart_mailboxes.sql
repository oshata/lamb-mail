-- 0007 — 03 §9 point 5's smart mailboxes: a saved search, re-run on open.
--
-- Transcribed from 06 §3.7, with ONE deliberate departure recorded below.
--
-- ---------------------------------------------------------------------------
-- ⚠⚠ `predicate` HOLDS THE QUERY STRING, NOT A JSON AST — AND 06 §3.7 SAYS AST.
-- ---------------------------------------------------------------------------
--
-- §3.7's column comment reads *"JSON AST from the search grammar"*. That is a
-- SECOND representation of 04 §6.2's grammar, and this tree has spent two
-- sessions paying for second representations of one idea: 06 §3.2's flag
-- bitfield has five homes and is guarded only by perturbation rows, and the
-- decision on `date:` was explicitly to delegate calendar arithmetic to SQLite
-- rather than open a sixth.
--
-- An AST column means:
--   * a serde shape for `lm_search::Term` that must stay in step with the enum,
--     with nothing to catch a drift but a test somebody remembers to write;
--   * a migration every time the grammar gains a field — and it gained `date:`
--     yesterday and `to:`/`cc:` split the day before;
--   * two paths from a saved mailbox to SQL, where the typed path has one.
--
-- The string re-parses through `lm_search::parse`, which is the SAME function
-- the search field uses. 03 §9 point 5 says the smart mailbox is *"pre-filled
-- with the same predicate"* — literally the same text, so what is stored is
-- what the user saw.
--
-- ❗ THE COST, NAMED RATHER THAN HIDDEN: if the grammar's MEANING ever changes,
-- an old string re-parses under the new meaning. A stored AST would be pinned.
-- That is a real trade and it is taken deliberately, because the failure it
-- risks is visible (a saved search returns different mail, and the text is
-- right there to read) while the failure an AST risks is silent (a column
-- deserialises into a shape the compiler no longer emits, and the mailbox
-- quietly returns nothing).
-- ⚠ It is also RECOVERABLE: a string can be re-parsed into an AST later. An
-- AST written under a grammar that no longer exists cannot be re-derived into
-- the text a user typed.
-- ---------------------------------------------------------------------------

CREATE TABLE smart_mailboxes (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL,
  icon              TEXT,
  -- ⚠ 06 §3.7's self-reference, kept: §215 nests smart mailboxes in the
  -- sidebar. Nothing builds nesting yet and the column costs nothing to carry.
  parent_id         INTEGER REFERENCES smart_mailboxes(id),
  -- 04 §6.2 query text. See the departure above.
  predicate         TEXT NOT NULL,
  sort_order        INTEGER NOT NULL DEFAULT 0,
  show_count        INTEGER NOT NULL DEFAULT 1,
  created_at        INTEGER NOT NULL
);

-- ⚠ A name the user will look for in a list has to be findable, and two smart
-- mailboxes called "Unread from Alex" are indistinguishable in the sidebar.
-- ❗ NOT a UNIQUE constraint on `predicate`: saving the same search twice under
-- two names is a thing a person legitimately does, and refusing it would be
-- this schema deciding what a user meant.
CREATE UNIQUE INDEX idx_smart_name ON smart_mailboxes(name);

CREATE INDEX idx_smart_order ON smart_mailboxes(sort_order, id);
