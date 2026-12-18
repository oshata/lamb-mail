-- 0001 — accounts, mailboxes, messages, threads, and full-text search.
--
-- Transcribed from docs/06-data-model.md §3.1–3.3. Calendar (§3.5), contacts
-- (§3.6), rules (§3.7), the outbound queue (§3.8) and MCP state (§3.9) are
-- deliberately NOT here: migrations are forward-only, so a later one adds them
-- when there is code that reads them. Shipping empty tables early costs a
-- migration test each and proves nothing.
--
-- `user_version` is set by the runner, not by this file, so the version and the
-- statements cannot disagree.

CREATE TABLE accounts (
  id                INTEGER PRIMARY KEY,
  uuid              TEXT NOT NULL UNIQUE,
  display_name      TEXT NOT NULL,
  email             TEXT NOT NULL,
  kind              TEXT NOT NULL,        -- 'imap' | 'jmap' | 'local'
  protocol_config   TEXT NOT NULL,        -- JSON: hosts, ports, TLS mode, capabilities
  -- FR-10.2/10.6: opaque handle resolved via lm-secrets, NEVER credential
  -- material. This is what makes a stolen store.db yield mail but not access.
  secret_handle     TEXT NOT NULL,
  sync_policy       TEXT NOT NULL,        -- JSON: window, interval, watched mailboxes
  enabled           INTEGER NOT NULL DEFAULT 1,
  state             TEXT NOT NULL,        -- JSON: last error, backoff, circuit state
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL
);

CREATE TABLE identities (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  display_name      TEXT NOT NULL,
  email             TEXT NOT NULL,
  reply_to          TEXT,
  signature_html    TEXT,
  signature_text    TEXT,
  is_default        INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE mailboxes (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  parent_id         INTEGER REFERENCES mailboxes(id) ON DELETE CASCADE,
  name              TEXT NOT NULL,        -- leaf name, decoded UTF-8
  path              TEXT NOT NULL,        -- full server path, wire form
  delimiter         TEXT,
  role              TEXT,                 -- 'inbox'|'sent'|'drafts'|'trash'|'junk'|'archive'|'all'|NULL
  role_source       TEXT,                 -- 'special-use'|'gmail'|'heuristic'|'user'
  uid_validity      INTEGER,
  uid_next          INTEGER,
  highest_modseq    INTEGER,
  sync_token        TEXT,                 -- JMAP state / CalDAV sync-token equivalent
  total_count       INTEGER NOT NULL DEFAULT 0,
  unread_count      INTEGER NOT NULL DEFAULT 0,
  subscribed        INTEGER NOT NULL DEFAULT 1,
  sort_order        INTEGER NOT NULL DEFAULT 0,
  UNIQUE(account_id, path)
);

CREATE TABLE threads (
  id                INTEGER PRIMARY KEY,
  root_message_id   INTEGER,
  base_subject      TEXT,
  remote_thread_id  TEXT,                 -- X-GM-THRID / JMAP threadId, when authoritative
  message_count     INTEGER NOT NULL DEFAULT 0,
  unread_count      INTEGER NOT NULL DEFAULT 0,
  has_flagged       INTEGER NOT NULL DEFAULT 0,
  participants      TEXT,                 -- JSON array, deduped, for the list UI
  last_date         INTEGER NOT NULL
);

CREATE TABLE messages (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  thread_id         INTEGER REFERENCES threads(id),
  message_id_hdr    TEXT,                 -- RFC 5322 Message-ID, unwrapped
  in_reply_to       TEXT,
  references_hdr    TEXT,                 -- space-joined
  subject           TEXT,
  base_subject      TEXT,                 -- RFC 5256 normalised, for threading + grouping
  sender_name       TEXT,
  sender_addr       TEXT,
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
CREATE TABLE message_mailboxes (
  message_id        INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  mailbox_id        INTEGER NOT NULL REFERENCES mailboxes(id) ON DELETE CASCADE,
  PRIMARY KEY (message_id, mailbox_id)
);

CREATE TABLE message_remote_ids (
  message_id        INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  mailbox_id        INTEGER NOT NULL REFERENCES mailboxes(id) ON DELETE CASCADE,
  uid               INTEGER,              -- IMAP UID
  remote_id         TEXT,                 -- JMAP id / OBJECTID EMAILID
  PRIMARY KEY (message_id, mailbox_id)
);

CREATE TABLE message_parts (
  id                INTEGER PRIMARY KEY,
  message_id        INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  part_path         TEXT NOT NULL,        -- RFC 3501 section path, e.g. '2', '2.1'
  mime_type         TEXT NOT NULL,
  charset           TEXT,
  encoding          TEXT,
  filename          TEXT,
  content_id        TEXT,
  disposition       TEXT,                 -- 'inline'|'attachment'
  size_bytes        INTEGER NOT NULL,
  blob_hash         TEXT,                 -- NULL until downloaded
  extracted_text    TEXT,                 -- for attachment FTS, lazily populated
  UNIQUE(message_id, part_path)
);

CREATE INDEX idx_msg_mailbox_date   ON message_mailboxes(mailbox_id);
CREATE INDEX idx_msg_date_recv      ON messages(date_received DESC);
CREATE INDEX idx_msg_thread         ON messages(thread_id, date_received);
CREATE INDEX idx_msg_msgid          ON messages(message_id_hdr);
CREATE INDEX idx_msg_sender         ON messages(sender_addr);
-- The partial indices are the point: "unread across all accounts, newest
-- first" is the most common query in the app and must not scan.
CREATE INDEX idx_msg_unread         ON messages(account_id, date_received DESC)
                                     WHERE (flags & 1) = 0;
CREATE INDEX idx_msg_flagged        ON messages(date_received DESC) WHERE flag_colours != 0;
CREATE INDEX idx_thread_last        ON threads(last_date DESC);
CREATE INDEX idx_parts_blob         ON message_parts(blob_hash) WHERE blob_hash IS NOT NULL;

-- §3.3. External content: we control insert timing, so FTS rows are written
-- inside the same transaction as the message insert rather than by a trigger.
CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, sender, recipients, body, attachment_text,
  content='',
  tokenize="unicode61 remove_diacritics 2",
  prefix='2 3 4'
);

CREATE TABLE fts_map (
  rowid             INTEGER PRIMARY KEY,
  message_id        INTEGER NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE
);
