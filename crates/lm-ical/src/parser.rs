use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::tz::{
    format_ical_datetime, parse_duration, parse_ical_datetime, to_utc_timestamp, DateTimeValue,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Property {
    pub name: String,
    pub params: Vec<(String, Vec<String>)>,
    pub value: String,
}

impl Property {
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .and_then(|(_, vals)| vals.first().map(String::as_str))
    }

    pub fn to_ical_line(&self) -> String {
        let mut out = self.name.to_ascii_uppercase();
        for (k, vals) in &self.params {
            out.push(';');
            out.push_str(&k.to_ascii_uppercase());
            out.push('=');
            for (idx, v) in vals.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if v.contains([':', ';', ',']) {
                    out.push('"');
                    out.push_str(v);
                    out.push('"');
                } else {
                    out.push_str(v);
                }
            }
        }
        out.push(':');
        out.push_str(&self.value);
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    pub name: String,
    pub properties: Vec<Property>,
    pub children: Vec<Component>,
}

impl Component {
    pub fn prop(&self, name: &str) -> Option<&Property> {
        self.properties
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    pub fn props(&self, name: &str) -> Vec<&Property> {
        self.properties
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case(name))
            .collect()
    }

    pub fn to_ical(&self) -> String {
        let mut lines = Vec::new();
        write_component_lines(self, &mut lines);
        let mut out = String::new();
        for line in lines {
            out.push_str(&fold_line(&line));
            out.push_str("\r\n");
        }
        out
    }
}

fn write_component_lines(comp: &Component, out: &mut Vec<String>) {
    let upper = comp.name.to_ascii_uppercase();
    out.push(format!("BEGIN:{upper}"));
    for p in &comp.properties {
        out.push(p.to_ical_line());
    }
    for child in &comp.children {
        write_component_lines(child, out);
    }
    out.push(format!("END:{upper}"));
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub addr: String,
    pub name: Option<String>,
    pub role: Option<String>,
    pub partstat: Option<String>,
    pub rsvp: bool,
    pub cutype: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Organizer {
    pub addr: String,
    pub name: Option<String>,
    pub sent_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alarm {
    pub action: String,
    pub trigger_offset_secs: Option<i64>,
    pub trigger_absolute_utc: Option<i64>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub uid: String,
    pub recurrence_id: Option<DateTimeValue>,
    pub recurrence_this_and_future: bool,
    pub sequence: i64,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub url: Option<String>,
    pub status: Option<String>,
    pub transparency: Option<String>,
    pub classification: Option<String>,
    pub start: DateTimeValue,
    pub end: Option<DateTimeValue>,
    pub duration_secs: Option<i64>,
    pub rrule: Option<String>,
    pub rdates: Vec<DateTimeValue>,
    pub exdates: Vec<DateTimeValue>,
    pub organizer: Option<Organizer>,
    pub attendees: Vec<Attendee>,
    pub alarms: Vec<Alarm>,
    pub raw_component: Component,
}

impl Event {
    pub fn effective_duration_secs(&self, default_tz: &TimeZone) -> Result<i64, String> {
        if let Some(d) = self.duration_secs {
            return Ok(d.max(0));
        }
        let start_ts = to_utc_timestamp(&self.start, default_tz)?;
        if let Some(ref end) = self.end {
            let end_ts = to_utc_timestamp(end, default_tz)?;
            return Ok((end_ts.as_second() - start_ts.as_second()).max(0));
        }
        // RFC 5545 §3.6.1 defaults: 1 day for VALUE=DATE, 0 seconds for DATE-TIME.
        Ok(if self.start.is_all_day() { 86_400 } else { 0 })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calendar {
    pub method: Option<String>,
    pub prodid: Option<String>,
    pub events: Vec<Event>,
    pub timezones: Vec<Component>,
    pub raw: Component,
    pub quirks: Vec<String>,
}

impl Calendar {
    pub fn to_ical(&self) -> String {
        self.raw.to_ical()
    }
}

/// Unfold RFC 5545 continuation lines (`CRLF SP`, `CRLF HTAB`, or bare `LF SP`/`LF HTAB`).
pub fn unfold_lines(input: &str) -> Vec<String> {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    for raw in normalized.split('\n') {
        if let Some(rest) = raw.strip_prefix(' ').or_else(|| raw.strip_prefix('\t')) {
            if let Some(last) = lines.last_mut() {
                last.push_str(rest);
                continue;
            }
        }
        lines.push(raw.to_string());
    }
    lines
}

/// Fold a single logical content line at 75 octets with `\r\n `, preserving UTF-8 boundaries.
pub fn fold_line(line: &str) -> String {
    if line.len() <= 75 {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + line.len() / 32);
    let mut cur_bytes = 0usize;
    let mut limit = 75usize;
    for ch in line.chars() {
        let len = ch.len_utf8();
        if cur_bytes + len > limit && cur_bytes > 0 {
            out.push_str("\r\n ");
            cur_bytes = 1; // leading SP counts toward the 75-octet limit
            limit = 75;
        }
        out.push(ch);
        cur_bytes += len;
    }
    out
}

pub fn unescape_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(',') => out.push(','),
                Some(';') => out.push(';'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn escape_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let normalized = raw.replace("\r\n", "\n");
    for c in normalized.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            other => out.push(other),
        }
    }
    out
}

fn split_unquoted_params(head: &str) -> Vec<(String, Vec<String>)> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in head.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            ';' if !in_quotes => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }

    let mut out = Vec::new();
    for seg in parts {
        let Some((k, v)) = seg.split_once('=') else {
            continue;
        };
        let mut vals = Vec::new();
        let mut vcur = String::new();
        let mut q = false;
        for ch in v.chars() {
            match ch {
                '"' => q = !q,
                ',' if !q => {
                    vals.push(std::mem::take(&mut vcur));
                }
                _ => vcur.push(ch),
            }
        }
        vals.push(vcur);
        out.push((k.trim().to_ascii_uppercase(), vals));
    }
    out
}

