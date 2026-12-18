//! Calendar engine (local + CalDAV + derived Birthdays + NL entry + iMIP) — 05 §§1–9.

use std::collections::BTreeMap;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use lm_ical::imip::{build_rsvp_reply, parse_imip, ImipMethod};
use lm_ical::nl::parse_natural_event;
use lm_ical::parser::{
    build_simple_event_ics, escape_text, parse_calendar, Component, Event, Property,
};
use lm_ical::rrule::{expand_event, parse_rrule};
use lm_ical::tz::{format_ical_datetime, resolve_tz, to_utc_timestamp, DateTimeValue};
use lm_store::StoreError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::compose;
use crate::submit::{self, Envelope};

pub const PERSONAL_CAL_UUID: &str = "local-personal";
pub const BIRTHDAYS_CAL_UUID: &str = "local-birthdays";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct CalendarInfo {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub colour: String,
    pub kind: String,
    pub read_only: bool,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct EventOccurrence {
    pub event_id: i64,
    pub calendar_id: i64,
    pub calendar_name: String,
    pub calendar_colour: String,
    pub calendar_kind: String,
    pub read_only: bool,
    pub uid: String,
    pub recurrence_id: String,
    pub summary: String,
    pub description: Option<String>,
    pub location: Option<String>,
    pub start_utc: i64,
    pub end_utc: i64,
    pub tzid: Option<String>,
    pub is_all_day: bool,
    pub is_recurring: bool,
    pub rrule: Option<String>,
    pub is_override: bool,
    pub contact_id: Option<i64>,
    pub age: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct EventInput {
    pub id: Option<i64>,
    pub calendar_id: i64,
    pub summary: String,
    pub description: Option<String>,
    pub location: Option<String>,
    pub start_utc: i64,
    pub end_utc: i64,
    pub tzid: Option<String>,
    pub is_all_day: bool,
    pub rrule: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ParsedEventPreview {
    pub title: String,
    pub start_utc: i64,
    pub end_utc: i64,
    pub is_all_day: bool,
    pub rrule: Option<String>,
    pub location: Option<String>,
    pub attendees: Vec<String>,
    pub alarm_offset_secs: Option<i64>,
    pub confidence_has_time: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ImipInvite {
    pub message_id: i64,
    pub method: String,
    pub uid: String,
    pub sequence: i64,
    pub summary: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub start_utc: i64,
    pub end_utc: i64,
    pub is_all_day: bool,
    pub organizer_addr: Option<String>,
    pub organizer_name: Option<String>,
    pub organizer_aligned: bool,
    pub alignment_warning: Option<String>,
    pub existing_event_id: Option<i64>,
    pub update_diff: Option<String>,
    pub current_partstat: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ImipRsvpResult {
    pub event_id: i64,
    pub partstat: String,
    pub queued_op_id: Option<i64>,
}

pub fn ensure_default_calendars(conn: &Connection) -> Result<i64, StoreError> {
    conn.execute(
        "INSERT OR IGNORE INTO calendars (account_id, uuid, name, colour, url, kind, read_only, visible)
         VALUES (NULL, ?1, 'Personal', '#0a84ff', NULL, 'local', 0, 1)",
        [PERSONAL_CAL_UUID],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO calendars (account_id, uuid, name, colour, url, kind, read_only, visible)
         VALUES (NULL, ?1, 'Birthdays', '#ff9f0a', NULL, 'birthdays', 1, 1)",
        [BIRTHDAYS_CAL_UUID],
    )?;
    let personal_id: i64 = conn.query_row(
        "SELECT id FROM calendars WHERE uuid = ?1",
        [PERSONAL_CAL_UUID],
        |r| r.get(0),
    )?;
    Ok(personal_id)
}

pub fn list_calendars(conn: &Connection) -> Result<Vec<CalendarInfo>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, uuid, name, colour, kind, read_only, visible
           FROM calendars
          ORDER BY CASE kind WHEN 'local' THEN 0 WHEN 'caldav' THEN 1 WHEN 'subscription' THEN 2 ELSE 3 END, id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(CalendarInfo {
                id: r.get(0)?,
                uuid: r.get(1)?,
                name: r.get(2)?,
                colour: r.get(3)?,
                kind: r.get(4)?,
                read_only: r.get::<_, i64>(5)? != 0,
                visible: r.get::<_, i64>(6)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn create_local_calendar(
    conn: &Connection,
    name: &str,
    colour: &str,
) -> Result<CalendarInfo, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("calendar name is required".into());
    }
    if trimmed.chars().count() > 80 {
        return Err("calendar name is too long (max 80 characters)".into());
    }
    let clean_colour = if colour.starts_with('#')
        && (colour.len() == 7 || colour.len() == 4)
        && colour[1..].chars().all(|c| c.is_ascii_hexdigit())
    {
        colour.to_string()
    } else {
        "#3478F6".to_string()
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let uuid = format!("local-{nanos}");
    conn.execute(
        "INSERT INTO calendars (account_id, uuid, name, colour, url, kind, read_only, visible)
         VALUES (NULL, ?1, ?2, ?3, NULL, 'local', 0, 1)",
        params![uuid, trimmed, clean_colour],
    )
    .map_err(|e| e.to_string())?;
    let id = conn.last_insert_rowid();
    Ok(CalendarInfo {
        id,
        uuid,
        name: trimmed.to_string(),
        colour: clean_colour,
        kind: "local".to_string(),
        read_only: false,
        visible: true,
    })
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn extract_host_only(url: &str) -> Option<String> {
    let after_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = after_scheme.split('/').next()?;
    let host_port = authority.rsplit('@').next()?;
    if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        Some(host_port[1..end].to_string())
    } else {
        Some(host_port.split(':').next()?.to_string())
    }
}

fn upsert_parsed_ical_events(
    conn: &Connection,
    cal_id: i64,
    ical_text: &str,
    now_utc: i64,
) -> Result<usize, String> {
    let parsed = parse_calendar(ical_text).map_err(|e| e.to_string())?;
    let mut count = 0usize;
    let now_ts = Timestamp::from_second(now_utc).unwrap_or(Timestamp::UNIX_EPOCH);
    for ev in parsed.events {
        let (is_all_day, tzid) = match &ev.start {
            DateTimeValue::AllDay(_) => (true, None),
            DateTimeValue::Zoned { tzid, .. } => (false, Some(tzid.clone())),
            DateTimeValue::Floating(_) | DateTimeValue::Utc(_) => (false, None),
        };
        let start_utc = to_utc_timestamp(&ev.start, &TimeZone::UTC)
            .map(|t| t.as_second())
            .unwrap_or(now_utc);
        let end_utc = match (&ev.end, ev.duration_secs) {
            (Some(end_dt), _) => to_utc_timestamp(end_dt, &TimeZone::UTC)
                .map(|t| t.as_second())
                .unwrap_or(start_utc + 3600),
            (None, Some(d)) => start_utc + d.max(0),
            (None, None) => {
                if is_all_day {
                    start_utc + 86_400
                } else {
                    start_utc + 3600
                }
            }
        };
        let end_val = ev.end.clone().unwrap_or_else(|| {
            DateTimeValue::Utc(Timestamp::from_second(end_utc).unwrap_or(now_ts))
        });
        let summary = ev
            .summary
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Untitled event".to_string());
        let existing_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM events WHERE calendar_id = ?1 AND uid = ?2 AND recurrence_id = ''",
                params![cal_id, ev.uid],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let raw_ics = build_simple_event_ics(
            &ev.uid,
            &summary,
            &ev.start,
            &end_val,
            now_ts,
            ev.location.as_deref(),
            ev.description.as_deref(),
            ev.rrule.as_deref(),
        );
        let ev_id = if let Some(id) = existing_id {
            conn.execute(
                "UPDATE events SET summary=?2, description=?3, location=?4, dtstart_utc=?5, dtend_utc=?6, dtstart_tzid=?7, is_all_day=?8, rrule=?9, raw_ical=?10, updated_at=?11 WHERE id=?1",
                params![
                    id,
                    summary,
                    ev.description,
                    ev.location,
                    start_utc,
                    end_utc,
                    tzid,
                    if is_all_day { 1i64 } else { 0i64 },
                    ev.rrule,
                    raw_ics,
                    now_utc
                ],
            )
            .map_err(|e| e.to_string())?;
            id
        } else {
            conn.execute(
                "INSERT INTO events (calendar_id, uid, recurrence_id, summary, description, location, dtstart_utc, dtend_utc, dtstart_tzid, is_all_day, is_floating, rrule, raw_ical, created_at, updated_at)
                 VALUES (?1, ?2, '', ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11, ?12, ?12)",
                params![
                    cal_id,
                    ev.uid,
                    summary,
                    ev.description,
                    ev.location,
                    start_utc,
                    end_utc,
                    tzid,
                    if is_all_day { 1i64 } else { 0i64 },
                    ev.rrule,
                    raw_ics,
                    now_utc
                ],
            )
            .map_err(|e| e.to_string())?;
            conn.last_insert_rowid()
        };
        let _ = conn.execute("DELETE FROM occurrences WHERE event_id = ?1", [ev_id]);
        let _ = conn.execute(
            "INSERT OR IGNORE INTO occurrences (event_id, start_utc, end_utc, is_override) VALUES (?1, ?2, ?3, 0)",
            params![ev_id, start_utc, end_utc],
        );
        count += 1;
    }
    Ok(count)
}

/// Sync a remote CalDAV server or `.ics`/`webcal://` subscription into SQLite.
/// Respects egress policy (refuses in `local-only` mode).
pub fn sync_caldav_or_ics(
    conn: &Connection,
    raw_url: &str,
    username: &str,
    password: &str,
    now_utc: i64,
) -> Result<String, String> {
    let settings = crate::ai::get_ai_settings(conn).map_err(|e| e.to_string())?;
    if settings.egress_mode == "local-only" {
        return Err(
            "CalDAV and calendar subscription sync are disabled in local-only mode.".into(),
        );
    }
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("Calendar URL is required.".into());
    }
    let is_ics = trimmed.starts_with("webcal://")
        || trimmed.split('?').next().unwrap_or("").ends_with(".ics");
    let normalized = if let Some(rest) = trimmed.strip_prefix("webcal://") {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    };
    let host = extract_host_only(&normalized).ok_or_else(|| "Invalid calendar URL.".to_string())?;
    let mut policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    policy
        .allow(&host, lm_policy::HostKind::MailOrCalendar)
        .map_err(|e| e.to_string())?;
    let http = lm_policy::HttpClient::new(policy, std::time::Duration::from_secs(20))
        .map_err(|e| e.to_string())?;

    if is_ics {
        let (_ct, bytes) = http
            .get_bytes_checked(&normalized, "LambMail/0.2.2", 8 * 1024 * 1024, 3)
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let existing_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM calendars WHERE url = ?1 LIMIT 1",
                [&normalized],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let cal_id = match existing_id {
            Some(id) => id,
            None => {
                let uuid = format!("sub-{now_utc}-{}", b64_encode(normalized.as_bytes()));
                let name = normalized
                    .rsplit('/')
                    .next()
                    .and_then(|s| s.split('?').next())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Subscribed Calendar");
                conn.execute(
                    "INSERT INTO calendars (account_id, uuid, name, colour, url, kind, read_only, visible)
                     VALUES (NULL, ?1, ?2, '#AF52DE', ?3, 'subscription', 1, 1)",
                    params![uuid, name, normalized],
                )
                .map_err(|e| e.to_string())?;
                conn.last_insert_rowid()
            }
        };
        let n = upsert_parsed_ical_events(conn, cal_id, &text, now_utc)?;
        return Ok(format!("Synced subscription: {n} event(s)."));
    }

    let auth = if !username.trim().is_empty() {
        Some(format!(
            "Basic {}",
            b64_encode(format!("{}:{}", username.trim(), password).as_bytes())
        ))
    } else {
        None
    };
    let client = lm_caldav::CalDavClient::new(&http, auth);
    let cols = client.discover(&normalized).map_err(|e| e.to_string())?;
    let mut cal_count = 0usize;
    let mut ev_count = 0usize;
    for col in cols {
        if !col.supports_vevent {
            continue;
        }
        let existing_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM calendars WHERE url = ?1 LIMIT 1",
                [&col.url],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let colour = col.colour.as_deref().unwrap_or("#3478F6");
        let cal_id = match existing_id {
            Some(id) => id,
            None => {
                let uuid = format!("caldav-{}", b64_encode(col.url.as_bytes()));
                conn.execute(
                    "INSERT INTO calendars (account_id, uuid, name, colour, url, kind, read_only, visible)
                     VALUES (NULL, ?1, ?2, ?3, ?4, 'caldav', ?5, 1)",
                    params![
                        uuid,
                        col.display_name,
                        colour,
                        col.url,
                        if col.read_only { 1i64 } else { 0i64 }
                    ],
                )
                .map_err(|e| e.to_string())?;
                conn.last_insert_rowid()
            }
        };
        let delta = client.etag_diff(&col.url, &[]).map_err(|e| e.to_string())?;
        let hrefs: Vec<String> = delta.changed.into_iter().map(|(h, _)| h).collect();
        if !hrefs.is_empty() {
            let resources = client
                .fetch_multiget(&col.url, &hrefs)
                .map_err(|e| e.to_string())?;
            for res in resources {
                ev_count += upsert_parsed_ical_events(conn, cal_id, &res.ical_data, now_utc)?;
            }
        }
        cal_count += 1;
    }
    Ok(format!(
        "Synced {cal_count} calendar(s), {ev_count} event(s)."
    ))
}

pub fn set_calendar_visible(
    conn: &Connection,
    calendar_id: i64,
    visible: bool,
) -> Result<(), String> {
    let changed = conn
        .execute(
            "UPDATE calendars SET visible = ?2 WHERE id = ?1",
            params![calendar_id, if visible { 1i64 } else { 0i64 }],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err("calendar not found".into());
    }
    Ok(())
}

fn dt_value_from_utc(
    unix: i64,
    is_all_day: bool,
    tzid: Option<&str>,
) -> Result<DateTimeValue, String> {
    let ts = Timestamp::from_second(unix).map_err(|e| format!("invalid timestamp: {e}"))?;
    if is_all_day {
        let tz = tzid.and_then(resolve_tz).unwrap_or(TimeZone::UTC);
        return Ok(DateTimeValue::AllDay(ts.to_zoned(tz).date()));
    }
    if let Some(id) = tzid.filter(|s| !s.trim().is_empty()) {
        if let Some(tz) = resolve_tz(id) {
            let dt = ts.to_zoned(tz).datetime();
            return Ok(DateTimeValue::Zoned {
                dt,
                tzid: id.to_string(),
            });
        }
    }
    Ok(DateTimeValue::Utc(ts))
}

fn make_dt_prop(name: &str, val: &DateTimeValue) -> Property {
    let mut params = Vec::new();
    match val {
        DateTimeValue::AllDay(_) => params.push(("VALUE".into(), vec!["DATE".into()])),
        DateTimeValue::Zoned { tzid, .. } => params.push(("TZID".into(), vec![tzid.clone()])),
        DateTimeValue::Floating(_) | DateTimeValue::Utc(_) => {}
    }
    Property {
        name: name.into(),
        params,
        value: format_ical_datetime(val),
    }
}

#[allow(clippy::too_many_arguments)]
fn update_component_properties(
    raw_ical: &str,
    summary: &str,
    start: &DateTimeValue,
    end: &DateTimeValue,
    dtstamp: Timestamp,
    location: Option<&str>,
    description: Option<&str>,
    rrule: Option<&str>,
) -> Option<String> {
    let mut cal = parse_calendar(raw_ical).ok()?;
    let vevent: &mut Component = cal.raw.children.iter_mut().find(|c| c.name == "VEVENT")?;

    vevent.properties.retain(|p| {
        !matches!(
            p.name.to_ascii_uppercase().as_str(),
            "DTSTAMP"
                | "DTSTART"
                | "DTEND"
                | "DURATION"
                | "SUMMARY"
                | "LOCATION"
                | "DESCRIPTION"
                | "RRULE"
        )
    });
    vevent
        .properties
        .push(make_dt_prop("DTSTAMP", &DateTimeValue::Utc(dtstamp)));
    vevent.properties.push(make_dt_prop("DTSTART", start));
    vevent.properties.push(make_dt_prop("DTEND", end));
    vevent.properties.push(Property {
        name: "SUMMARY".into(),
        params: Vec::new(),
        value: escape_text(summary),
    });
    if let Some(loc) = location.filter(|s| !s.trim().is_empty()) {
        vevent.properties.push(Property {
            name: "LOCATION".into(),
            params: Vec::new(),
            value: escape_text(loc.trim()),
        });
    }
    if let Some(desc) = description.filter(|s| !s.trim().is_empty()) {
        vevent.properties.push(Property {
            name: "DESCRIPTION".into(),
            params: Vec::new(),
            value: escape_text(desc.trim()),
        });
    }
    if let Some(rr) = rrule.filter(|s| !s.trim().is_empty()) {
        vevent.properties.push(Property {
            name: "RRULE".into(),
            params: Vec::new(),
            value: rr.trim().to_string(),
        });
    }
    Some(cal.to_ical())
}

fn cache_initial_occurrences(
    conn: &Connection,
    event_id: i64,
    raw_ical: &str,
    window_start_utc: i64,
    window_end_utc: i64,
) -> Result<(), String> {
    let cal = parse_calendar(raw_ical).map_err(|e| format!("failed to parse event ics: {e}"))?;
    let Some(master) = cal.events.first() else {
        return Ok(());
    };
    let w_start = Timestamp::from_second(window_start_utc).map_err(|e| e.to_string())?;
    let w_end = Timestamp::from_second(window_end_utc).map_err(|e| e.to_string())?;
    let occs =
        expand_event(master, &[], w_start, w_end, &TimeZone::UTC).map_err(|e| e.to_string())?;
    for o in occs {
        conn.execute(
            "INSERT OR REPLACE INTO occurrences (event_id, start_utc, end_utc, is_override)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                event_id,
                o.start_utc,
                o.end_utc,
                if o.is_override { 1i64 } else { 0i64 }
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn save_event(conn: &Connection, input: EventInput, now_utc: i64) -> Result<i64, String> {
    let summary = input.summary.trim();
    if summary.is_empty() {
        return Err("event title is required".into());
    }
    if input.end_utc < input.start_utc {
        return Err("event end time cannot precede start time".into());
    }
    let rrule_clean = input
        .rrule
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.strip_prefix("RRULE:").unwrap_or(s).to_string());
    if let Some(ref rr) = rrule_clean {
        parse_rrule(rr).map_err(|e| format!("invalid RRULE: {e}"))?;
    }

    let read_only: i64 = conn
        .query_row(
            "SELECT read_only FROM calendars WHERE id = ?1",
            [input.calendar_id],
            |r| r.get(0),
        )
        .map_err(|_| "calendar not found".to_string())?;
    if read_only != 0 {
        return Err("cannot modify a read-only calendar".into());
    }

    let start_dt = dt_value_from_utc(input.start_utc, input.is_all_day, input.tzid.as_deref())?;
    let effective_end = if input.is_all_day && input.end_utc <= input.start_utc {
        input.start_utc + 86_400
    } else {
        input.end_utc
    };
    let end_dt = dt_value_from_utc(effective_end, input.is_all_day, input.tzid.as_deref())?;
    let dtstamp = Timestamp::from_second(now_utc).map_err(|e| e.to_string())?;

    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let event_id = if let Some(existing_id) = input.id {
        let (old_cal_id, old_raw): (i64, String) = tx
            .query_row(
                "SELECT calendar_id, raw_ical FROM events WHERE id = ?1",
                [existing_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "event not found".to_string())?;
        if old_cal_id != input.calendar_id {
            let target_ro: i64 = tx
                .query_row(
                    "SELECT read_only FROM calendars WHERE id = ?1",
                    [old_cal_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if target_ro != 0 {
                return Err("cannot modify a read-only calendar".into());
            }
        }
        let updated_ical = update_component_properties(
            &old_raw,
            summary,
            &start_dt,
            &end_dt,
            dtstamp,
            input.location.as_deref(),
            input.description.as_deref(),
            rrule_clean.as_deref(),
        )
        .unwrap_or_else(|| {
            build_simple_event_ics(
                &format!("lm-evt-{existing_id}"),
                summary,
                &start_dt,
                &end_dt,
                dtstamp,
                input.location.as_deref(),
                input.description.as_deref(),
                rrule_clean.as_deref(),
            )
        });

        tx.execute(
            "UPDATE events
                SET calendar_id = ?2,
                    summary     = ?3,
                    description = ?4,
                    location    = ?5,
                    dtstart_utc = ?6,
                    dtend_utc   = ?7,
                    dtstart_tzid = ?8,
                    dtend_tzid   = ?8,
                    is_all_day  = ?9,
                    rrule       = ?10,
                    raw_ical    = ?11,
                    updated_at  = ?12
              WHERE id = ?1",
            params![
                existing_id,
                input.calendar_id,
                summary,
                input.description,
                input.location,
                input.start_utc,
                effective_end,
                input.tzid,
                if input.is_all_day { 1i64 } else { 0i64 },
                rrule_clean,
                updated_ical,
                now_utc,
            ],
        )
        .map_err(|e| e.to_string())?;
        // Invalidate cached occurrence expansion per 05 §3.2.
        tx.execute("DELETE FROM occurrences WHERE event_id = ?1", [existing_id])
            .map_err(|e| e.to_string())?;
        existing_id
    } else {
        let uid = format!(
            "lm-{}@lambmail.local",
            lm_blob::hash(format!("{summary}:{}:{now_utc}", input.start_utc).as_bytes())
                .get(..16)
                .unwrap_or("evt")
        );
        let raw_ical = build_simple_event_ics(
            &uid,
            summary,
            &start_dt,
            &end_dt,
            dtstamp,
            input.location.as_deref(),
            input.description.as_deref(),
            rrule_clean.as_deref(),
        );
        tx.execute(
            "INSERT INTO events (
                calendar_id, uid, recurrence_id, sequence, summary, description, location,
                status, dtstart_utc, dtend_utc, dtstart_tzid, dtend_tzid, is_all_day, is_floating,
                rrule, raw_ical, created_at, updated_at
             )
             VALUES (?1, ?2, '', 0, ?3, ?4, ?5, 'CONFIRMED', ?6, ?7, ?8, ?8, ?9, 0, ?10, ?11, ?12, ?12)",
            params![
                input.calendar_id,
                uid,
                summary,
                input.description,
                input.location,
                input.start_utc,
                effective_end,
                input.tzid,
                if input.is_all_day { 1i64 } else { 0i64 },
                rrule_clean,
                raw_ical,
                now_utc,
            ],
        )
        .map_err(|e| e.to_string())?;
        let new_id = tx.last_insert_rowid();
        cache_initial_occurrences(
            &tx,
            new_id,
            &raw_ical,
            input.start_utc - 86_400,
            effective_end + 365 * 86_400,
        )?;
        new_id
    };

    tx.commit().map_err(|e| e.to_string())?;
    Ok(event_id)
}

pub fn delete_event(conn: &Connection, event_id: i64) -> Result<(), String> {
    let read_only: Option<i64> = conn
        .query_row(
            "SELECT c.read_only
               FROM events e
               JOIN calendars c ON c.id = e.calendar_id
              WHERE e.id = ?1",
            [event_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match read_only {
        None => return Err("event not found".into()),
        Some(ro) if ro != 0 => return Err("cannot delete an event on a read-only calendar".into()),
        Some(_) => {}
    }
    conn.execute("DELETE FROM events WHERE id = ?1", [event_id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

struct RawEventRow {
    id: i64,
    calendar_id: i64,
    calendar_name: String,
    calendar_colour: String,
    calendar_kind: String,
    read_only: bool,
    uid: String,
    recurrence_id: String,
    summary: String,
    description: Option<String>,
    location: Option<String>,
    dtstart_utc: i64,
    dtend_utc: Option<i64>,
    dtstart_tzid: Option<String>,
    is_all_day: bool,
    rrule: Option<String>,
    rdate: Option<String>,
    raw_ical: String,
}

fn expand_birthday_occurrences(
    conn: &Connection,
    birthday_cal: &CalendarInfo,
    start_utc: i64,
    end_utc: i64,
) -> Result<Vec<EventOccurrence>, StoreError> {
    let start_year = Timestamp::from_second(start_utc)
        .map(|t| t.to_zoned(TimeZone::UTC).date().year())
        .unwrap_or(1970)
        - 1;
    let end_year = Timestamp::from_second(end_utc)
        .map(|t| t.to_zoned(TimeZone::UTC).date().year())
        .unwrap_or(2100)
        + 1;

    let mut stmt = conn.prepare(
        "SELECT id, COALESCE(display_name, ''), birthday
           FROM contacts
          WHERE birthday IS NOT NULL AND birthday != ''",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::new();
    for (contact_id, name, bday) in rows {
        let (birth_year, month, day) = if let Some(rest) = bday.strip_prefix("--") {
            let mut parts = rest.split('-');
            let m: i8 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let d: i8 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            (None, m, d)
        } else {
            let mut parts = bday.split('-');
            let y: i16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let m: i8 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let d: i8 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            (Some(y), m, d)
        };
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            continue;
        }
        for yr in start_year..=end_year {
            if let Some(by) = birth_year {
                if yr < by {
                    continue;
                }
            }
            let date = Date::new(yr, month, day).ok().or_else(|| {
                if month == 2 && day == 29 {
                    Date::new(yr, 2, 28).ok()
                } else {
                    None
                }
            });
            let Some(d) = date else {
                continue;
            };
            let Ok(ts) = d.at(0, 0, 0, 0).to_zoned(TimeZone::UTC) else {
                continue;
            };
            let s_utc = ts.timestamp().as_second();
            let e_utc = s_utc + 86_400;
            if e_utc < start_utc || s_utc > end_utc {
                continue;
            }
            let age = birth_year.map(|by| (yr - by) as i64).filter(|&a| a >= 0);
            let summary = match age {
                Some(a) if a > 0 => format!("{name}'s Birthday ({a})"),
                _ => format!("{name}'s Birthday"),
            };
            out.push(EventOccurrence {
                event_id: -contact_id,
                calendar_id: birthday_cal.id,
                calendar_name: birthday_cal.name.clone(),
                calendar_colour: birthday_cal.colour.clone(),
                calendar_kind: birthday_cal.kind.clone(),
                read_only: true,
                uid: format!("birthday-{contact_id}"),
                recurrence_id: String::new(),
                summary,
                description: None,
                location: None,
                start_utc: s_utc,
                end_utc: e_utc,
                tzid: None,
                is_all_day: true,
                is_recurring: true,
                rrule: Some("FREQ=YEARLY".into()),
                is_override: false,
                contact_id: Some(contact_id),
                age,
            });
        }
    }
    Ok(out)
}

pub fn list_occurrences(
    conn: &Connection,
    start_utc: i64,
    end_utc: i64,
) -> Result<Vec<EventOccurrence>, String> {
    if end_utc < start_utc {
        return Ok(Vec::new());
    }
    let w_start = Timestamp::from_second(start_utc).map_err(|e| e.to_string())?;
    let w_end = Timestamp::from_second(end_utc).map_err(|e| e.to_string())?;

    let mut stmt = conn
        .prepare(
            "SELECT e.id, e.calendar_id, c.name, c.colour, c.kind, c.read_only,
                    e.uid, e.recurrence_id, COALESCE(e.summary, '(No title)'),
                    e.description, e.location, e.dtstart_utc, e.dtend_utc,
                    e.dtstart_tzid, e.is_all_day, e.rrule, e.rdate, e.raw_ical
               FROM events e
               JOIN calendars c ON c.id = e.calendar_id
              WHERE c.visible = 1
                AND c.kind != 'birthdays'
                AND (
                      e.rrule IS NOT NULL
                   OR e.rdate IS NOT NULL
                   OR e.recurrence_id != ''
                   OR (e.dtstart_utc <= ?2 AND COALESCE(e.dtend_utc, e.dtstart_utc) >= ?1)
                )",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![start_utc, end_utc], |r| {
            Ok(RawEventRow {
                id: r.get(0)?,
                calendar_id: r.get(1)?,
                calendar_name: r.get(2)?,
                calendar_colour: r.get(3)?,
                calendar_kind: r.get(4)?,
                read_only: r.get::<_, i64>(5)? != 0,
                uid: r.get(6)?,
                recurrence_id: r.get(7)?,
                summary: r.get(8)?,
                description: r.get(9)?,
                location: r.get(10)?,
                dtstart_utc: r.get(11)?,
                dtend_utc: r.get(12)?,
                dtstart_tzid: r.get(13)?,
                is_all_day: r.get::<_, i64>(14)? != 0,
                rrule: r.get(15)?,
                rdate: r.get(16)?,
                raw_ical: r.get(17)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut groups: BTreeMap<(i64, String), (Option<RawEventRow>, Vec<RawEventRow>)> =
        BTreeMap::new();
    for row in rows {
        let key = (row.calendar_id, row.uid.clone());
        let entry = groups.entry(key).or_insert((None, Vec::new()));
        if row.recurrence_id.is_empty() {
            entry.0 = Some(row);
        } else {
            entry.1.push(row);
        }
    }

    let mut cached_stmt = conn
        .prepare(
            "SELECT start_utc, end_utc, is_override
               FROM occurrences
              WHERE event_id = ?1 AND end_utc >= ?2 AND start_utc <= ?3
              ORDER BY start_utc",
        )
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for (_key, (master_opt, override_rows)) in groups {
        let Some(master_row) = master_opt else {
            // Standalone override rows with no master in DB
            for ov in override_rows {
                let e_utc = ov.dtend_utc.unwrap_or(ov.dtstart_utc);
                if e_utc >= start_utc && ov.dtstart_utc <= end_utc {
                    out.push(EventOccurrence {
                        event_id: ov.id,
                        calendar_id: ov.calendar_id,
                        calendar_name: ov.calendar_name,
                        calendar_colour: ov.calendar_colour,
                        calendar_kind: ov.calendar_kind,
                        read_only: ov.read_only,
                        uid: ov.uid,
                        recurrence_id: ov.recurrence_id,
                        summary: ov.summary,
                        description: ov.description,
                        location: ov.location,
                        start_utc: ov.dtstart_utc,
                        end_utc: e_utc,
                        tzid: ov.dtstart_tzid,
                        is_all_day: ov.is_all_day,
                        is_recurring: true,
                        rrule: ov.rrule,
                        is_override: true,
                        contact_id: None,
                        age: None,
                    });
                }
            }
            continue;
        };

        // Check if cached occurrences are already materialized for simple single/pre-cached events.
        let is_simple_non_recurring =
            master_row.rrule.is_none() && master_row.rdate.is_none() && override_rows.is_empty();
        if is_simple_non_recurring {
            let cached = cached_stmt
                .query_map(params![master_row.id, start_utc, end_utc], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)? != 0,
                    ))
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            if !cached.is_empty() {
                for (s, e, is_ov) in cached {
                    out.push(EventOccurrence {
                        event_id: master_row.id,
                        calendar_id: master_row.calendar_id,
                        calendar_name: master_row.calendar_name.clone(),
                        calendar_colour: master_row.calendar_colour.clone(),
                        calendar_kind: master_row.calendar_kind.clone(),
                        read_only: master_row.read_only,
                        uid: master_row.uid.clone(),
                        recurrence_id: String::new(),
                        summary: master_row.summary.clone(),
                        description: master_row.description.clone(),
                        location: master_row.location.clone(),
                        start_utc: s,
                        end_utc: e,
                        tzid: master_row.dtstart_tzid.clone(),
                        is_all_day: master_row.is_all_day,
                        is_recurring: false,
                        rrule: None,
                        is_override: is_ov,
                        contact_id: None,
                        age: None,
                    });
                }
                continue;
            }
        }

        let master_cal = parse_calendar(&master_row.raw_ical);
        let master_ev: Option<Event> = master_cal.ok().and_then(|c| c.events.into_iter().next());
        let Some(master_ev) = master_ev else {
            let e_utc = master_row.dtend_utc.unwrap_or(master_row.dtstart_utc);
            if e_utc >= start_utc && master_row.dtstart_utc <= end_utc {
                out.push(EventOccurrence {
                    event_id: master_row.id,
                    calendar_id: master_row.calendar_id,
                    calendar_name: master_row.calendar_name,
                    calendar_colour: master_row.calendar_colour,
                    calendar_kind: master_row.calendar_kind,
                    read_only: master_row.read_only,
                    uid: master_row.uid,
                    recurrence_id: String::new(),
                    summary: master_row.summary,
                    description: master_row.description,
                    location: master_row.location,
                    start_utc: master_row.dtstart_utc,
                    end_utc: e_utc,
                    tzid: master_row.dtstart_tzid,
                    is_all_day: master_row.is_all_day,
                    is_recurring: master_row.rrule.is_some(),
                    rrule: master_row.rrule,
                    is_override: false,
                    contact_id: None,
                    age: None,
                });
            }
            continue;
        };

        let mut override_evs = Vec::new();
        for ov in &override_rows {
            if let Ok(cal) = parse_calendar(&ov.raw_ical) {
                if let Some(ev) = cal.events.into_iter().next() {
                    override_evs.push(ev);
                }
            }
        }

        let expanded = expand_event(&master_ev, &override_evs, w_start, w_end, &TimeZone::UTC)
            .map_err(|e| e.to_string())?;
        let is_recurring = master_row.rrule.is_some() || !master_ev.rdates.is_empty();
        for occ in expanded {
            out.push(EventOccurrence {
                event_id: master_row.id,
                calendar_id: master_row.calendar_id,
                calendar_name: master_row.calendar_name.clone(),
                calendar_colour: master_row.calendar_colour.clone(),
                calendar_kind: master_row.calendar_kind.clone(),
                read_only: master_row.read_only,
                uid: master_row.uid.clone(),
                recurrence_id: String::new(),
                summary: occ.summary.unwrap_or_else(|| master_row.summary.clone()),
                description: master_row.description.clone(),
                location: occ.location.or_else(|| master_row.location.clone()),
                start_utc: occ.start_utc,
                end_utc: occ.end_utc,
                tzid: occ.tzid.or_else(|| master_row.dtstart_tzid.clone()),
                is_all_day: occ.is_all_day,
                is_recurring,
                rrule: master_row.rrule.clone(),
                is_override: occ.is_override,
                contact_id: None,
                age: None,
            });
        }
    }

    // Derived Birthday calendar (05 §9)
    let cals = list_calendars(conn).map_err(|e| e.to_string())?;
    for cal in cals
        .into_iter()
        .filter(|c| c.visible && c.kind == "birthdays")
    {
        let mut bdays = expand_birthday_occurrences(conn, &cal, start_utc, end_utc)
            .map_err(|e| e.to_string())?;
        out.append(&mut bdays);
    }

    out.sort_by(|a, b| {
        a.start_utc
            .cmp(&b.start_utc)
            .then_with(|| a.end_utc.cmp(&b.end_utc))
            .then_with(|| a.summary.cmp(&b.summary))
    });
    Ok(out)
}

pub fn parse_natural_event_preview(
    conn: &Connection,
    text: &str,
    now_utc: i64,
    tz_name: Option<&str>,
) -> Option<ParsedEventPreview> {
    let tz = tz_name.and_then(resolve_tz).unwrap_or(TimeZone::UTC);
    let ts = Timestamp::from_second(now_utc).ok()?;
    let ref_dt = ts.to_zoned(tz.clone()).datetime();
    let mut parsed = parse_natural_event(text, ref_dt)?;

    let start_ts = to_utc_timestamp(&parsed.start, &tz).ok()?.as_second();
    let end_ts = to_utc_timestamp(&parsed.end, &tz).ok()?.as_second();

    // 05 §7: resolve attendee tokens against contacts; unresolved names move back to title.
    let mut resolved_attendees = Vec::new();
    let mut unresolved_names = Vec::new();
    if !parsed.attendees.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT ca.value, COALESCE(c.display_name, ''), COALESCE(c.given_name, '')
                   FROM contact_addresses ca
                   JOIN contacts c ON c.id = ca.contact_id
                  WHERE ca.kind = 'email'",
            )
            .ok();
        let entries: Vec<(String, String, String)> = stmt
            .as_mut()
            .and_then(|s| {
                s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .ok()
                    .map(|it| it.filter_map(Result::ok).collect())
            })
            .unwrap_or_default();

        for cand in parsed.attendees {
            let needle = cand.trim().to_ascii_lowercase();
            if needle.contains('@') {
                resolved_attendees.push(cand);
                continue;
            }
            if let Some((email, _, _)) = entries.iter().find(|(addr, disp, giv)| {
                disp.to_ascii_lowercase().contains(&needle)
                    || giv.to_ascii_lowercase() == needle
                    || addr.to_ascii_lowercase().contains(&needle)
            }) {
                resolved_attendees.push(email.clone());
            } else {
                unresolved_names.push(cand);
            }
        }
    }
    if !unresolved_names.is_empty() {
        parsed.title = format!(
            "{} with {}",
            parsed.title.trim(),
            unresolved_names.join(", ")
        );
    }

    Some(ParsedEventPreview {
        title: parsed.title,
        start_utc: start_ts,
        end_utc: end_ts,
        is_all_day: parsed.all_day,
        rrule: parsed.rrule,
        location: parsed.location,
        attendees: resolved_attendees,
        alarm_offset_secs: parsed.alert_offset_secs,
        confidence_has_time: !parsed.all_day,
    })
}

type ImipRawPayload = (String, Option<String>, Option<String>, i64);
type ImipRawRow = (i64, Option<String>, Option<String>, Option<String>);

fn load_message_imip_raw(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
) -> Result<Option<ImipRawPayload>, String> {
    let row: Option<ImipRawRow> = conn
        .query_row(
            "SELECT m.account_id, m.sender_addr, m.raw_blob,
                    (SELECT p.blob_hash
                       FROM message_parts p
                      WHERE p.message_id = m.id
                        AND LOWER(p.mime_type) = 'text/calendar'
                        AND p.blob_hash IS NOT NULL
                      ORDER BY p.part_path
                      LIMIT 1)
               FROM messages m
              WHERE m.id = ?1",
            [message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((account_id, sender_addr, raw_blob, part_hash)) = row else {
        return Ok(None);
    };
    let Some(hash) = part_hash else {
        return Ok(None);
    };
    let part_bytes = blobs.get(&hash).map_err(|e| e.to_string())?;
    let raw_ical = String::from_utf8_lossy(&part_bytes).into_owned();

    let auth_results = raw_blob.and_then(|h| {
        blobs.get(&h).ok().and_then(|raw_msg| {
            let hdrs = lm_mime::parse_headers(&raw_msg, lm_mime::Limits::default());
            hdrs.decoded("Authentication-Results").map(|(v, _)| v)
        })
    });
    Ok(Some((raw_ical, sender_addr, auth_results, account_id)))
}

fn method_label(method: &ImipMethod) -> String {
    match method {
        ImipMethod::Request => "REQUEST".into(),
        ImipMethod::Reply => "REPLY".into(),
        ImipMethod::Cancel => "CANCEL".into(),
        ImipMethod::Counter => "COUNTER".into(),
        ImipMethod::Publish => "PUBLISH".into(),
        ImipMethod::Other(s) => s.clone(),
    }
}

pub fn message_imip(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
) -> Result<Option<ImipInvite>, String> {
    let Some((raw_ical, sender_addr, auth_results, account_id)) =
        load_message_imip_raw(conn, blobs, message_id)?
    else {
        return Ok(None);
    };

    let inv = parse_imip(&raw_ical, sender_addr.as_deref(), auth_results.as_deref())?;
    let start_utc = to_utc_timestamp(&inv.event.start, &TimeZone::UTC)?.as_second();
    let dur = inv.event.effective_duration_secs(&TimeZone::UTC)?;
    let end_utc = start_utc + dur;

    let account_email: Option<String> = conn
        .query_row(
            "SELECT email FROM accounts WHERE id = ?1",
            [account_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let existing: Option<(i64, i64, i64, Option<String>)> = conn
        .query_row(
            "SELECT id, sequence, dtstart_utc, summary FROM events WHERE uid = ?1 AND recurrence_id = '' LIMIT 1",
            [&inv.event.uid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let (existing_event_id, update_diff, current_partstat) = if let Some((
        eid,
        prev_seq,
        prev_start,
        prev_sum,
    )) = existing
    {
        let diff = if inv.event.sequence > prev_seq {
            if prev_start != start_utc {
                Some("Updated time in newer invitation".to_string())
            } else if prev_sum.as_deref() != inv.event.summary.as_deref() {
                Some("Updated title in newer invitation".to_string())
            } else {
                Some(format!(
                    "Updated revision (sequence {})",
                    inv.event.sequence
                ))
            }
        } else {
            None
        };
        let partstat = account_email.as_deref().and_then(|email| {
            conn.query_row(
                "SELECT partstat FROM event_attendees WHERE event_id = ?1 AND LOWER(addr) = LOWER(?2)",
                params![eid, email],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
        });
        (Some(eid), diff, partstat)
    } else {
        (None, None, None)
    };

    Ok(Some(ImipInvite {
        message_id,
        method: method_label(&inv.method),
        uid: inv.event.uid,
        sequence: inv.event.sequence,
        summary: inv
            .event
            .summary
            .unwrap_or_else(|| "Calendar Invitation".into()),
        location: inv.event.location,
        description: inv.event.description,
        start_utc,
        end_utc,
        is_all_day: inv.event.start.is_all_day(),
        organizer_addr: inv.event.organizer.as_ref().map(|o| o.addr.clone()),
        organizer_name: inv.event.organizer.as_ref().and_then(|o| o.name.clone()),
        organizer_aligned: inv.organizer_aligned,
        alignment_warning: inv.alignment_note,
        existing_event_id,
        update_diff,
        current_partstat,
    }))
}

fn build_imip_reply_rfc5322(
    from: &str,
    to_organizer: &str,
    summary: &str,
    partstat: &str,
    ics_reply: &str,
    now_utc: i64,
) -> Vec<u8> {
    let verb = match partstat {
        "ACCEPTED" => "Accepted",
        "TENTATIVE" => "Tentatively accepted",
        "DECLINED" => "Declined",
        _ => partstat,
    };
    let subject = format!("{verb}: {summary}");
    let boundary = format!(
        "----=_lm_imip_{now_utc}_{}",
        lm_blob::hash(ics_reply.as_bytes())
            .get(..12)
            .unwrap_or("rsvp")
    );
    let nonce = lm_blob::hash(ics_reply.as_bytes());
    let plain = format!("{verb}: {summary}\r\n");
    let b64_ics = compose::encode_base64_mime(ics_reply.as_bytes());

    let mut msg = String::new();
    msg.push_str(&format!("From: {}\r\n", lm_mime::encode_word(from)));
    msg.push_str(&format!("To: {}\r\n", lm_mime::encode_word(to_organizer)));
    msg.push_str(&format!("Subject: {}\r\n", lm_mime::encode_word(&subject)));
    msg.push_str(&format!("Date: {}\r\n", compose::rfc5322_date(now_utc)));
    msg.push_str(&format!(
        "Message-ID: {}\r\n",
        compose::message_id(from, now_utc, nonce.get(..16).unwrap_or("rsvp"))
    ));
    msg.push_str("MIME-Version: 1.0\r\n");
    msg.push_str(&format!(
        "Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n"
    ));
    msg.push_str(&format!("--{boundary}\r\n"));
    msg.push_str(
        "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n",
    );
    msg.push_str(&plain);
    msg.push_str("\r\n");
    msg.push_str(&format!("--{boundary}\r\n"));
    msg.push_str("Content-Type: text/calendar; method=REPLY; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    msg.push_str(&b64_ics);
    msg.push_str(&format!("\r\n--{boundary}--\r\n"));
    msg.into_bytes()
}

pub fn respond_imip(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    partstat: &str,
    now_utc: i64,
) -> Result<ImipRsvpResult, String> {
    let status_upper = partstat.trim().to_ascii_uppercase();
    if !matches!(status_upper.as_str(), "ACCEPTED" | "TENTATIVE" | "DECLINED") {
        return Err("PARTSTAT must be ACCEPTED, TENTATIVE, or DECLINED".into());
    }
    let Some((raw_ical, sender_addr, auth_results, account_id)) =
        load_message_imip_raw(conn, blobs, message_id)?
    else {
        return Err("message does not contain an iCalendar invitation".into());
    };
    let inv = parse_imip(&raw_ical, sender_addr.as_deref(), auth_results.as_deref())?;
    let (account_email, account_label): (String, Option<String>) = conn
        .query_row(
            "SELECT email, display_name FROM accounts WHERE id = ?1",
            [account_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| "sending account not found".to_string())?;

    let calendar_id = ensure_default_calendars(conn).map_err(|e| e.to_string())?;
    let start_utc = to_utc_timestamp(&inv.event.start, &TimeZone::UTC)?.as_second();
    let dur = inv.event.effective_duration_secs(&TimeZone::UTC)?;
    let end_utc = start_utc + dur;
    let summary = inv
        .event
        .summary
        .clone()
        .unwrap_or_else(|| "Calendar Invitation".into());

    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let event_id: i64 = if let Some(eid) = tx
        .query_row(
            "SELECT id FROM events WHERE calendar_id = ?1 AND uid = ?2 AND recurrence_id = ''",
            params![calendar_id, &inv.event.uid],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
    {
        // Update properties if stored, WITHOUT bumping SEQUENCE (05 §4.2: attendees never bump SEQUENCE).
        tx.execute(
            "UPDATE events
                SET summary = ?2, description = ?3, location = ?4,
                    dtstart_utc = ?5, dtend_utc = ?6, dtstart_tzid = ?7,
                    is_all_day = ?8, rrule = ?9, raw_ical = ?10, updated_at = ?11
              WHERE id = ?1",
            params![
                eid,
                &summary,
                &inv.event.description,
                &inv.event.location,
                start_utc,
                end_utc,
                inv.event.start.tzid(),
                if inv.event.start.is_all_day() {
                    1i64
                } else {
                    0i64
                },
                &inv.event.rrule,
                &raw_ical,
                now_utc
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM occurrences WHERE event_id = ?1", [eid])
            .map_err(|e| e.to_string())?;
        eid
    } else {
        tx.execute(
            "INSERT INTO events (
                calendar_id, uid, recurrence_id, sequence, summary, description, location,
                status, dtstart_utc, dtend_utc, dtstart_tzid, is_all_day, rrule, raw_ical,
                created_at, updated_at
             )
             VALUES (?1, ?2, '', ?3, ?4, ?5, ?6, 'CONFIRMED', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
            params![
                calendar_id,
                &inv.event.uid,
                inv.event.sequence,
                &summary,
                &inv.event.description,
                &inv.event.location,
                start_utc,
                end_utc,
                inv.event.start.tzid(),
                if inv.event.start.is_all_day() {
                    1i64
                } else {
                    0i64
                },
                &inv.event.rrule,
                &raw_ical,
                now_utc,
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.last_insert_rowid()
    };

    tx.execute(
        "INSERT INTO event_attendees (event_id, addr, name, role, partstat, rsvp)
         VALUES (?1, ?2, ?3, 'REQ-PARTICIPANT', ?4, 0)
         ON CONFLICT(event_id, addr) DO UPDATE SET partstat = excluded.partstat",
        params![event_id, &account_email, &account_label, &status_upper],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;

    let queued_op_id = if let Some(ref org) = inv.event.organizer {
        let now_ts = Timestamp::from_second(now_utc).map_err(|e| e.to_string())?;
        let reply_ics = build_rsvp_reply(
            &inv.event,
            &account_email,
            account_label.as_deref(),
            &status_upper,
            now_ts,
        );
        let msg_bytes = build_imip_reply_rfc5322(
            &account_email,
            &org.addr,
            &summary,
            &status_upper,
            &reply_ics,
            now_utc,
        );
        let env = Envelope {
            from: account_email,
            to: vec![org.addr.clone()],
        };
        let out = submit::enqueue_submission_held(
            conn,
            account_id,
            &env,
            &msg_bytes,
            Some(format!("imip-reply:{message_id}:{status_upper}")),
            now_utc,
            0,
        )
        .map_err(|e| e.to_string())?;
        Some(out.id)
    } else {
        None
    };

    Ok(ImipRsvpResult {
        event_id,
        partstat: status_upper,
        queued_op_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contacts::{save_contact, ContactInput};
    use lm_store::Store;

    fn test_env() -> (tempfile::TempDir, Store, lm_blob::Blobs) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).unwrap();
        (dir, store, blobs)
    }

    #[test]
    fn default_calendars_and_event_crud_roundtrip_x_props_and_invalidates_cache() {
        let (_d, store, _blobs) = test_env();
        let conn = store.conn();
        let cal_id = ensure_default_calendars(conn).unwrap();
        let cals = list_calendars(conn).unwrap();
        assert_eq!(cals.len(), 2);
        assert!(cals
            .iter()
            .any(|c| c.uuid == PERSONAL_CAL_UUID && !c.read_only));
        assert!(cals
            .iter()
            .any(|c| c.uuid == BIRTHDAYS_CAL_UUID && c.read_only));

        // Refuses write to Birthdays read-only calendar
        let bday_id = cals
            .iter()
            .find(|c| c.uuid == BIRTHDAYS_CAL_UUID)
            .unwrap()
            .id;
        let ro_err = save_event(
            conn,
            EventInput {
                id: None,
                calendar_id: bday_id,
                summary: "Nope".into(),
                description: None,
                location: None,
                start_utc: 1_750_000_000,
                end_utc: 1_750_003_600,
                tzid: None,
                is_all_day: false,
                rrule: None,
            },
            1_750_000_000,
        )
        .expect_err("must reject read-only calendar");
        assert!(ro_err.contains("read-only"));

        // Create event
        let t0 = 1_750_000_000;
        let eid = save_event(
            conn,
            EventInput {
                id: None,
                calendar_id: cal_id,
                summary: "Design Review".into(),
                description: None,
                location: Some("Room B".into()),
                start_utc: t0,
                end_utc: t0 + 3600,
                tzid: Some("America/New_York".into()),
                is_all_day: false,
                rrule: None,
            },
            t0,
        )
        .unwrap();

        // Inject X-CUSTOM-PROP in stored raw_ical, then update start_utc
        let raw: String = conn
            .query_row("SELECT raw_ical FROM events WHERE id = ?1", [eid], |r| {
                r.get(0)
            })
            .unwrap();
        let with_x = raw.replace("END:VEVENT", "X-CUSTOM-PROP:preserve-me\r\nEND:VEVENT");
        conn.execute(
            "UPDATE events SET raw_ical = ?2 WHERE id = ?1",
            params![eid, with_x],
        )
        .unwrap();

        let new_start = t0 + 7200;
        save_event(
            conn,
            EventInput {
                id: Some(eid),
                calendar_id: cal_id,
                summary: "Design Review Updated".into(),
                description: Some("Updated agenda".into()),
                location: Some("Room C".into()),
                start_utc: new_start,
                end_utc: new_start + 3600,
                tzid: Some("America/New_York".into()),
                is_all_day: false,
                rrule: None,
            },
            t0 + 100,
        )
        .unwrap();

        let raw_after: String = conn
            .query_row("SELECT raw_ical FROM events WHERE id = ?1", [eid], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(raw_after.contains("X-CUSTOM-PROP:preserve-me"));

        let occs = list_occurrences(conn, t0 - 100, new_start + 7200).unwrap();
        assert_eq!(occs.len(), 1);
        assert_eq!(
            occs[0].start_utc, new_start,
            "cache invalidation must return updated event start_utc"
        );
        assert_eq!(occs[0].summary, "Design Review Updated");

        delete_event(conn, eid).unwrap();
        assert!(list_occurrences(conn, t0 - 100, new_start + 7200)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn birthday_calendar_and_nl_preview_work_together() {
        let (_d, store, _blobs) = test_env();
        let conn = store.conn();
        ensure_default_calendars(conn).unwrap();

        save_contact(
            conn,
            ContactInput {
                id: None,
                display_name: "Sam Carter".into(),
                given_name: Some("Sam".into()),
                family_name: Some("Carter".into()),
                organization: None,
                title: None,
                birthday: Some("1990-08-14".into()),
                is_vip: false,
                emails: vec!["sam@example.org".into()],
                phones: vec![],
            },
        )
        .unwrap();

        // August 2026
        let aug_start = Date::new(2026, 8, 1)
            .unwrap()
            .at(0, 0, 0, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second();
        let aug_end = Date::new(2026, 8, 31)
            .unwrap()
            .at(23, 59, 59, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second();

        let occs = list_occurrences(conn, aug_start, aug_end).unwrap();
        assert_eq!(occs.len(), 1);
        assert_eq!(occs[0].summary, "Sam Carter's Birthday (36)");
        assert!(occs[0].read_only);
        assert_eq!(occs[0].age, Some(36));

        let ref_ts = Date::new(2026, 8, 10)
            .unwrap()
            .at(9, 0, 0, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second();
        let preview = parse_natural_event_preview(
            conn,
            "lunch with Sam Thursday 1pm at Blue Bottle",
            ref_ts,
            Some("UTC"),
        )
        .unwrap();
        assert_eq!(preview.attendees, vec!["sam@example.org".to_string()]);
        assert_eq!(preview.location.as_deref(), Some("Blue Bottle"));
    }

    #[test]
    fn imip_spoof_alignment_warning_and_rsvp_preserves_sequence() {
        let (_d, store, blobs) = test_env();
        let conn = store.conn();
        let now = 1_750_000_000;

        conn.execute(
            "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config, secret_handle, sync_policy, enabled, state, created_at, updated_at)
             VALUES (1, 'acc-1', 'Lucas', 'lucas@example.test', 'imap', '{}', 'sec-1', '{}', 1, '{}', ?1, ?1)",
            [now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO mailboxes (id, account_id, name, path, role, uid_validity)
             VALUES (1, 1, 'Sent', 'Sent', 'sent', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (id, account_id, subject, base_subject, sender_addr, sender_display, date_received, body_state, created_at, updated_at)
             VALUES (10, 1, 'Fake Invite', 'Fake Invite', 'spoof@evil.test', 'Evil', ?1, 'full', ?1, ?1)",
            [now],
        )
        .unwrap();

        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:imip-1\r\nSEQUENCE:3\r\nDTSTAMP:20260801T000000Z\r\nDTSTART:20260815T140000Z\r\nDTEND:20260815T150000Z\r\nORGANIZER:mailto:boss@company.test\r\nATTENDEE:mailto:lucas@example.test\r\nSUMMARY:Quarterly Review\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ics_hash = blobs.put(ics.as_bytes()).unwrap();
        conn.execute(
            "INSERT INTO message_parts (message_id, part_path, mime_type, size_bytes, blob_hash)
             VALUES (10, '2', 'text/calendar', ?1, ?2)",
            params![ics.len() as i64, ics_hash],
        )
        .unwrap();

        let card = message_imip(conn, &blobs, 10)
            .unwrap()
            .expect("imip present");
        assert!(
            !card.organizer_aligned,
            "spoofed ORGANIZER vs From must be flagged unaligned"
        );
        assert!(card.alignment_warning.is_some());

        let rsvp = respond_imip(conn, &blobs, 10, "ACCEPTED", now).unwrap();
        assert_eq!(rsvp.partstat, "ACCEPTED");
        assert!(rsvp.queued_op_id.is_some());

        let payload_bytes: Vec<u8> = conn
            .query_row(
                "SELECT payload FROM operations WHERE id = ?1",
                [rsvp.queued_op_id.unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        let payload_str = String::from_utf8_lossy(&payload_bytes);
        assert!(payload_str.contains("text/calendar; method=REPLY"));
        let stored_seq: i64 = conn
            .query_row(
                "SELECT sequence FROM events WHERE id = ?1",
                [rsvp.event_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored_seq, 3, "attendee RSVP must preserve SEQUENCE");
    }

    #[test]
    fn create_local_calendar_inserts_writable_visible_calendar() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = lm_store::Store::open(dir.path().join("store.db")).unwrap();
        let conn = store.conn();
        let created = create_local_calendar(conn, "Side Projects", "#FF9500").unwrap();
        assert_eq!(created.name, "Side Projects");
        assert_eq!(created.colour, "#FF9500");
        assert_eq!(created.kind, "local");
        assert!(!created.read_only);
        assert!(created.visible);

        let err = create_local_calendar(conn, "   ", "#FF9500");
        assert!(err.is_err());

        let fallback = create_local_calendar(conn, "Fallback", "not-a-color").unwrap();
        assert_eq!(fallback.colour, "#3478F6");
    }
}
