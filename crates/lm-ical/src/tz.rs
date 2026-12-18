use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateTimeValue {
    AllDay(Date),
    Floating(DateTime),
    Utc(Timestamp),
    Zoned { dt: DateTime, tzid: String },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum DateTimeRepr {
    AllDay { value: String },
    Floating { value: String },
    Utc { epoch: i64 },
    Zoned { value: String, tzid: String },
}

impl Serialize for DateTimeValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let repr = match self {
            DateTimeValue::AllDay(d) => DateTimeRepr::AllDay {
                value: format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day()),
            },
            DateTimeValue::Floating(dt) => DateTimeRepr::Floating {
                value: format_ical_datetime(&DateTimeValue::Floating(*dt)),
            },
            DateTimeValue::Utc(ts) => DateTimeRepr::Utc {
                epoch: ts.as_second(),
            },
            DateTimeValue::Zoned { dt, tzid } => DateTimeRepr::Zoned {
                value: format_ical_datetime(&DateTimeValue::Floating(*dt)),
                tzid: tzid.clone(),
            },
        };
        repr.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DateTimeValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let repr = DateTimeRepr::deserialize(deserializer)?;
        match repr {
            DateTimeRepr::AllDay { value } => {
                let compact = value.replace('-', "");
                parse_ical_datetime(&compact, None, Some("DATE")).map_err(serde::de::Error::custom)
            }
            DateTimeRepr::Floating { value } => {
                parse_ical_datetime(&value, None, None).map_err(serde::de::Error::custom)
            }
            DateTimeRepr::Utc { epoch } => Timestamp::from_second(epoch)
                .map(DateTimeValue::Utc)
                .map_err(serde::de::Error::custom),
            DateTimeRepr::Zoned { value, tzid } => {
                parse_ical_datetime(&value, Some(&tzid), None).map_err(serde::de::Error::custom)
            }
        }
    }
}

impl DateTimeValue {
    pub fn is_all_day(&self) -> bool {
        matches!(self, DateTimeValue::AllDay(_))
    }

    pub fn is_floating(&self) -> bool {
        matches!(self, DateTimeValue::Floating(_))
    }

    pub fn tzid(&self) -> Option<&str> {
        match self {
            DateTimeValue::Zoned { tzid, .. } => Some(tzid.as_str()),
            _ => None,
        }
    }
}