pub fn parse_property(line: &str) -> Option<Property> {
    let mut in_quotes = false;
    let mut colon_idx = None;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon_idx = Some(idx);
                break;
            }
            _ => {}
        }
    }
    let idx = colon_idx?;
    let head = &line[..idx];
    let value = &line[idx + 1..];
    let (name, params) = match head.split_once(';') {
        Some((n, rest)) => (n.trim().to_ascii_uppercase(), split_unquoted_params(rest)),
        None => (head.trim().to_ascii_uppercase(), Vec::new()),
    };
    if name.is_empty() {
        return None;
    }
    Some(Property {
        name,
        params,
        value: value.to_string(),
    })
}

fn parse_components(lines: &[String], quirks: &mut Vec<String>) -> Vec<Component> {
    let mut stack: Vec<Component> = Vec::new();
    let mut roots: Vec<Component> = Vec::new();

    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let Some(prop) = parse_property(line) else {
            quirks.push(format!("unparseable line skipped: {line}"));
            continue;
        };
        if prop.name == "BEGIN" {
            let cname = prop.value.trim().to_ascii_uppercase();
            stack.push(Component {
                name: cname,
                properties: Vec::new(),
                children: Vec::new(),
            });
        } else if prop.name == "END" {
            let cname = prop.value.trim().to_ascii_uppercase();
            if let Some(done) = stack.pop() {
                if done.name != cname {
                    quirks.push(format!(
                        "mismatched END:{cname} (expected END:{})",
                        done.name
                    ));
                }
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(done);
                } else {
                    roots.push(done);
                }
            } else {
                quirks.push(format!("unexpected END:{cname}"));
            }
        } else if let Some(top) = stack.last_mut() {
            top.properties.push(prop);
        }
    }

    while let Some(unclosed) = stack.pop() {
        quirks.push(format!("unclosed component BEGIN:{}", unclosed.name));
        if let Some(parent) = stack.last_mut() {
            parent.children.push(unclosed);
        } else {
            roots.push(unclosed);
        }
    }
    roots
}

