# 05 — Calendar and Contacts Engine

Covers `lm-caldav`, `lm-ical`, and the contacts subsystem. Requirements: FR-5, FR-6.

## 1. Calendar sources

| Source | Sync | Write |
| --- | --- | --- |
| **CalDAV collection** (RFC 4791) | `sync-collection` REPORT (RFC 6578); ETag fallback | Yes, with If-Match |
| **Local calendar** | n/a | Yes |
| **ICS subscription** | HTTP GET + `ETag`/`Last-Modified`, on interval | No |
| **Birthday calendar** | Derived from CardDAV `BDAY` | No (edit the contact) |

Discovery for a CalDAV account: `.well-known/caldav` → `PROPFIND` for `current-user-principal` → `PROPFIND` for `calendar-home-set` → `PROPFIND Depth: 1` on the home set for collections, reading `displayname`, `calendar-color`, `supported-calendar-component-set`, `calendar-timezone`, and `current-user-privilege-set`.

Collections advertising `VTODO` but not `VEVENT` are skipped in v1.0 (tasks are out of scope, FR §4.2).

## 2. Sync algorithm

**Preferred — `sync-collection` (RFC 6578):**
```xml
<sync-collection xmlns="DAV:">
  <sync-token>https://example.com/cal/sync/1234</sync-token>
  <sync-level>1</sync-level>
  <prop><getetag/></prop>
</sync-collection>
```
Returns created/changed hrefs with ETags and removed hrefs with `404` status. We then `calendar-multiget` the changed hrefs in batches of 50. A `valid-sync-token` precondition failure means the token expired: fall back to a full ETag diff.

**Fallback — ETag diff:**
1. `PROPFIND Depth: 1` for `getetag` across the collection.
2. Diff against stored ETags → fetch changed, delete missing.
3. Rate-limited to the account's poll interval (default 5 min, 1 min minimum).

**Writes** use `If-Match: <etag>` for updates and `If-None-Match: *` for creates. A `412 Precondition Failed` is a genuine conflict: fetch the server copy, and if the two differ in more than `SEQUENCE`/`DTSTAMP`, present a conflict resolution (Keep Mine / Keep Theirs / Keep Both) rather than picking silently.

**Push:** where the server supports it, use WebDAV-Sync with long-polling or, for Apple/Google servers, the push mechanisms they document. Otherwise poll. Calendars change far less often than mail, so polling is acceptable here in a way it is not for mail.

## 3. iCalendar handling (`lm-ical`)

### 3.1 Parsing

