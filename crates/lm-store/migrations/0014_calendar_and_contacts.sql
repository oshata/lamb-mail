-- 0014 — Calendar (06 §3.5) and Contacts (06 §3.6).

CREATE TABLE calendars (
  id                  INTEGER PRIMARY KEY,
  account_id          INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  uuid                TEXT NOT NULL UNIQUE,
  name                TEXT NOT NULL,
  colour              TEXT NOT NULL,
  url                 TEXT,
  kind                TEXT NOT NULL,
  read_only           INTEGER NOT NULL DEFAULT 0,
  visible             INTEGER NOT NULL DEFAULT 1,
  sync_token          TEXT,
  ctag                TEXT,
  default_alarm       TEXT,
  refresh_interval    INTEGER,
  supports_scheduling INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE events (
  id                  INTEGER PRIMARY KEY,
  calendar_id         INTEGER NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
  uid                 TEXT NOT NULL,
  recurrence_id       TEXT NOT NULL DEFAULT '',
  href                TEXT,
  etag                TEXT,
  sequence            INTEGER NOT NULL DEFAULT 0,
  summary             TEXT,
  description         TEXT,
  location            TEXT,
  url                 TEXT,
  status              TEXT,
  transparency        TEXT,
  classification      TEXT,
  dtstart_utc         INTEGER NOT NULL,
  dtend_utc           INTEGER,
  dtstart_tzid        TEXT,
  dtend_tzid          TEXT,
  is_all_day          INTEGER NOT NULL DEFAULT 0,
  is_floating         INTEGER NOT NULL DEFAULT 0,
  rrule               TEXT,
  rdate               TEXT,
  exdate              TEXT,
  organizer           TEXT,
  travel_time_secs    INTEGER,
  raw_ical            TEXT NOT NULL,
  created_at          INTEGER NOT NULL,
  updated_at          INTEGER NOT NULL,
  UNIQUE(calendar_id, uid, recurrence_id)
);

CREATE TABLE event_attendees (
  event_id            INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
  addr                TEXT NOT NULL,
  name                TEXT,
  role                TEXT,
  partstat            TEXT,
  rsvp                INTEGER NOT NULL DEFAULT 0,
  cutype              TEXT,
  PRIMARY KEY (event_id, addr)
);

CREATE TABLE event_alarms (
  id                  INTEGER PRIMARY KEY,
  event_id            INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
  action              TEXT NOT NULL,
  trigger_offset      INTEGER,
  trigger_absolute    INTEGER,
  description         TEXT
);

-- Expansion cache, not a source of truth. Invalidated on event edit / tzdata update.
CREATE TABLE occurrences (
  event_id            INTEGER NOT NULL REFERENCES events(id) ON DELETE CASCADE,
  start_utc           INTEGER NOT NULL,
  end_utc             INTEGER NOT NULL,
  is_override         INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (event_id, start_utc)
);
CREATE INDEX idx_occ_range ON occurrences(start_utc, end_utc);

CREATE TABLE address_books (
  id                  INTEGER PRIMARY KEY,
  account_id          INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
  name                TEXT NOT NULL,
  url                 TEXT,
  sync_token          TEXT,
  read_only           INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE contacts (
  id                  INTEGER PRIMARY KEY,
  address_book_id     INTEGER NOT NULL REFERENCES address_books(id) ON DELETE CASCADE,
  uid                 TEXT NOT NULL,
  href                TEXT,
  etag                TEXT,
  display_name        TEXT,
  given_name          TEXT,
  family_name         TEXT,
  organization        TEXT,
  title               TEXT,
  birthday            TEXT,
  photo_blob          TEXT,
  is_vip              INTEGER NOT NULL DEFAULT 0,
  raw_vcard           TEXT NOT NULL,
  UNIQUE(address_book_id, uid)
);

CREATE TABLE contact_addresses (
  contact_id          INTEGER NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
  kind                TEXT NOT NULL,
  value               TEXT NOT NULL,
  label               TEXT,
  is_preferred        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_contact_addr ON contact_addresses(value) WHERE kind = 'email';

CREATE TABLE previous_recipients (
  addr                TEXT PRIMARY KEY,
  name                TEXT,
  send_count          INTEGER NOT NULL DEFAULT 1,
  last_used           INTEGER NOT NULL
);
