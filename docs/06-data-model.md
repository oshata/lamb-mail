# 06 — Data Model

One SQLite database per user profile, plus a content-addressed blob store for bodies and attachments. Owned by `lm-store`; nothing else opens the file.

**Verified on the support matrix, 2026-08-12.** The store is opened by the shipped AppImage on all nine images, and its health is a **required** condition of the self-test verdict — the same standing as the no-`chdir` assertion, and for the same reason. Bundled SQLite fails quietly: WAL is refused on some filesystems and SQLite continues in rollback-journal mode without complaint, and FTS5 is a compile-time option a build can simply lack. Both leave an application that starts normally and misbehaves later. The verdict now carries `store: { ok, path, schema_version, journal_mode, fts5, detail }`, and all nine report `v1 / wal / fts5:true`. The gate itself is perturbation-tested: a store that cannot be created turns the verdict red, so the green result is evidence rather than an absence of evidence.

## 1. Storage layout

```
$XDG_DATA_HOME/lm-mail/
├── store.db                  # SQLite, WAL mode
├── store.db-wal
├── store.db-shm
├── blobs/
│   ├── ab/cd/abcdef0123…     # content-addressed (BLAKE3), 2-level fanout
│   └── …
├── models/                   # downloaded GGUF / ONNX weights (never bundled)
├── attachments-tmp/          # scratch for open/save, cleared on start
└── logs/
    └── lm-mail.log           # rotated, 10 MB × 5
```

**Blobs are content-addressed** by BLAKE3 of the decoded bytes. The same attachment forwarded through twenty messages is stored once. Reference counting is by row count in `message_parts` **unioned with `messages.raw_blob`**; a background sweep removes unreferenced blobs older than 24 hours (the delay avoids racing an in-flight insert).

⚠️ **That union is a CORRECTION to this section, made 2026-08-19 when `lm-blob` was written against it.** This paragraph said "by row count in `message_parts`" alone, and §3.2 puts `raw_blob` — the BLAKE3 of the full RFC822 source — on `messages`, a different table that `message_parts` will never contain a row for. A sweep implemented exactly as this sentence was worded finds **zero references to every retained raw source** and unlinks all of them 24 hours after they are written: no error, no log line, and a reading pane that works for a day and then does not. The one-column reading was never safe; it was merely unexercised, because nothing wrote a blob until now. `lm_blob::referenced` unions both columns, and `a_raw_blob_referenced_only_from_messages_survives_the_sweep` is the test that goes red if someone restores the wording.

⚠️⚠️ **Content addressing walks through the 24-hour delay unless every store touches mtime.** The natural dedup — *the file is already there, return its hash* — leaves the blob carrying the mtime of the **first** write. So: an attachment stored last week, its message since deleted, the blob now unreferenced and eight days old; the same attachment arrives again; the store returns early; the insert that will reference it has not committed; the sweep runs, sees an unreferenced blob eight days old, and deletes it. That is precisely the in-flight-insert race the delay exists to close, reopened by the optimisation. `lm_blob::Blobs::put` touches mtime on **every** call including a dedup hit, and the redundant-looking syscall is load-bearing.

**The LRU cap in §5 is a second, independent policy over the same directory** and is not implemented. The sweep answers *"is this referenced?"*; the cap answers *"is the cache too big?"*, which needs an access record nothing keeps yet. Named here so the sweep's existence is not read as the cap being covered.

**Config** lives separately in `$XDG_CONFIG_HOME/lm-mail/config.toml` so that deleting the store to force a resync does not lose settings.

