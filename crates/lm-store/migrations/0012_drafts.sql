-- 0012 — FR-3.5 local draft auto-save store.
CREATE TABLE drafts (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  to_addrs          TEXT    NOT NULL DEFAULT '[]',
  cc_addrs          TEXT    NOT NULL DEFAULT '[]',
  bcc_addrs         TEXT    NOT NULL DEFAULT '[]',
  subject           TEXT    NOT NULL DEFAULT '',
  body_plain        TEXT    NOT NULL DEFAULT '',
  body_html         TEXT,
  rich_text         INTEGER NOT NULL DEFAULT 1,
  in_reply_to       TEXT,
  references_hdr    TEXT    NOT NULL DEFAULT '[]',
  remote_synced_at  INTEGER,
  updated_at        INTEGER NOT NULL
);

CREATE INDEX idx_drafts_account_updated
  ON drafts(account_id, updated_at DESC);
