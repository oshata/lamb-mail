-- 0003 — per-sender remote-content allowlist.
--
-- Transcribed from docs/10-security-privacy.md §4 and docs/03-ui-spec.md §276.
-- It lands WITH the reading pane — the code that reads it — for 06 §4's rule:
-- a table nothing queries is an empty table shipped early.
--
-- ⚠⚠ THERE IS NO GLOBAL "LOAD REMOTE CONTENT" ROW HERE, AND THAT IS THE WHOLE
-- DESIGN. 10 §4: allowlisting is per-sender address "because that is the
-- setting that silently undoes the whole control". A single boolean somewhere
-- in a settings table would satisfy every user request for one and would turn
-- FR-10.3 off for every message at once, permanently, from a menu. The schema
-- is the enforcement: there is nowhere to put that value.
--
-- ⚠ Keyed on the ADDRESS, never on the display name. 03 §272 and 10 §1 T1 make
-- the display name attacker-chosen; "Alex Rivera" is a string any sender can
-- put in a From header, and an allowlist keyed on it would be an allowlist
-- anyone can join. The UI says "Always load from Alex Rivera" and stores
-- alex@example.com, which is the gap this comment exists to keep visible.
--
-- ⚠ ADDITIVE ONLY — no table is rebuilt and nothing is dropped, so 06 §4's
-- backup rule for destructive migrations does not apply and the guard 0002
-- needed is not needed here. Stated so its absence is a conclusion rather than
-- an omission.
CREATE TABLE remote_content_allowlist (
  -- The sender address, lower-cased by the caller. ⚠ NOT a foreign key to
  -- anything: a sender need not have an account, a contact row, or any stored
  -- message left by the time this is consulted, and a FK would make revoking
  -- consent a side effect of deleting mail.
  address       TEXT PRIMARY KEY,
  -- What the UI showed at the moment of the decision, for the settings list to
  -- render. ⚠ Stored as evidence of what the user was looking at when they
  -- agreed, not as an identity — see the keying note above.
  display_name  TEXT,
  -- 09 §5's audit trail wants to know when consent was given, and a user
  -- reviewing this list a year later needs it more than the app does.
  granted_at    INTEGER NOT NULL,
  -- Which message was on screen. Nullable because consent can also be granted
  -- from the settings list, where no message is open. ⚠ Deliberately NOT a
  -- foreign key with ON DELETE CASCADE: deleting the message that prompted a
  -- decision must not delete the decision.
  granted_from  INTEGER
);