RFC 5545 with the usual real-world tolerance:
- Unfolding per §3.1 before any tokenising.
- Unknown properties and components preserved verbatim and round-tripped on write — dropping an `X-` property that the user's other client depends on is data loss.
- `VTIMEZONE` components parsed and used, but IANA identifiers preferred: if `TZID` matches a known IANA name (directly, via the Unicode CLDR windowsZones mapping, or via a curated alias table for Microsoft's names), use the system tz database; otherwise fall back to the embedded `VTIMEZONE` rules.
- Malformed dates, missing `DTEND`/`DURATION` (defaults per §3.6.1), and mismatched value types handled with recorded quirks.

### 3.2 Recurrence (FR-5.2)

The expander is the highest-correctness-risk component in the calendar. Requirements:

- Full `RRULE` support: all `FREQ` values, `INTERVAL`, `COUNT`, `UNTIL`, `BYSECOND`/`BYMINUTE`/`BYHOUR`/`BYDAY`/`BYMONTHDAY`/`BYYEARDAY`/`BYWEEKNO`/`BYMONTH`/`BYSETPOS`, and `WKST`.
- Correct `BYDAY` ordinal semantics (`-1SU` = last Sunday) scoped to the `FREQ` period.
- `BYSETPOS` applied after all other BY* expansion within the period, per §3.3.10.
- `RDATE` union and `EXDATE` subtraction applied after RRULE expansion.
- `RECURRENCE-ID` overrides replace the generated instance, including `RANGE=THISANDFUTURE`.
- DST transitions: expansion happens in the event's own time zone, then converts to instants. A 10:00 weekly event stays at 10:00 local across a DST boundary; a 2:30 AM event on a spring-forward day resolves per RFC 5545 §3.3.5 (shifted forward).
- Infinite rules bounded: expansion always takes a window, and `COUNT`-less/`UNTIL`-less rules are expanded lazily per requested window with a hard cap of 10,000 instances per query.

**Materialisation strategy:** occurrences are *not* fully materialised in the database. The `events` table stores the master component; a query for a date range expands recurrences on demand into a cached `occurrences` table keyed by (event_id, window). The cache is invalidated on event edit and on time-zone database update. This keeps a daily-forever event from becoming 100k rows while keeping range queries fast.

The expander gets a dedicated conformance suite — see [12 §4](12-testing-quality.md).

### 3.3 Time zones

- Storage: `DTSTART`/`DTEND` as UTC instants **plus** the original `TZID`, plus a floating flag. Storing only UTC loses the information needed to re-expand a recurrence correctly after a tz database change.
- Display: converted to the user's current zone. When an event's zone differs from the display zone, the inspector shows both.
- Floating times (no `TZID`, no `Z`) stay floating — they mean "this local time wherever you are", which is correct for all-day events and for things like "take medication at 9am".
- All-day events are `DATE`-valued and never converted; an all-day event on the 14th is on the 14th in every zone.
- The tz database ships with the AppImage (bundled `icu4x`/`tzdata`) and is updatable independently of the app, because tz changes are political and frequent.

## 4. Scheduling and invitations

### 4.1 Two transports

| Server capability | Path |
| --- | --- |
| CalDAV scheduling (RFC 6638) — `calendar-user-address-set` + scheduling collections present | Write to the scheduling outbox; the server delivers |
| Otherwise | iMIP (RFC 6047) over SMTP — build the `METHOD:REQUEST` iCalendar, attach as `text/calendar; method=REQUEST`, send |

Detection is per calendar-home, cached, and re-checked on failure.

### 4.2 Inbound iMIP (FR-5.8)

When a message carries a `text/calendar` part:

| METHOD | Behaviour |
| --- | --- |
| `REQUEST` | Render the invitation card in the reading pane. Match against existing events by `UID` + `SEQUENCE`; a higher `SEQUENCE` is an update, shown as a diff ("Time changed: 2 PM → 3 PM"). |
| `REPLY` | Update the matching event's attendee `PARTSTAT`. Show a compact "Sam accepted" line rather than the raw message when the message body is empty. |
| `CANCEL` | Mark the event cancelled; offer to remove. Never delete silently — a cancel from a spoofed sender must not silently erase a meeting. |
| `COUNTER` | Render as a proposal with Accept (updates the event and sends a new REQUEST) / Decline (sends `DECLINECOUNTER`). |
| `PUBLISH` | Offer "Add to calendar" with a calendar picker. |

**Authenticity check:** the `ORGANIZER` address is compared against the message's authenticated sender (`From`, plus DKIM `d=` alignment and SPF result where available in `Authentication-Results`). A mismatch is shown prominently on the card. This matters — iMIP spoofing is a real calendar-injection vector.

RSVP writes the attendee's `PARTSTAT`, bumps nothing (attendees never bump `SEQUENCE`), and sends a `METHOD:REPLY` containing only the responding attendee, per RFC 6047.

### 4.3 Free/busy (FR-5.10)

- CalDAV `free-busy-query` REPORT against attendees' scheduling inbox, or the RFC 6638 scheduling outbox `POST` with a `VFREEBUSY` request.
- Results cached for 5 minutes per attendee.
- Rendered as an availability strip in the inspector: one row per attendee, busy blocks in a neutral fill, with the proposed slot overlaid.
- Attendees with no free/busy data show as "unknown", not "free" — a scheduling UI that defaults to "free" on missing data produces double bookings.

## 5. Alarms and notifications (FR-5.7)

- `VALARM` components with `DISPLAY` and `AUDIO` actions are honoured; `EMAIL` alarms are rendered as a note but not sent (the server owns email alarms).
- A local scheduler holds upcoming alarms in memory with a 24-hour horizon, refreshed on calendar change and every hour.
- Alarms survive restart: the next-alarm time is persisted, and on start any alarm whose time passed while the app was closed fires once if within a 15-minute grace, otherwise is dropped with a "you missed" digest.
- Snooze rewrites the in-memory schedule only; it does not mutate the event.
- Per-calendar default alerts (e.g. "15 minutes before" for Work) apply to events created without an explicit `VALARM`.

## 6. Travel time (FR-5.11)

Two modes:
- **Offline heuristic (default):** if the previous event has a location and this one does, and both parse to something geocodable *from the local contacts store*, estimate travel with a coarse distance/mode heuristic. If not, offer a manual duration.
- **Routing provider (opt-in):** a configured routing endpoint (OSRM, Valhalla, or a commercial API) queried for a duration. This is off by default and gated by egress policy, because it means sending the user's locations and schedule to a third party.

Travel time renders as a hatched block before the event and participates in conflict detection.

## 7. Natural-language event entry (FR-5.5)

**Deterministic first.** A grammar-based parser handles the common shapes:

```
"lunch with Sam Thursday 1pm at Blue Bottle"
 └─title──┘ └attendee┘ └─date─┘ └tm┘ └──location───┘

"standup every weekday 9:30-9:45"
 └title─┘  └──── recurrence ────┘ └── time range ──┘

"dentist next Tuesday 3pm for 45 minutes, alert 1 hour before"
```

Components, each independently testable:
- **Date:** absolute (`14 Aug`, `2026-08-14`), relative (`tomorrow`, `next Tuesday`, `in 3 days`), locale-driven ordering (DMY vs MDY from ICU).
- **Time:** 12/24 hour, ranges, `noon`/`midnight`, implicit AM/PM disambiguation (a bare "3" for a work-hours calendar means 3 PM).
- **Duration:** `for 45 minutes`, `2h`, defaulting to the calendar's default duration.
- **Recurrence:** `every day`, `every weekday`, `every other Tuesday`, `monthly on the 3rd` → RRULE.
- **Location:** after `at`/`in`, matched against previous locations and contact addresses first.
- **Attendees:** after `with`, resolved against contacts; unresolved names become plain text in the title rather than invalid attendees.
- **Alerts:** `alert 1 hour before`, `remind me 10 min before`.

The parse is shown live as editable chips (see [03 §8.2](03-ui-spec.md#82-event-creation-and-the-inspector)). **LLM fallback** engages only when the deterministic parser produces no usable date/time, is labelled as AI-assisted, requires the feature to be enabled, and returns a structured object that goes through the same chip review — the model never writes an event directly.

## 8. Contacts (FR-6)

### 8.1 CardDAV

Discovery mirrors CalDAV: `.well-known/carddav` → `current-user-principal` → `addressbook-home-set` → collections. Sync uses `sync-collection` where available, ETag diff otherwise, and `addressbook-multiget` for fetches.

vCard 3.0 and 4.0 both parsed; writes emit the version the server advertises (`supported-address-data`), defaulting to 3.0 for compatibility. Unknown properties round-trip.

### 8.2 Autocomplete ranking

Recipient suggestions merge three sources and score them:

```
score = 0.5 · recency(last_used)          // exponential decay, 60-day half-life
      + 0.3 · frequency(send_count)        // log-scaled
      + 0.2 · source_weight                // CardDAV 1.0, previous-recipient 0.6
      + bonus                              // VIP +0.5; same-thread participant +1.0
```

Same-thread participants ranking highest is what makes reply-all-with-an-extra-person feel right.

**Previous recipients** are stored separately from contacts, visible in a manageable list, and clearable in bulk — they accumulate typos and one-off addresses, and a client that silently keeps suggesting a mistyped address forever is a known annoyance worth designing out.

### 8.3 Avatars

Order: CardDAV `PHOTO` → local contact photo → **Gravatar only if explicitly enabled** → generated monogram (initials on a colour derived from a hash of the address). Gravatar is off by default because it discloses a hash of every correspondent's address to a third party on every message view.

## 9. Birthday calendar

Derived, read-only, generated from CardDAV `BDAY` fields. Yearly recurring all-day events, with age shown when a birth year is present. Editing an entry opens the contact.