## 2. Pragmas

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;         -- WAL + NORMAL is crash-safe for our durability model
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -64000;          -- 64 MB
PRAGMA mmap_size = 268435456;        -- 256 MB
PRAGMA temp_store = MEMORY;
PRAGMA auto_vacuum = INCREMENTAL;
PRAGMA wal_autocheckpoint = 4000;    -- ~16 MB
```

`synchronous = NORMAL` under WAL can lose the last transaction on power loss but not on process crash. NFR-6 requires no loss on `SIGKILL`, which this satisfies. The outbound queue additionally uses `synchronous = FULL` for its transactions via a per-transaction pragma, because losing a queued send on power loss is unacceptable in a way that losing a flag toggle is not.

## 3. Schema

### 3.1 Accounts and mailboxes

```sql
CREATE TABLE accounts (
  id                INTEGER PRIMARY KEY,
  uuid              TEXT NOT NULL UNIQUE,
  display_name      TEXT NOT NULL,
  email             TEXT NOT NULL,
  kind              TEXT NOT NULL,        -- 'imap' | 'jmap' | 'local'
  protocol_config   TEXT NOT NULL,        -- JSON: hosts, ports, TLS mode, capabilities
  secret_handle     TEXT NOT NULL,        -- opaque; resolved via lm-secrets. NEVER a credential.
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
```

`secret_handle` is the linchpin of FR-10.2/10.6: the database contains no credential material, so a stolen `store.db` yields mail but not access.

### 3.2 Messages

```sql
CREATE TABLE messages (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  thread_id         INTEGER REFERENCES threads(id),
  message_id_hdr    TEXT,                 -- RFC 5322 Message-ID, unwrapped
  in_reply_to       TEXT,
  references_hdr    TEXT,                 -- space-joined
  subject           TEXT,
  base_subject      TEXT,                 -- RFC 5256 normalised, for threading + grouping
  sender_name       TEXT,                 -- faithful to the header; NULL when absent
  sender_addr       TEXT,
  sender_display    TEXT NOT NULL,        -- sender_name, or sender_addr when NULL — what the UI shows
  -- TWO key slots, not one. collation_state.active_key names the live one; a
  -- recompute fills the other and publishes it with a single-row update, so the
  -- list is never ordered by a half-rewritten column. See "Ordering" below.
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

```

⚠️⚠️ **`part_path` IS AN RFC 3501 SECTION PATH, AND FOR SIX MONTHS IT WAS NOT.**
Corrected 2026-08-19. The column has always been *documented* as an IMAP part
number, and it was written from `lm_mime::Part::path`, which rooted every MIME
tree at `1` and numbered beneath it. So for a **multipart** message the store
said `1.2` where the server says `2` — measured on the committed Dovecot
recording, where `invoice.pdf` is section `2` on the wire and was stored as
`1.2`. The two agreed only when the top level was **not** multipart, which is
every case the tests then covered, and most real mail is multipart.

Nothing broke, because nothing read the column back: there is no transport yet.
The day one arrives it fetches by this path, and `lm-imap`'s own note says what
a wrong section does — it returns **a real part of the same message**, so the
user sees the wrong body and nothing errors.

The rule, which both crates now implement:

| Message shape | Sections |
| --- | --- |
| single part | the whole message is part `1` |
| multipart top level | the root is a **container with no section**; children are `1`, `2`, … |
| nested multipart | keeps the path it was reached by; its children are `2.1`, `2.2`, … |

⚠️ **Stores written before the fix cannot be repaired by a migration.** The
correct value depends on each message's MIME structure, so it needs the raw
source re-parsed — which a SQL migration cannot reach. Since nothing reads the
column yet and every store in existence is either empty or seeded from a
recording, **re-syncing (or deleting and re-seeding) is the remedy**, and it
costs nothing. This is recorded rather than migrated deliberately: a migration
that *looked* like it fixed the values while getting them wrong would be worse
than none.

✅ The two crates are now checked against each other rather than each against
its own idea: `lm-sync`'s
`the_stored_part_paths_are_the_sections_the_server_would_fetch` takes the same
recorded messages through `lm-imap`'s `BODYSTRUCTURE` parser **and** `lm-mime`'s
byte parser and requires the names to match, per message.

```sql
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
```

**Indices:**
```sql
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
CREATE INDEX idx_msg_unread         ON messages(account_id, date_received DESC)
                                     WHERE (flags & 1) = 0;      -- covering index for unread views
CREATE INDEX idx_msg_flagged        ON messages(date_received DESC) WHERE flag_colours != 0;
CREATE INDEX idx_thread_last        ON threads(last_date DESC);
CREATE INDEX idx_parts_blob         ON message_parts(blob_hash) WHERE blob_hash IS NOT NULL;
```

The partial indices matter: "unread across all accounts, newest first" is the single most common query in the app and must not scan.

#### Ordering, and the `collation_state` stamp

[03 §5](03-ui-spec.md#5-message-list) virtualises the list to ~30 DOM rows over a 200k-row mailbox, so **ordering happens in the query** — a JS comparator cannot order a paged result. Sorting by sender therefore needs a byte-comparable key in SQL that produces **the same order `Intl.Collator` produces in the webview**, and that equivalence is measured rather than assumed ([sender-sort-key-2026-08-13.md](spike/sender-sort-key-2026-08-13.md)).

```sql
CREATE TABLE collation_state (      -- one row; the keys are only valid under these
  id                INTEGER PRIMARY KEY CHECK (id = 1),
  locale            TEXT NOT NULL,    -- the tag the UI resolved, never one Rust derived
  icu_version       TEXT NOT NULL,    -- sort keys are NOT stable across ICU/CLDR versions
  active_key        TEXT NOT NULL     -- which slot the list orders by: 'a' or 'b'
                      CHECK (active_key IN ('a','b')),
  updated_at        INTEGER NOT NULL
);
```

**`active_key` is the publish mechanism, and updating that one row IS the
recompute becoming visible** — measured at **0.8 ms** over both tables. Every query that orders
by sender reads it and orders by the named slot, so the query layer holds two
prepared statements per shape rather than one. ⚠ That is the part most likely to
be got wrong in exactly one code path, and it wants a single accessor rather than
the check being written out at each call site.

Four rules, each with a measurement behind it:

1. **The key is built from `sender_display`**, which is what the UI renders. `sender_name` stays nullable and faithful to the header because [03 §272](03-ui-spec.md) makes *"was there a display name at all?"* a security fact — the address is omitted when it merely repeats the name, and collapsing the two at ingest destroys that distinction on a field the threat model treats as attacker-controlled.
2. **The locale is whatever the UI resolved**, written here. ICU's `uloc_getDefault` reads the POSIX environment while WebKitGTK feeds JSC from GLib's language list, so a Rust side that resolved its own would generate keys in an order the webview does not use — silently, and only where it matters ([Finding 15](spike/README.md#finding-15--the-icu-data-was-never-missing-and-the-fold-was-the-wrong-answer)).
3. **Invalidation keys on (locale, ICU version), not locale alone.** ICU sort keys are not stable across CLDR versions, and the ICU in question is the one bundled with WebKit — so a WebKit bundle upgrade invalidates every key, and nothing about the stored bytes announces it.
4. **A recompute fills the INACTIVE key slot in chunks, then flips `active_key`.** Chunking the *live* column is not a cheaper version of the same thing — it commits a table in which some rows carry old-locale keys and some carry new ones, and a reader between chunks gets an order that is **neither**, which does not look broken. But chunking is only incoherent when the thing being chunked is the thing being **read**, and the inactive slot is read by nobody. Measured over **both** tables — 436,696 rows rewritten: **215 ms** worst exclusive window and a **0.8 ms** publish, readers coherent throughout, against **1311 ms** for a single transaction ([recompute-schedule-2026-08-13.md](spike/recompute-schedule-2026-08-13.md)). An interrupted recompute costs nothing — the half-filled slot is read by nobody and can be resumed or abandoned.

   ⚠️ **It takes ~3× longer to FINISH** — 4.7 s against 1.6 s. The design promises *"never blocks writes for long"*, not *"completes quickly"*, and those are different promises. The new ordering is live nearly five seconds after a locale change.

   ⚠️ **The slots ping-pong; nothing is ever dropped.** No `ALTER TABLE DROP COLUMN` rewrite, and no `DROP TABLE`. A shadow *table* swapped by `DROP` + `RENAME` was measured and is **unavailable here**: `messages` is the target of `ON DELETE CASCADE` from four tables, and with `foreign_keys = ON` — which `lm-store` sets *and verifies* — `DROP TABLE` performs an implicit delete that fires them. Demonstrated, not assumed.

⚠️ Key generation belongs to **ingest, not `lm-store`** — the store takes precomputed bytes, so `#![forbid(unsafe_code)]` stays meaningful at its boundary and its tests run without ICU. The cost is that the store cannot enforce `sender_sort_key == ICU(sender_display)`; ingest holds that invariant, in both tables. **`lm_ingest::verify` is what was promised in exchange** (2026-08-18): it checks that invariant, the denormalisation agreeing with its parent, and the live slot being populated — and it runs in the packaged self-test, so the nine-image matrix checks all three against the real bundled SQLite and the real bundled ICU.

✅ **The residual under rule 2 is answered — 2026-08-18: ingest with no stamp writes NULL into both slots.** NULL means *"no key under any collation"*; a Rust-derived key would mean *"a key under a collation the UI does not use"*, which is indistinguishable from a correct one and wrong. NULL rows sort together, the date ordering is unaffected, and invariants 1 and 3 are vacuous until a stamp exists. ⚠ The **first** fill is therefore not a recompute: nothing could have been ordering by sender because no stamp named a slot, so it fills the **active** slot directly and writes the stamp *afterwards* — one pass, not two, and no reader ever sees a list ordered by a column that is still filling.

### 3.3 Full-text search

```sql
CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, sender, to_addrs, cc_addrs, body, attachment_text,
  content='', -- external content managed manually; we control insert timing
  contentless_delete=1,           -- 0005: retention has to remove indexed text
  tokenize="unicode61 remove_diacritics 2",
  prefix='2 3 4'
);

CREATE TABLE fts_map (            -- fts rowid ↔ message id
  rowid             INTEGER PRIMARY KEY,
  message_id        INTEGER NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE
);
```

✏️ **`recipients` became `to_addrs` and `cc_addrs` — migration 0006, 2026-08-21.** This section said `recipients` until the search layer existed to expose what that cost. One column meant `to:` and `cc:` could not be distinguished, so `cc:alex` returned mail Alex was only *addressed* on; 04 §6.2 lists them as two fields and the index made them one.

⚠️ **And the column held JSON, which is worse than it sounds.** §3.2 stores `to_addrs` as a JSON array of `{name, addr}`, and the FTS row was given that string literally. `unicode61` drops the punctuation and keeps the words, so **every message with any recipient matched `to:name` and `to:addr`**, and every message whose recipient had no display name matched `to:null`. Measured against a two-row index, not reasoned. ❗ The last one is not merely noise: 03 §272 makes *"was there a display name at all?"* a security fact about a message, and this published it as a common surname. Both columns now hold the display form and the address, the shape `sender` has always had.

⚠️ **Two columns, and therefore SIX BM25 weights.** `bm25()` takes weights positionally, so §6.1's five would have scored `body` with the To weight and left attachment text with none. To and Cc get the **same** weight — splitting the column changes what the fields *match*, not how results *rank*, and scoring a Cc lower is an idea the spec has not taken.

FTS rows are written inside the same transaction as the message insert. Attachment text arrives later on a low-priority queue and issues an FTS update; a message is searchable by header and body immediately, by attachment content eventually.

⚠️ **`remove_diacritics 2` folds combining marks, not letters — measured 2026-08-12.** `ü→u` and `ë→e` work, so *Müller* is found by typing *Muller*. But **ß is a letter, not an accented s**: *Grüße* folds to `gruße`, and a user typing the entirely natural *Grusse* finds nothing. The same holds for `ø`, `æ`, `ł`, and Turkish dotless `ı`. Asserted in `lm-store`'s tests — including a deliberate assertion that `grusse` does **not** match — so the gap cannot regress silently or be mistaken for working.

The tempting fix is SQLite's ICU tokenizer, and it is still the wrong one — but **not for the reason this paragraph gave until 2026-08-12.** It claimed [Finding 12](spike/README.md) had measured ICU locale data *absent* on one of the nine images. That was never true: `libicudata.so.70` is bundled, carries all 170 CLDR tailorings, and is identical on every image ([Finding 15](spike/README.md#finding-15--the-icu-data-was-never-missing-and-the-fold-was-the-wrong-answer)). The divergence was the session locale, and the UI's collation now follows it deliberately.

The reasons that survive are better ones, and they are about **matching rather than ordering**:

- **A search index must not be locale-bound.** Collation is a user preference and may change; an index is a durable artefact. Tokenising with the session's locale means a mailbox indexed under `tr_TR` (where `I` lowercases to `ı`) stops matching the same query after the user switches to `en_US`, with no migration to hang the invalidation off. The store file is also portable between machines, which would make the index's meaning depend on where it was written.
- **Matching wants coarser equivalence than sorting.** A user typing *Grusse* should find *Grüße* regardless of which alphabet they sort by. That is deliberately not the collation question, and answering both with one mechanism gets one of them wrong.
- **It is a link-time cost we do not otherwise pay.** `rusqlite` is vendored with `features = ["bundled"]`, so SQLite is compiled in and identical everywhere; `SQLITE_ENABLE_ICU` would link ICU4C into the Rust binary, which today links none.

So the fix remains a folding pass we own, applied identically at index and query time, belonging with the search work in [03 §9](03-ui-spec.md#9-search) rather than bolted onto the schema. Same conclusion, load-bearing reasons.

### 3.4 Embeddings

```sql
-- via sqlite-vec
CREATE VIRTUAL TABLE message_vectors USING vec0(
  message_id        INTEGER PRIMARY KEY,
  chunk_index       INTEGER,
  embedding         FLOAT[384]
);

CREATE TABLE embedding_state (
  message_id        INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  model_id          TEXT NOT NULL,        -- so a model change can trigger re-embedding
  computed_at       INTEGER NOT NULL
);
```

Embeddings are opt-in (they require a model download) and computed on a background queue at low priority. `model_id` lets a model upgrade invalidate and re-embed incrementally rather than all at once.

### 3.5 Calendar

```sql
CREATE TABLE calendars (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER REFERENCES accounts(id) ON DELETE CASCADE,  -- NULL for local
  uuid              TEXT NOT NULL UNIQUE,
  name              TEXT NOT NULL,
  colour            TEXT NOT NULL,
  url               TEXT,                 -- CalDAV collection or ICS URL
  kind              TEXT NOT NULL,        -- 'caldav'|'local'|'subscription'|'birthdays'
  read_only         INTEGER NOT NULL DEFAULT 0,
  visible           INTEGER NOT NULL DEFAULT 1,
  sync_token        TEXT,
  ctag              TEXT,
  default_alarm     TEXT,                 -- JSON
  refresh_interval  INTEGER,              -- seconds, subscriptions only
  supports_scheduling INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE events (
  id                INTEGER PRIMARY KEY,
  calendar_id       INTEGER NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
  uid               TEXT NOT NULL,        -- iCalendar UID
  recurrence_id     TEXT,                 -- set for override instances
  href              TEXT,                 -- CalDAV resource path
  etag              TEXT,
  sequence          INTEGER NOT NULL DEFAULT 0,
  summary           TEXT,
  description       TEXT,
  location          TEXT,
  url               TEXT,
  status            TEXT,                 -- TENTATIVE|CONFIRMED|CANCELLED
  transparency      TEXT,                 -- OPAQUE|TRANSPARENT
  classification    TEXT,                 -- PUBLIC|PRIVATE|CONFIDENTIAL
  dtstart_utc       INTEGER NOT NULL,
  dtend_utc         INTEGER,
  dtstart_tzid      TEXT,
  dtend_tzid        TEXT,
  is_all_day        INTEGER NOT NULL DEFAULT 0,
  is_floating       INTEGER NOT NULL DEFAULT 0,
  rrule             TEXT,
  rdate             TEXT,                 -- JSON array
  exdate            TEXT,                 -- JSON array
  organizer         TEXT,                 -- JSON {name, addr, sent_by}
  travel_time_secs  INTEGER,
  raw_ical          TEXT NOT NULL,        -- full component, for lossless round-trip
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL,
  UNIQUE(calendar_id, uid, recurrence_id)
);

CREATE TABLE event_attendees (
  event_id          INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
  addr              TEXT NOT NULL,
  name              TEXT,
  role              TEXT,                 -- REQ-PARTICIPANT|OPT-PARTICIPANT|CHAIR
  partstat          TEXT,                 -- NEEDS-ACTION|ACCEPTED|DECLINED|TENTATIVE
  rsvp              INTEGER NOT NULL DEFAULT 0,
  cutype            TEXT,                 -- INDIVIDUAL|ROOM|RESOURCE|GROUP
  PRIMARY KEY (event_id, addr)
);

CREATE TABLE event_alarms (
  id                INTEGER PRIMARY KEY,
  event_id          INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
  action            TEXT NOT NULL,        -- DISPLAY|AUDIO|EMAIL
  trigger_offset    INTEGER,              -- seconds relative to start (negative = before)
  trigger_absolute  INTEGER,
  description       TEXT
);

-- Expansion cache, not a source of truth. Invalidated on event edit / tzdata update.
CREATE TABLE occurrences (
  event_id          INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
  start_utc         INTEGER NOT NULL,
  end_utc           INTEGER NOT NULL,
  is_override       INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (event_id, start_utc)
);
CREATE INDEX idx_occ_range ON occurrences(start_utc, end_utc);
```

### 3.6 Contacts

```sql
CREATE TABLE address_books (
  id                INTEGER PRIMARY KEY,
  account_id        INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  name              TEXT NOT NULL,
  url               TEXT,
  sync_token        TEXT,
  read_only         INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE contacts (
  id                INTEGER PRIMARY KEY,
  address_book_id   INTEGER NOT NULL REFERENCES address_books(id) ON DELETE CASCADE,
  uid               TEXT NOT NULL,
  href              TEXT,
  etag              TEXT,
  display_name      TEXT,
  given_name        TEXT,
  family_name       TEXT,
  organization      TEXT,
  title             TEXT,
  birthday          TEXT,                 -- ISO date or --MM-DD
  photo_blob        TEXT,                 -- BLAKE3
  is_vip            INTEGER NOT NULL DEFAULT 0,
  raw_vcard         TEXT NOT NULL,
  UNIQUE(address_book_id, uid)
);

CREATE TABLE contact_addresses (
  contact_id        INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
  kind              TEXT NOT NULL,        -- 'email'|'tel'|'adr'|'url'
  value             TEXT NOT NULL,
  label             TEXT,
  is_preferred      INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_contact_addr ON contact_addresses(value) WHERE kind = 'email';

CREATE TABLE previous_recipients (
  addr              TEXT PRIMARY KEY,
  name              TEXT,
  send_count        INTEGER NOT NULL DEFAULT 1,
  last_used         INTEGER NOT NULL
);
```

### 3.7 Rules, smart mailboxes, automation

```sql
CREATE TABLE rules (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL,
  enabled           INTEGER NOT NULL DEFAULT 1,
  sort_order        INTEGER NOT NULL,
  match_mode        TEXT NOT NULL,        -- 'all'|'any'
  conditions        TEXT NOT NULL,        -- JSON
  actions           TEXT NOT NULL         -- JSON
);

CREATE TABLE smart_mailboxes (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL,
  icon              TEXT,
  parent_id         INTEGER REFERENCES smart_mailboxes(id),
  predicate         TEXT NOT NULL,        -- JSON AST from the search grammar
  sort_order        INTEGER NOT NULL DEFAULT 0,
  show_count        INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE automations (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL,
  enabled           INTEGER NOT NULL DEFAULT 0,     -- opt-in
  trigger           TEXT NOT NULL,        -- JSON: {kind: 'mail'|'schedule'|'manual', predicate|cron}
  objective         TEXT NOT NULL,        -- natural-language goal
  allowed_tools     TEXT NOT NULL,        -- JSON array of tool names
  max_steps         INTEGER NOT NULL DEFAULT 8,
  provider_profile  TEXT,                 -- which LLM profile to use
  approval_mode     TEXT NOT NULL,        -- 'auto'|'confirm'|'dry-run'
  created_at        INTEGER NOT NULL
);

CREATE TABLE automation_runs (
  id                INTEGER PRIMARY KEY,
  automation_id     INTEGER REFERENCES automations(id) ON DELETE SET NULL,
  trigger_detail    TEXT NOT NULL,        -- JSON: what fired it
  started_at        INTEGER NOT NULL,
  finished_at       INTEGER,
  state             TEXT NOT NULL,        -- 'running'|'succeeded'|'failed'|'denied'|'cancelled'
  steps             INTEGER NOT NULL DEFAULT 0,
  input_tokens      INTEGER NOT NULL DEFAULT 0,
  output_tokens     INTEGER NOT NULL DEFAULT 0,
  cost_micros       INTEGER NOT NULL DEFAULT 0,
  error             TEXT
);

CREATE TABLE audit_log (
  id                INTEGER PRIMARY KEY,
  ts                INTEGER NOT NULL,
  run_id            INTEGER REFERENCES automation_runs(id) ON DELETE SET NULL,
  actor             TEXT NOT NULL,        -- 'user'|'rule:<id>'|'automation:<id>'|'mcp:<server>'
  tool              TEXT NOT NULL,
  arguments         TEXT NOT NULL,        -- JSON, redacted per policy
  approval          TEXT NOT NULL,        -- 'auto'|'approved'|'denied'|'not-required'
  outcome           TEXT NOT NULL,        -- 'ok'|'error'
  detail            TEXT,
  undo_token        TEXT,                 -- opaque handle for reversal, NULL if irreversible
  model             TEXT
);
CREATE INDEX idx_audit_ts ON audit_log(ts DESC);
```

The audit log is append-only at the application layer (no `UPDATE` or `DELETE` statements exist for it outside the retention sweep) and is required by FR-9.5.

### 3.8 Outbound queue

```sql
CREATE TABLE operations (
  seq               INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  mailbox_id        INTEGER REFERENCES mailboxes(id) ON DELETE CASCADE,
  kind              TEXT NOT NULL,
  payload           BLOB NOT NULL,
  idempotency_key   TEXT NOT NULL UNIQUE,
  state             TEXT NOT NULL,        -- 'pending'|'in_flight'|'done'|'failed'
  attempts          INTEGER NOT NULL DEFAULT 0,
  next_attempt_at   INTEGER,
  last_error        TEXT,
  created_at        INTEGER NOT NULL
);
CREATE INDEX idx_ops_dispatch ON operations(account_id, mailbox_id, seq)
  WHERE state IN ('pending','in_flight');

CREATE TABLE outbox (
  id                INTEGER PRIMARY KEY,
  identity_id       INTEGER NOT NULL REFERENCES identities(id),
  raw_blob          TEXT NOT NULL,        -- BLAKE3 of the composed RFC822
  recipients        TEXT NOT NULL,        -- JSON envelope recipients
  send_after        INTEGER NOT NULL,     -- undo window / send-later
  state             TEXT NOT NULL,        -- 'held'|'queued'|'sending'|'sent'|'failed'
  attempts          INTEGER NOT NULL DEFAULT 0,
  last_error        TEXT,
  created_at        INTEGER NOT NULL
);
```

### 3.9 MCP and providers

```sql
CREATE TABLE mcp_servers (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL UNIQUE,
  transport         TEXT NOT NULL,        -- 'stdio'|'http'
  config            TEXT NOT NULL,        -- JSON: command+args+env, or url
  secret_handle     TEXT,                 -- OAuth tokens, resolved via lm-secrets
  enabled           INTEGER NOT NULL DEFAULT 0,
  protocol_version  TEXT,                 -- negotiated
  capabilities      TEXT,                 -- JSON, as reported
  state             TEXT NOT NULL,        -- 'stopped'|'starting'|'ready'|'error'|'quarantined'
  last_error        TEXT
);

CREATE TABLE mcp_tool_permissions (
  server_name       TEXT NOT NULL,
  tool_name         TEXT NOT NULL,
  mode              TEXT NOT NULL,        -- 'auto'|'confirm'|'never'
  set_by            TEXT NOT NULL,        -- 'default'|'user'|'policy'
  updated_at        INTEGER NOT NULL,
  PRIMARY KEY (server_name, tool_name)
);

CREATE TABLE provider_profiles (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL UNIQUE,
  kind              TEXT NOT NULL,        -- 'anthropic'|'openai-compatible'|'local'
  config            TEXT NOT NULL,        -- JSON: model id, base url, params
  secret_handle     TEXT,
  is_default        INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE llm_usage (
  id                INTEGER PRIMARY KEY,
  ts                INTEGER NOT NULL,
  profile_id        INTEGER REFERENCES provider_profiles(id) ON DELETE SET NULL,
  feature           TEXT NOT NULL,        -- 'summarise'|'draft'|'triage'|…
  model             TEXT NOT NULL,
  input_tokens      INTEGER NOT NULL,
  output_tokens     INTEGER NOT NULL,
  cached_tokens     INTEGER NOT NULL DEFAULT 0,
  cost_micros       INTEGER NOT NULL DEFAULT 0,
  latency_ms        INTEGER,
  outcome           TEXT NOT NULL         -- 'ok'|'cancelled'|'error'|'refused'
);
CREATE INDEX idx_usage_ts ON llm_usage(ts DESC);
```

## 4. Migrations

- Versioned, forward-only, in `lm-store/migrations/NNNN_name.sql`, applied in a transaction with `user_version` bumped **inside that same transaction**. Bumping it afterwards leaves a window where the statements have been applied and the version has not, and the next run replays them — which for `CREATE TABLE` is a hard failure on a database that is actually fine.
- **Implemented 2026-08-12** for `0001_initial` (§3.1–3.3). Calendar, contacts, rules, the outbound queue and MCP state are deliberately not in it: migrations are forward-only, so a later one adds each when there is code that reads it. Empty tables shipped early cost a migration test each and prove nothing.
- **`0002_message_ordering` landed 2026-08-18, with `lm-ingest`** — the ordering columns, the two key slots, `collation_state` and the four ordering indexes above. It arrived with the code that writes them rather than ahead of it, which is the same rule working: between 2026-08-13 and 2026-08-18 this section was the settled spec and no migration created any of it. Schema **v2**. ⚠ It **rebuilds** `messages` and `message_mailboxes` rather than altering them, because `sender_display TEXT NOT NULL` cannot be added by `ALTER TABLE` without a `DEFAULT` that the spec does not have and that would let an INSERT omit the column the key is built from. The rebuild is safe only because v1 had no code path that inserts a message, and that assumption is a `CHECK` constraint in the migration rather than a comment: a non-empty table aborts the transaction and the store stays at v1. See [ingest-2026-08-18.md](spike/ingest-2026-08-18.md).
- **`0005_retention` landed 2026-08-21, with `lm-store`'s retention sweep.** Two changes, and only one of them is why it needed a snapshot. Schema **v5**.
  - `messages_fts` is rebuilt with **`contentless_delete=1`**. FTS5 with `content=''` refuses a `DELETE` without it, so *"unfile, do not delete"* in [04 §2.3](04-mail-engine.md#23-sync-algorithm) was not merely a policy preference — removing a `messages` row would have left the indexed **text** of deleted mail on disk, reachable by nothing and removable by nothing, because `fts_map` cascades away and the FTS row does not.
  - ⚠⚠ **The option cannot be added to an existing table and the index cannot be rebuilt.** `content=''` means the index holds the only copy of the tokens; `messages` has no column they could be recovered from (`lm-ingest` derives the body text at parse time) and a message whose `body_state` is `'none'` has no source at all. So the table is **dropped and recreated empty**, and the reason that is acceptable was measured rather than assumed: *nothing in the product queries this index*. The only non-test reference is `Store::fts5_probe`, which rolls back. §4's search layer is unbuilt, so the index is write-only and emptying it regresses nothing observable. ⚠ This is the cheapest this change will ever be; after the search layer lands it costs a re-index pass that still cannot recover the bodies.
  - `messages.unfiled_at` plus a partial index — the retention delay's clock. See §5.
  - ❗❗ **A PREREQUISITE FOR THE SEARCH LAYER, RECORDED HERE RATHER THAN DISCOVERED LATER.** Any store that existed before this migration comes out of it with an **empty index and its mail intact**. New mail is indexed normally by `lm-ingest`; everything stored earlier is not. That is harmless today and it is **not** harmless the day [04 §6](04-mail-engine.md) lands — search would silently return nothing for old mail, which looks like a broken query rather than a missing backfill. ⚠ **04 §6 must ship a re-index pass, or ship knowing it is partial.** Re-indexing means re-parsing each message's body from its blobs (`lm-ingest` derives `Insert::fts_body` at parse time), and it is **impossible** for a message whose `body_state` is `'none'` — so a backfill can be complete only for messages whose bodies were retained.
  - ⚠ **This note is backed by a test rather than left as prose**, on the same reasoning as the gap-assertion row in `sync-condstore-live`: `migration_0005_leaves_the_existing_index_empty` asserts that an upgraded v4 store keeps its messages and has **zero** `messages_fts` rows. The day anyone adds a backfill — here or in a later migration — it goes red and points at this paragraph. A "not done" note that cannot rot is the only kind worth writing.
- Every migration has a test that runs it against a fixture database populated by the previous version.
- **Destructive migrations require a backup.** Any migration that drops or rewrites a column copies `store.db` to `store.db.pre-NNNN` first and keeps it for 7 days.
- ⚠⚠ **IMPLEMENTED 2026-08-21, and it had never been implemented before — `0005` is the first migration this rule binds on.** 0002 rebuilds two tables and escapes it by proving them empty with a `CHECK` constraint that aborts the transaction otherwise; 0003 and 0004 are additive. `Store::snapshot_before` runs before the migration's transaction, and `MIGRATIONS` carries an explicit `destructive` flag per entry rather than inferring one.
- ⚠⚠ **The snapshot uses `VACUUM INTO`, not a file copy, and the difference is invisible to every obvious test.** This store is in WAL mode (§2), so copying `store.db` alone yields a file that opens, reports a schema, and is missing every page still in `store.db-wal` — for a store an app crashed out of, that is everything committed since the last checkpoint. *"The backup exists"*, *"it is non-empty"* and *"it is a SQLite database"* all pass against that. ⚠ The test that catches it asserts the snapshot's **contents and its `user_version`**, and it had to be written twice: the first version built its fixture in a block and let the connection drop, which checkpoints the WAL, so `fs::copy` passed. It now holds a second connection open across the migration — which is also the realistic case, an app that died without checkpointing.
- ⚠ **No snapshot is written when `user_version` is 0.** A store at version 0 is one the process has just created; there is no prior state, and without the guard every fresh install would ship carrying a snapshot of an empty database.
- Downgrade is not supported. If a user runs an older AppImage against a newer store, the app refuses to open it with a clear message rather than corrupting it — checked via `user_version` before any statement runs.

## 5. Retention and vacuum

| Data | Default retention |
| --- | --- |
| Messages | Per-mailbox sync window (FR-2.9). Bodies evicted before headers. |
| Blobs | Unreferenced > 24 h swept; attachment cache LRU-capped at a configurable size (default 5 GB). |
| `audit_log` | 90 days minimum (FR-9.5), then configurable; never auto-pruned below 90. |
| `llm_usage` | 400 days (supports year-over-year cost review). |
| `operations` | `done` rows pruned after 7 days. |
| `occurrences` | Cache; cleared on tzdata update or event edit. |
| Logs | 10 MB × 5 rotation. |

`PRAGMA incremental_vacuum` runs on a schedule when the app is idle and the free-page count exceeds 10% of the database, never during active sync.

### The sweep — implemented 2026-08-21

❗ **Until this date nothing in Lamb Mail ever reclaimed a byte of anything.** `lm_blob::Blobs::sweep` had been proven since 2026-08-19 and its only callers were its own tests — the sixth capability in this tree whose sole caller was a test or an example, after `connect`, `idle_wait`, `list`, `flag_changes_since` and `enable`. The message side had no implementation at all, while [04 §2.3](04-mail-engine.md#23-sync-algorithm) had twice chosen *"unfile, do not delete"* on the explicit reasoning that a background sweep would collect the orphans. `lm_store::retention` is that sweep, and `lm-app`'s `Housekeeping` is what calls both.

**What it collects.** Messages in **no mailbox at all** — mail the server has already said is gone, via `VANISHED` or a `UIDVALIDITY` reset. It deletes the `messages` row, its `messages_fts` row, and (by cascade) its parts, memberships, remote ids and `fts_map` entry; then it repairs `threads.message_count`, `unread_count`, `has_flagged` and `last_date`, re-points `threads.root_message_id` when the root itself was collected, and deletes threads left with no messages.

⚠⚠ **It MARKS on one visit and COLLECTS on a later one, and the delay is measured from the mark.** `messages.updated_at` is the obvious clock and is the wrong one: it is a year old on a message unfiled a minute ago. Stamping at the moment of unfiling was the other candidate and was rejected because there are two production sites that file a message and two that unfile one — a rule spread over four call sites is a rule the fifth forgets. The stamp (`messages.unfiled_at`, migration 0005) is therefore an **observation the sweep makes**, so any future path that files or unfiles a message is covered without knowing the column exists. ⚠ The cost: an orphan is collected up to one sweep interval later than a literal reading of this section. That is the direction that cannot lose mail.

⚠⚠ **Re-filing clears the stamp, and that is load-bearing in a way that is easy to miss.** Collection re-checks membership, so a stale stamp cannot by itself delete a filed message; what it does is restart the clock in the wrong place, so a message unfiled Monday, re-filed Tuesday and unfiled again Wednesday is collected two days early. This is `lm_blob::Blobs::put`'s mtime touch in SQL — the dedup-shaped bug is a timestamp that records the first event rather than the latest. Every row count after every individual sweep is identical either way, so `perturb-retention` **R2** asserts it through the **clock**.

⚠ **`UNFILED_MIN_AGE` is 24 hours, matching `lm_blob::SWEEP_MIN_AGE`** — for a related reason, not for symmetry. Both bound a window in which a row looks like garbage and is not. Here the window is 04 §2.3 step 2's: between `drop_local_uids` and `relink`, every message in a recreated mailbox is orphaned, and collecting one mid-reset loses the re-link optimisation silently, because the row counts come out identical either way.

**Where it runs, and why there.** On the sync engine's own thread, via `lm_sync::engine::Maintenance`, called only on the arm where the loop has no pass to run. ⚠⚠ That is what makes *"never during active sync"* **structural** rather than a rule somebody has to remember: a separate maintenance thread has no way to know whether a pass is in flight, and asking would be a second copy of the loop's state. ⚠ The consequence, stated rather than discovered: an engine that never goes idle never sweeps, so nothing that *must* happen may be put behind it.

⚠⚠ **Messages before blobs, within one visit.** Deleting a message cascades its `message_parts` away, which is what makes its attachments unreferenced. Sweeping blobs first would examine the same files one interval before anything released them — a store that shrinks in two steps for reasons nobody could explain.

**Still unbuilt, named so it is not read as covered:** the per-mailbox sync window in the table above (retention over mail the user still has filed — it needs a configuration layer that does not exist); the 5 GB attachment LRU cap (§1 explains why it is a second, independent policy); and `PRAGMA incremental_vacuum`, whose 10%-free-page trigger is a measurement nothing takes.

## 6. Backup and portability

- `store.db` is portable across machines of the same schema version; blobs must travel with it.
- The export command (FR-1.8) produces a single archive: `store.db` (`VACUUM INTO` a clean copy), the blob directory, and `config.toml` with secret handles intact but no secret material — the destination machine re-prompts for credentials.
- Mailbox export produces standard `.mbox`, so the user's mail is never trapped in this application's format.
