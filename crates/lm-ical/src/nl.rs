use jiff::civil::{Date, DateTime, Time, Weekday as JiffWeekday};
use jiff::Span;
use serde::{Deserialize, Serialize};

use crate::tz::DateTimeValue;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedNaturalEvent {
    pub title: String,
    pub start: DateTimeValue,
    pub end: DateTimeValue,
    pub all_day: bool,
    pub location: Option<String>,
    pub attendees: Vec<String>,
    pub rrule: Option<String>,
    pub alert_offset_secs: Option<i64>,
}

fn parse_weekday_name(tok: &str) -> Option<(JiffWeekday, &'static str)> {
    match tok.to_ascii_lowercase().as_str() {
        "mon" | "monday" => Some((JiffWeekday::Monday, "MO")),
        "tue" | "tues" | "tuesday" => Some((JiffWeekday::Tuesday, "TU")),
        "wed" | "wednesday" => Some((JiffWeekday::Wednesday, "WE")),
        "thu" | "thur" | "thurs" | "thursday" => Some((JiffWeekday::Thursday, "TH")),
        "fri" | "friday" => Some((JiffWeekday::Friday, "FR")),
        "sat" | "saturday" => Some((JiffWeekday::Saturday, "SA")),
        "sun" | "sunday" => Some((JiffWeekday::Sunday, "SU")),
        _ => None,
    }
}

