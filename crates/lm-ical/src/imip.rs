use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::parser::{escape_text, parse_calendar, Component, Event, Property};
use crate::tz::{format_ical_datetime, DateTimeValue};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImipMethod {
    Request,
    Reply,
    Cancel,
    Counter,
    Publish,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImipInvitation {
    pub method: ImipMethod,
    pub event: Event,
    pub organizer_aligned: bool,
    pub alignment_note: Option<String>,
}

fn extract_email(raw: &str) -> String {
    let trimmed = raw.trim();
    if let (Some(l), Some(r)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if l < r {
            return trimmed[l + 1..r].trim().to_ascii_lowercase();
        }
    }
    trimmed.to_ascii_lowercase()
}

pub fn parse_imip(
    raw_ical: &str,
    mail_from: Option<&str>,
    auth_results: Option<&str>,
) -> Result<ImipInvitation, String> {
    let cal = parse_calendar(raw_ical)?;
    let event = cal
        .events
        .into_iter()
        .next()
        .ok_or_else(|| "iMIP payload has no VEVENT".to_string())?;

    let method = match cal.method.as_deref() {
        Some("REQUEST") | None => ImipMethod::Request,
        Some("REPLY") => ImipMethod::Reply,
        Some("CANCEL") => ImipMethod::Cancel,
        Some("COUNTER") => ImipMethod::Counter,
        Some("PUBLISH") => ImipMethod::Publish,
        Some(other) => ImipMethod::Other(other.to_string()),
    };

    let (organizer_aligned, alignment_note) = check_alignment(&event, mail_from, auth_results);

    Ok(ImipInvitation {
        method,
        event,
        organizer_aligned,
        alignment_note,
    })
}

fn check_alignment(
    event: &Event,
    mail_from: Option<&str>,
    auth_results: Option<&str>,
) -> (bool, Option<String>) {
    if let Some(auth) = auth_results {
        let lower = auth.to_ascii_lowercase();
        if lower.contains("dkim=fail") || lower.contains("spf=fail") {
            return (
                false,
                Some("Sender authentication (DKIM/SPF) failed in Authentication-Results".into()),
            );
        }
    }

    let Some(ref org) = event.organizer else {
        return (
            false,
            Some("Invitation does not specify an ORGANIZER".into()),
        );
    };
    let org_addr = extract_email(&org.addr);
    let Some(from_raw) = mail_from.map(str::trim).filter(|s| !s.is_empty()) else {
        return (true, None);
    };
    let from_addr = extract_email(from_raw);
    if org_addr != from_addr {
        return (
            false,
            Some(format!(
                "ORGANIZER ({org_addr}) does not match sender From ({from_addr})"
            )),
        );
    }
    (true, None)
}

fn dt_property(name: &str, val: &DateTimeValue) -> Property {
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

/// Build an RFC 6047 `METHOD:REPLY` iCalendar payload containing ONLY the responding attendee
/// and preserving `orig.sequence` unchanged (per RFC 6047 / 05 §4.2).
pub fn build_rsvp_reply(
    orig: &Event,
    attendee_email: &str,
    attendee_name: Option<&str>,
    partstat: &str,
    dtstamp: Timestamp,
) -> String {
    let clean_stat = match partstat.trim().to_ascii_uppercase().as_str() {
        "ACCEPTED" => "ACCEPTED",
        "DECLINED" => "DECLINED",
        "TENTATIVE" => "TENTATIVE",
        _ => "NEEDS-ACTION",
    };

    let mut props = vec![
        Property {
            name: "UID".into(),
            params: Vec::new(),
            value: orig.uid.clone(),
        },
        Property {
            name: "SEQUENCE".into(),
            params: Vec::new(),
            value: orig.sequence.to_string(),
        },
        dt_property("DTSTAMP", &DateTimeValue::Utc(dtstamp)),
        dt_property("DTSTART", &orig.start),
    ];
    if let Some(ref end) = orig.end {
        props.push(dt_property("DTEND", end));
    }
    if let Some(ref summary) = orig.summary {
        props.push(Property {
            name: "SUMMARY".into(),
            params: Vec::new(),
            value: escape_text(summary),
        });
    }
    if let Some(ref org) = orig.organizer {
        let mut params = Vec::new();
        if let Some(ref cn) = org.name {
            params.push(("CN".into(), vec![cn.clone()]));
        }
        props.push(Property {
            name: "ORGANIZER".into(),
            params,
            value: format!("mailto:{}", org.addr),
        });
    }

    let mut att_params = vec![("PARTSTAT".into(), vec![clean_stat.to_string()])];
    if let Some(cn) = attendee_name.map(str::trim).filter(|s| !s.is_empty()) {
        att_params.push(("CN".into(), vec![cn.to_string()]));
    }
    props.push(Property {
        name: "ATTENDEE".into(),
        params: att_params,
        value: format!("mailto:{}", attendee_email.trim()),
    });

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
            Property {
                name: "METHOD".into(),
                params: Vec::new(),
                value: "REPLY".into(),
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
