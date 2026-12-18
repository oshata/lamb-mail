-- 0013 — FR-9.1 deterministic rules and 04 §10 local junk classifier state.
CREATE TABLE rules (
  id                INTEGER PRIMARY KEY,
  name              TEXT    NOT NULL,
  enabled           INTEGER NOT NULL DEFAULT 1,
  sort_order        INTEGER NOT NULL DEFAULT 0,
  match_mode        TEXT    NOT NULL DEFAULT 'all' CHECK (match_mode IN ('all', 'any')),
  conditions        TEXT    NOT NULL DEFAULT '[]',
  actions           TEXT    NOT NULL DEFAULT '[]'
);

CREATE TABLE junk_stats (
  id                INTEGER PRIMARY KEY CHECK (id = 1),
  spam_docs         INTEGER NOT NULL DEFAULT 0,
  ham_docs          INTEGER NOT NULL DEFAULT 0,
  corrections       INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO junk_stats (id, spam_docs, ham_docs, corrections) VALUES (1, 0, 0, 0);

CREATE TABLE junk_tokens (
  token             TEXT    PRIMARY KEY,
  spam_count        INTEGER NOT NULL DEFAULT 0,
  ham_count         INTEGER NOT NULL DEFAULT 0
);