const WINDOWS_TZ_ALIASES: &[(&str, &str)] = &[
    ("UTC", "UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("Eastern Standard Time", "America/New_York"),
    ("US Eastern Standard Time", "America/Indiana/Indianapolis"),
    ("Central Standard Time", "America/Chicago"),
    ("Canada Central Standard Time", "America/Regina"),
    ("Mountain Standard Time", "America/Denver"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("E. Europe Standard Time", "Europe/Bucharest"),
    ("FLE Standard Time", "Europe/Kyiv"),
    ("GTB Standard Time", "Europe/Athens"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("India Standard Time", "Asia/Kolkata"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("Arabian Standard Time", "Asia/Dubai"),
];

pub fn resolve_tz(tzid: &str) -> Option<TimeZone> {
    let clean = tzid.trim().trim_start_matches('/').trim_matches('"');
    if clean.is_empty() {
        return None;
    }
    if clean.eq_ignore_ascii_case("UTC") || clean.eq_ignore_ascii_case("Z") {
        return Some(TimeZone::UTC);
    }
    if let Ok(tz) = TimeZone::get(clean) {
        return Some(tz);
    }
    for &(win, iana) in WINDOWS_TZ_ALIASES {
        if clean.eq_ignore_ascii_case(win) {
            if let Ok(tz) = TimeZone::get(iana) {
                return Some(tz);
            }
        }
    }
    None
}

pub fn to_utc_timestamp(val: &DateTimeValue, default_tz: &TimeZone) -> Result<Timestamp, String> {
    match val {
        DateTimeValue::Utc(ts) => Ok(*ts),
        DateTimeValue::Zoned { dt, tzid } => {
            let tz = resolve_tz(tzid).unwrap_or_else(|| default_tz.clone());
            tz.to_ambiguous_zoned(*dt)
                .compatible()
                .map(|z| z.timestamp())
                .map_err(|e| format!("timezone conversion failed for {tzid}: {e}"))
        }
        DateTimeValue::Floating(dt) => default_tz
            .to_ambiguous_zoned(*dt)
            .compatible()
            .map(|z| z.timestamp())
            .map_err(|e| format!("floating datetime conversion failed: {e}")),
        DateTimeValue::AllDay(d) => {
            let dt = d.at(0, 0, 0, 0);
            default_tz
                .to_ambiguous_zoned(dt)
                .compatible()
                .map(|z| z.timestamp())
                .map_err(|e| format!("all-day date conversion failed: {e}"))
        }
    }
}

fn parse_yyyymmdd(s: &str) -> Option<Date> {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y: i16 = s[0..4].parse().ok()?;
    let m: i8 = s[4..6].parse().ok()?;
    let d: i8 = s[6..8].parse().ok()?;
    Date::new(y, m, d).ok()
}

fn parse_hhmmss(s: &str) -> Option<(i8, i8, i8)> {
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: i8 = s[0..2].parse().ok()?;
    let m: i8 = s[2..4].parse().ok()?;
    let sec: i8 = s[4..6].parse().ok()?;
    Some((h, m, sec))
}

pub fn parse_ical_datetime(
    raw: &str,
    tzid: Option<&str>,
    value_param: Option<&str>,
) -> Result<DateTimeValue, String> {
    let trimmed = raw.trim();
    if value_param.is_some_and(|v| v.eq_ignore_ascii_case("DATE")) || trimmed.len() == 8 {
        let d = parse_yyyymmdd(trimmed)
            .ok_or_else(|| format!("invalid RFC 5545 DATE value: {trimmed:?}"))?;
        return Ok(DateTimeValue::AllDay(d));
    }

    let (is_utc, core) = match trimmed
        .strip_suffix('Z')
        .or_else(|| trimmed.strip_suffix('z'))
    {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    let (date_part, time_part) = core
        .split_once('T')
        .or_else(|| core.split_once('t'))
        .ok_or_else(|| format!("invalid RFC 5545 DATE-TIME value: {trimmed:?}"))?;
    let d = parse_yyyymmdd(date_part)
        .ok_or_else(|| format!("invalid RFC 5545 date component: {trimmed:?}"))?;
    let (h, m, s) = parse_hhmmss(time_part)
        .ok_or_else(|| format!("invalid RFC 5545 time component: {trimmed:?}"))?;
    // Handle leap second `60` safely per RFC 5545 by clamping to `59`.
    let clamped_s = s.min(59);
    let dt = DateTime::new(d.year(), d.month(), d.day(), h, m, clamped_s, 0)
        .map_err(|e| format!("invalid calendar datetime {trimmed:?}: {e}"))?;

    if is_utc {
        let ts = TimeZone::UTC
            .to_ambiguous_zoned(dt)
            .compatible()
            .map_err(|e| e.to_string())?
            .timestamp();
        Ok(DateTimeValue::Utc(ts))
    } else if let Some(tz) = tzid.map(str::trim).filter(|t| !t.is_empty()) {
        Ok(DateTimeValue::Zoned {
            dt,
            tzid: tz.trim_matches('"').to_string(),
        })
    } else {
        Ok(DateTimeValue::Floating(dt))
    }
}

pub fn format_ical_datetime(val: &DateTimeValue) -> String {
    match val {
        DateTimeValue::AllDay(d) => format!("{:04}{:02}{:02}", d.year(), d.month(), d.day()),
        DateTimeValue::Floating(dt) | DateTimeValue::Zoned { dt, .. } => format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        ),
        DateTimeValue::Utc(ts) => {
            let z = ts.to_zoned(TimeZone::UTC);
            format!(
                "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
                z.year(),
                z.month(),
                z.day(),
                z.hour(),
                z.minute(),
                z.second()
            )
        }
    }
}

/// Parse an RFC 5545 DURATION (`[+|-]P[nW|nD][T[nH][nM][nS]]`) into signed seconds.
pub fn parse_duration(raw: &str) -> Option<i64> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let sign: i64 = if let Some(rest) = s.strip_prefix('-') {
        s = rest;
        -1
    } else if let Some(rest) = s.strip_prefix('+') {
        s = rest;
        1
    } else {
        1
    };
    s = s.strip_prefix('P')?;
    if s.is_empty() {
        return None;
    }

    let (date_part, time_part) = match s.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };

    let mut total: i64 = 0;
    let mut seen_any = false;

    let mut num_buf = String::new();
    for ch in date_part.chars() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
        } else {
            let n: i64 = num_buf.parse().ok()?;
            num_buf.clear();
            match ch {
                'W' => total = total.checked_add(n.checked_mul(7 * 86_400)?)?,
                'D' => total = total.checked_add(n.checked_mul(86_400)?)?,
                _ => return None,
            }
            seen_any = true;
        }
    }
    if !num_buf.is_empty() {
        return None;
    }

    if let Some(t) = time_part {
        if t.is_empty() {
            return None;
        }
        for ch in t.chars() {
            if ch.is_ascii_digit() {
                num_buf.push(ch);
            } else {
                let n: i64 = num_buf.parse().ok()?;
                num_buf.clear();
                match ch {
                    'H' => total = total.checked_add(n.checked_mul(3_600)?)?,
                    'M' => total = total.checked_add(n.checked_mul(60)?)?,
                    'S' => total = total.checked_add(n)?,
                    _ => return None,
                }
                seen_any = true;
            }
        }
        if !num_buf.is_empty() {
            return None;
        }
    }

    if !seen_any {
        return None;
    }
    total.checked_mul(sign)
}