fn strip_mailto(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    trimmed
        .strip_prefix("mailto:")
        .or_else(|| trimmed.strip_prefix("MAILTO:"))
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn parse_event_component(comp: &Component, quirks: &mut Vec<String>) -> Option<Event> {
    let uid = comp
        .prop("UID")
        .map(|p| p.value.trim().to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            quirks.push("VEVENT missing UID".into());
            String::new()
        });

    let dtstart_prop = match comp.prop("DTSTART") {
        Some(p) => p,
        None => {
            quirks.push(format!("VEVENT {uid:?} missing DTSTART"));
            return None;
        }
    };
    let start = match parse_ical_datetime(
        &dtstart_prop.value,
        dtstart_prop.param("TZID"),
        dtstart_prop.param("VALUE"),
    ) {
        Ok(dt) => dt,
        Err(e) => {
            quirks.push(format!("VEVENT {uid:?} bad DTSTART: {e}"));
            return None;
        }
    };

    let end = comp.prop("DTEND").and_then(|p| {
        match parse_ical_datetime(&p.value, p.param("TZID"), p.param("VALUE")) {
            Ok(dt) => Some(dt),
            Err(e) => {
                quirks.push(format!("VEVENT {uid:?} bad DTEND: {e}"));
                None
            }
        }
    });

    let duration_secs = comp.prop("DURATION").and_then(|p| {
        let d = parse_duration(&p.value);
        if d.is_none() {
            quirks.push(format!("VEVENT {uid:?} bad DURATION: {:?}", p.value));
        }
        d
    });

    let mut recurrence_id = None;
    let mut recurrence_this_and_future = false;
    if let Some(p) = comp.prop("RECURRENCE-ID") {
        match parse_ical_datetime(&p.value, p.param("TZID"), p.param("VALUE")) {
            Ok(dt) => {
                recurrence_id = Some(dt);
                recurrence_this_and_future = p
                    .param("RANGE")
                    .is_some_and(|r| r.eq_ignore_ascii_case("THISANDFUTURE"));
            }
            Err(e) => quirks.push(format!("VEVENT {uid:?} bad RECURRENCE-ID: {e}")),
        }
    }

    let mut rdates = Vec::new();
    for p in comp.props("RDATE") {
        let tzid = p.param("TZID");
        let val_param = p.param("VALUE");
        for tok in p.value.split(',') {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                continue;
            }
            let dt_str = trimmed.split('/').next().unwrap_or(trimmed);
            match parse_ical_datetime(dt_str, tzid, val_param) {
                Ok(dt) => rdates.push(dt),
                Err(e) => quirks.push(format!("VEVENT {uid:?} bad RDATE: {e}")),
            }
        }
    }

    let mut exdates = Vec::new();
    for p in comp.props("EXDATE") {
        let tzid = p.param("TZID");
        let val_param = p.param("VALUE");
        for tok in p.value.split(',') {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                continue;
            }
            match parse_ical_datetime(trimmed, tzid, val_param) {
                Ok(dt) => exdates.push(dt),
                Err(e) => quirks.push(format!("VEVENT {uid:?} bad EXDATE: {e}")),
            }
        }
    }

    let organizer = comp.prop("ORGANIZER").map(|p| Organizer {
        addr: strip_mailto(&p.value),
        name: p.param("CN").map(unescape_text),
        sent_by: p.param("SENT-BY").map(strip_mailto),
    });

    let attendees = comp
        .props("ATTENDEE")
        .into_iter()
        .map(|p| Attendee {
            addr: strip_mailto(&p.value),
            name: p.param("CN").map(unescape_text),
            role: p.param("ROLE").map(ToOwned::to_owned),
            partstat: p.param("PARTSTAT").map(ToOwned::to_owned),
            rsvp: p
                .param("RSVP")
                .is_some_and(|v| v.eq_ignore_ascii_case("TRUE")),
            cutype: p.param("CUTYPE").map(ToOwned::to_owned),
        })
        .collect();

    let alarms = comp
        .children
        .iter()
        .filter(|c| c.name == "VALARM")
        .map(|c| {
            let action = c
                .prop("ACTION")
                .map(|p| p.value.trim().to_ascii_uppercase())
                .unwrap_or_else(|| "DISPLAY".into());
            let mut offset = None;
            let mut abs_utc = None;
            if let Some(t) = c.prop("TRIGGER") {
                if t.param("VALUE")
                    .is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME"))
                {
                    if let Ok(DateTimeValue::Utc(ts)) =
                        parse_ical_datetime(&t.value, None, Some("DATE-TIME"))
                    {
                        abs_utc = Some(ts.as_second());
                    }
                } else {
                    offset = parse_duration(&t.value);
                }
            }
            let description = c.prop("DESCRIPTION").map(|p| unescape_text(&p.value));
            Alarm {
                action,
                trigger_offset_secs: offset,
                trigger_absolute_utc: abs_utc,
                description,
            }
        })
        .collect();

    let sequence = comp
        .prop("SEQUENCE")
        .and_then(|p| p.value.trim().parse::<i64>().ok())
        .unwrap_or(0);

    Some(Event {
        uid,
        recurrence_id,
        recurrence_this_and_future,
        sequence,
        summary: comp.prop("SUMMARY").map(|p| unescape_text(&p.value)),
        description: comp.prop("DESCRIPTION").map(|p| unescape_text(&p.value)),
        location: comp.prop("LOCATION").map(|p| unescape_text(&p.value)),
        url: comp.prop("URL").map(|p| p.value.trim().to_string()),
        status: comp
            .prop("STATUS")
            .map(|p| p.value.trim().to_ascii_uppercase()),
        transparency: comp
            .prop("TRANSP")
            .map(|p| p.value.trim().to_ascii_uppercase()),
        classification: comp
            .prop("CLASS")
            .map(|p| p.value.trim().to_ascii_uppercase()),
        start,
        end,
        duration_secs,
        rrule: comp.prop("RRULE").map(|p| p.value.trim().to_string()),
        rdates,
        exdates,
        organizer,
        attendees,
        alarms,
        raw_component: comp.clone(),
    })
}