fn parse_month_name(tok: &str) -> Option<i8> {
    match tok.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

fn jiff_wd_mon0(w: JiffWeekday) -> i64 {
    match w {
        JiffWeekday::Monday => 0,
        JiffWeekday::Tuesday => 1,
        JiffWeekday::Wednesday => 2,
        JiffWeekday::Thursday => 3,
        JiffWeekday::Friday => 4,
        JiffWeekday::Saturday => 5,
        JiffWeekday::Sunday => 6,
    }
}

fn next_weekday_on_or_after(base: Date, target: JiffWeekday, strictly_next_week: bool) -> Date {
    let cur = jiff_wd_mon0(base.weekday());
    let tgt = jiff_wd_mon0(target);
    let mut delta = (tgt - cur).rem_euclid(7);
    if strictly_next_week && delta == 0 {
        delta = 7;
    } else if strictly_next_week && tgt <= cur {
        // "next Tuesday" when today is Friday already wraps into next week (`delta` > 0).
    }
    base.checked_add(Span::new().days(delta)).unwrap_or(base)
}

fn parse_time_token(tok: &str) -> Option<(Time, bool)> {
    let s = tok.trim().to_ascii_lowercase();
    if s == "noon" {
        return Some((Time::new(12, 0, 0, 0).ok()?, true));
    }
    if s == "midnight" {
        return Some((Time::new(0, 0, 0, 0).ok()?, true));
    }
    let (digits_part, ampm): (&str, Option<bool>) = if let Some(r) = s.strip_suffix("am") {
        (r, Some(false))
    } else if let Some(r) = s.strip_suffix("pm") {
        (r, Some(true))
    } else {
        (s.as_str(), None)
    };

    if digits_part.is_empty() {
        return None;
    }

    let (h_raw, m_raw, explicit_delim) = if let Some((h, m)) = digits_part.split_once(':') {
        (h.parse::<i8>().ok()?, m.parse::<i8>().ok()?, true)
    } else {
        // Avoid interpreting bare numbers like "45" as times.
        ampm?;
        (digits_part.parse::<i8>().ok()?, 0i8, false)
    };
    let _ = explicit_delim;
    if !(0..=23).contains(&h_raw) || !(0..=59).contains(&m_raw) {
        return None;
    }
    let hour = match ampm {
        Some(true) if h_raw == 12 => 12,
        Some(true) if (1..=11).contains(&h_raw) => h_raw + 12,
        Some(true) => return None,
        Some(false) if h_raw == 12 => 0,
        Some(false) if (1..=11).contains(&h_raw) => h_raw,
        Some(false) => return None,
        None => h_raw,
    };
    Some((Time::new(hour, m_raw, 0, 0).ok()?, ampm.is_some()))
}

fn strip_trailing_punct(tok: &str) -> &str {
    tok.trim_end_matches([',', ';', '.'])
}

/// Deterministic natural-language event parser (FR-5.5).
/// Returns `None` when no date, recurrence, or time cue is present.
pub fn parse_natural_event(input: &str, reference: DateTime) -> Option<ParsedNaturalEvent> {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    let mut used = vec![false; tokens.len()];
    let mut rrule: Option<String> = None;
    let mut date: Option<Date> = None;
    let mut start_time: Option<Time> = None;
    let mut end_time: Option<Time> = None;
    let mut duration_mins: Option<i64> = None;
    let mut alert_offset_secs: Option<i64> = None;
    let mut location: Option<String> = None;
    let mut attendees: Vec<String> = Vec::new();

    let ref_date = reference.date();
    let lower: Vec<String> = tokens
        .iter()
        .map(|t| strip_trailing_punct(t).to_ascii_lowercase())
        .collect();

    // 1. Alert: "alert 1 hour before" / "remind me 10 min before"
    let mut i = 0;
    while i < tokens.len() {
        if lower[i] == "alert" || lower[i] == "remind" {
            let mut k = i + 1;
            if k < tokens.len() && lower[k] == "me" {
                k += 1;
            }
            if k + 2 < tokens.len() {
                if let Ok(num) = lower[k].parse::<i64>() {
                    let unit = lower[k + 1].as_str();
                    let mult = if matches!(unit, "h" | "hr" | "hrs" | "hour" | "hours") {
                        Some(3600)
                    } else if matches!(unit, "m" | "min" | "mins" | "minute" | "minutes") {
                        Some(60)
                    } else {
                        None
                    };
                    if let Some(m) = mult {
                        if k + 2 < tokens.len() && lower[k + 2] == "before" {
                            alert_offset_secs = Some(-num * m);
                            used[i..=k + 2].fill(true);
                            i = k + 3;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }

    // 2. Duration: "for 45 minutes" / "for 2h"
    i = 0;
    while i < tokens.len() {
        if !used[i] && lower[i] == "for" && i + 1 < tokens.len() {
            let next = lower[i + 1].as_str();
            if let Some(n_str) = next.strip_suffix('h') {
                if let Ok(h) = n_str.parse::<i64>() {
                    duration_mins = Some(h * 60);
                    used[i] = true;
                    used[i + 1] = true;
                    i += 2;
                    continue;
                }
            } else if let Some(n_str) = next.strip_suffix('m') {
                if let Ok(m) = n_str.parse::<i64>() {
                    duration_mins = Some(m);
                    used[i] = true;
                    used[i + 1] = true;
                    i += 2;
                    continue;
                }
            } else if i + 2 < tokens.len() {
                if let Ok(num) = next.parse::<i64>() {
                    let unit = lower[i + 2].as_str();
                    if matches!(unit, "m" | "min" | "mins" | "minute" | "minutes") {
                        duration_mins = Some(num);
                        used[i] = true;
                        used[i + 1] = true;
                        used[i + 2] = true;
                        i += 3;
                        continue;
                    } else if matches!(unit, "h" | "hr" | "hrs" | "hour" | "hours") {
                        duration_mins = Some(num * 60);
                        used[i] = true;
                        used[i + 1] = true;
                        used[i + 2] = true;
                        i += 3;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    // 3. Recurrence: "every day" / "every weekday" / "every other Tuesday" / "every Monday" / "monthly on the 3rd"
    i = 0;
    while i < tokens.len() {
        if !used[i] && lower[i] == "every" && i + 1 < tokens.len() {
            if lower[i + 1] == "day" {
                rrule = Some("FREQ=DAILY".into());
                used[i] = true;
                used[i + 1] = true;
                break;
            } else if lower[i + 1] == "weekday" || lower[i + 1] == "weekdays" {
                rrule = Some("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".into());
                used[i] = true;
                used[i + 1] = true;
                date = Some(next_weekday_on_or_after(
                    ref_date,
                    JiffWeekday::Monday,
                    false,
                ));
                break;
            } else if lower[i + 1] == "other" && i + 2 < tokens.len() {
                if let Some((wd, code)) = parse_weekday_name(&lower[i + 2]) {
                    rrule = Some(format!("FREQ=WEEKLY;INTERVAL=2;BYDAY={code}"));
                    date = Some(next_weekday_on_or_after(ref_date, wd, false));
                    used[i] = true;
                    used[i + 1] = true;
                    used[i + 2] = true;
                    break;
                }
            } else if let Some((wd, code)) = parse_weekday_name(&lower[i + 1]) {
                rrule = Some(format!("FREQ=WEEKLY;BYDAY={code}"));
                date = Some(next_weekday_on_or_after(ref_date, wd, false));
                used[i] = true;
                used[i + 1] = true;
                break;
            }
        } else if !used[i]
            && lower[i] == "monthly"
            && i + 3 < tokens.len()
            && lower[i + 1] == "on"
            && lower[i + 2] == "the"
        {
            let ord = lower[i + 3].trim_end_matches(|c: char| c.is_ascii_alphabetic());
            if let Ok(dom) = ord.parse::<i8>() {
                if (1..=31).contains(&dom) {
                    rrule = Some(format!("FREQ=MONTHLY;BYMONTHDAY={dom}"));
                    used[i] = true;
                    used[i + 1] = true;
                    used[i + 2] = true;
                    used[i + 3] = true;
                    break;
                }
            }
        }
        i += 1;
    }

    // 4. Date expressions
    i = 0;
    while i < tokens.len() && date.is_none() {
        if used[i] {
            i += 1;
            continue;
        }
        let w = lower[i].as_str();
        if w == "today" {
            date = Some(ref_date);
            used[i] = true;
            break;
        }
        if w == "tomorrow" {
            date = ref_date.checked_add(Span::new().days(1)).ok();
            used[i] = true;
            break;
        }
        if w == "in" && i + 2 < tokens.len() && matches!(lower[i + 2].as_str(), "day" | "days") {
            if let Ok(n) = lower[i + 1].parse::<i64>() {
                date = ref_date.checked_add(Span::new().days(n)).ok();
                used[i] = true;
                used[i + 1] = true;
                used[i + 2] = true;
                break;
            }
        }
        if w == "next" && i + 1 < tokens.len() {
            if let Some((wd, _)) = parse_weekday_name(&lower[i + 1]) {
                date = Some(next_weekday_on_or_after(ref_date, wd, true));
                used[i] = true;
                used[i + 1] = true;
                break;
            }
        }
        if let Some((wd, _)) = parse_weekday_name(w) {
            date = Some(next_weekday_on_or_after(ref_date, wd, false));
            used[i] = true;
            break;
        }
        // YYYY-MM-DD
        if w.len() == 10 && w.as_bytes()[4] == b'-' && w.as_bytes()[7] == b'-' {
            if let (Ok(y), Ok(m), Ok(d)) = (
                w[0..4].parse::<i16>(),
                w[5..7].parse::<i8>(),
                w[8..10].parse::<i8>(),
            ) {
                if let Ok(parsed_d) = Date::new(y, m, d) {
                    date = Some(parsed_d);
                    used[i] = true;
                    break;
                }
            }
        }
        // "14 Aug" or "Aug 14"
        if i + 1 < tokens.len() && !used[i + 1] {
            if let (Ok(d), Some(m)) = (w.parse::<i8>(), parse_month_name(&lower[i + 1])) {
                if let Ok(parsed_d) = Date::new(ref_date.year(), m, d) {
                    date = Some(parsed_d);
                    used[i] = true;
                    used[i + 1] = true;
                    break;
                }
            }
            if let (Some(m), Ok(d)) = (parse_month_name(w), lower[i + 1].parse::<i8>()) {
                if let Ok(parsed_d) = Date::new(ref_date.year(), m, d) {
                    date = Some(parsed_d);
                    used[i] = true;
                    used[i + 1] = true;
                    break;
                }
            }
        }
        i += 1;
    }

    // 5. Time or time range: "9:30-9:45", "1pm", "3pm-4pm", "noon"
    i = 0;
    while i < tokens.len() {
        if used[i] {
            i += 1;
            continue;
        }
        let w = lower[i].as_str();
        if let Some((a, b)) = w.split_once('-') {
            if let (Some((t1, _)), Some((t2, _))) = (parse_time_token(a), parse_time_token(b)) {
                start_time = Some(t1);
                end_time = Some(t2);
                used[i] = true;
                break;
            }
        }
        if let Some((t, _)) = parse_time_token(w) {
            start_time = Some(t);
            used[i] = true;
            if i + 2 < tokens.len() && lower[i + 1] == "-" {
                if let Some((t2, _)) = parse_time_token(&lower[i + 2]) {
                    end_time = Some(t2);
                    used[i + 1] = true;
                    used[i + 2] = true;
                }
            }
            break;
        }
        i += 1;
    }

    if date.is_none() && rrule.is_none() && start_time.is_none() {
        return None;
    }

    // 6. Location: "at <place...>" over remaining unused contiguous tokens
    i = 0;
    while i < tokens.len() {
        if !used[i] && lower[i] == "at" && i + 1 < tokens.len() && !used[i + 1] {
            let mut parts = Vec::new();
            used[i] = true;
            let mut k = i + 1;
            while k < tokens.len() && !used[k] && lower[k] != "with" {
                parts.push(strip_trailing_punct(tokens[k]));
                used[k] = true;
                k += 1;
            }
            if !parts.is_empty() {
                location = Some(parts.join(" "));
            }
            break;
        }
        i += 1;
    }

    // 7. Attendee: "with <Name>" (unused capitalized or next word)
    i = 0;
    while i < tokens.len() {
        if !used[i] && lower[i] == "with" && i + 1 < tokens.len() && !used[i + 1] {
            used[i] = true;
            let cand = strip_trailing_punct(tokens[i + 1]);
            if !cand.is_empty() {
                attendees.push(cand.to_string());
                used[i + 1] = true;
            }
            break;
        }
        i += 1;
    }

    let title_parts: Vec<&str> = tokens
        .iter()
        .enumerate()
        .filter(|(idx, _)| !used[*idx])
        .map(|(_, t)| strip_trailing_punct(t))
        .filter(|t| !t.is_empty())
        .collect();
    let title = if title_parts.is_empty() {
        input.trim().to_string()
    } else {
        title_parts.join(" ")
    };

    let target_date = date.unwrap_or(ref_date);
    let (start, end, all_day) = match start_time {
        None => {
            let next_day = target_date
                .checked_add(Span::new().days(1))
                .unwrap_or(target_date);
            (
                DateTimeValue::AllDay(target_date),
                DateTimeValue::AllDay(next_day),
                true,
            )
        }
        Some(st) => {
            let start_dt = target_date.at(st.hour(), st.minute(), st.second(), 0);
            let end_dt = if let Some(et) = end_time {
                let candidate = target_date.at(et.hour(), et.minute(), et.second(), 0);
                if candidate <= start_dt {
                    target_date
                        .checked_add(Span::new().days(1))
                        .unwrap_or(target_date)
                        .at(et.hour(), et.minute(), et.second(), 0)
                } else {
                    candidate
                }
            } else {
                let mins = duration_mins.unwrap_or(60);
                start_dt
                    .checked_add(Span::new().minutes(mins))
                    .unwrap_or(start_dt)
            };
            (
                DateTimeValue::Floating(start_dt),
                DateTimeValue::Floating(end_dt),
                false,
            )
        }
    };

    Some(ParsedNaturalEvent {
        title,
        start,
        end,
        all_day,
        location,
        attendees,
        rrule,
        alert_offset_secs,
    })
}