pub fn parse_calendar(input: &str) -> Result<Calendar, String> {
    let lines = unfold_lines(input);
    let mut quirks = Vec::new();
    let comps = parse_components(&lines, &mut quirks);
    let root = comps
        .into_iter()
        .find(|c| c.name == "VCALENDAR")
        .ok_or_else(|| "missing VCALENDAR component".to_string())?;

    let method = root
        .prop("METHOD")
        .map(|p| p.value.trim().to_ascii_uppercase());
    let prodid = root.prop("PRODID").map(|p| unescape_text(&p.value));
    let timezones = root
        .children
        .iter()
        .filter(|c| c.name == "VTIMEZONE")
        .cloned()
        .collect();
    let events = root
        .children
        .iter()
        .filter(|c| c.name == "VEVENT")
        .filter_map(|c| parse_event_component(c, &mut quirks))
        .collect();

    Ok(Calendar {
        method,
        prodid,
        events,
        timezones,
        raw: root,
        quirks,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn build_simple_event_ics(
    uid: &str,
    summary: &str,
    start: &DateTimeValue,
    end: &DateTimeValue,
    dtstamp: jiff::Timestamp,
    location: Option<&str>,
    description: Option<&str>,
    rrule: Option<&str>,
) -> String {
    let dt_prop = |name: &str, val: &DateTimeValue| {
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
    };

    let mut props = vec![
        Property {
            name: "UID".into(),
            params: Vec::new(),
            value: uid.to_string(),
        },
        dt_prop("DTSTAMP", &DateTimeValue::Utc(dtstamp)),
        dt_prop("DTSTART", start),
        dt_prop("DTEND", end),
        Property {
            name: "SUMMARY".into(),
            params: Vec::new(),
            value: escape_text(summary),
        },
    ];
    if let Some(loc) = location.filter(|s| !s.trim().is_empty()) {
        props.push(Property {
            name: "LOCATION".into(),
            params: Vec::new(),
            value: escape_text(loc),
        });
    }
    if let Some(desc) = description.filter(|s| !s.trim().is_empty()) {
        props.push(Property {
            name: "DESCRIPTION".into(),
            params: Vec::new(),
            value: escape_text(desc),
        });
    }
    if let Some(rr) = rrule.filter(|s| !s.trim().is_empty()) {
        props.push(Property {
            name: "RRULE".into(),
            params: Vec::new(),
            value: rr.trim().to_string(),
        });
    }

    let cal = Component {
        name: "VCALENDAR".into(),
        properties: vec![
            Property {
                name: "VERSION".into(),
                params: Vec::new(),
                value: "2.0".into(),
            },
            Property {
                name: "PRODID".into(),
                params: Vec::new(),
                value: "-//Lamb Mail//NONSGML lm-ical//EN".into(),
            },
        ],
        children: vec![Component {
            name: "VEVENT".into(),
            properties: props,
            children: Vec::new(),
        }],
    };
    cal.to_ical()
}
