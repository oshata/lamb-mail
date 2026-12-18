use std::collections::BTreeMap;
use std::fmt;

use jiff::civil::{Date, DateTime, Weekday as JiffWeekday};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Span, Timestamp};
use serde::{Deserialize, Serialize};

use crate::parser::Event;
use crate::tz::{parse_ical_datetime, resolve_tz, to_utc_timestamp, DateTimeValue};

pub const MAX_INSTANCES: usize = 10_000;
const MAX_EMPTY_PERIODS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Freq {
    Secondly,
    Minutely,
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Weekday {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "MO" => Some(Weekday::Mon),
            "TU" => Some(Weekday::Tue),
            "WE" => Some(Weekday::Wed),
            "TH" => Some(Weekday::Thu),
            "FR" => Some(Weekday::Fri),
            "SA" => Some(Weekday::Sat),
            "SU" => Some(Weekday::Sun),
            _ => None,
        }
    }

    pub fn from_date(d: Date) -> Self {
        match d.weekday() {
            JiffWeekday::Monday => Weekday::Mon,
            JiffWeekday::Tuesday => Weekday::Tue,
            JiffWeekday::Wednesday => Weekday::Wed,
            JiffWeekday::Thursday => Weekday::Thu,
            JiffWeekday::Friday => Weekday::Fri,
            JiffWeekday::Saturday => Weekday::Sat,
            JiffWeekday::Sunday => Weekday::Sun,
        }
    }

    fn mon0(self) -> i32 {
        match self {
            Weekday::Mon => 0,
            Weekday::Tue => 1,
            Weekday::Wed => 2,
            Weekday::Thu => 3,
            Weekday::Fri => 4,
            Weekday::Sat => 5,
            Weekday::Sun => 6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByDay {
    pub ordinal: Option<i16>,
    pub weekday: Weekday,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RRule {
    pub freq: Freq,
    pub interval: u32,
    pub count: Option<u32>,
    pub until: Option<DateTimeValue>,
    pub bysecond: Vec<u8>,
    pub byminute: Vec<u8>,
    pub byhour: Vec<u8>,
    pub byday: Vec<ByDay>,
    pub bymonthday: Vec<i8>,
    pub byyearday: Vec<i16>,
    pub byweekno: Vec<i8>,
    pub bymonth: Vec<u8>,
    pub bysetpos: Vec<i32>,
    pub wkst: Weekday,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RRuleError(pub String);

impl fmt::Display for RRuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RRuleError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Occurrence {
    pub uid: String,
    pub start_utc: i64,
    pub end_utc: i64,
    pub summary: Option<String>,
    pub location: Option<String>,
    pub status: Option<String>,
    pub is_all_day: bool,
    pub is_floating: bool,
    pub tzid: Option<String>,
    pub is_override: bool,
}

fn parse_byday(tok: &str) -> Result<ByDay, RRuleError> {
    let s = tok.trim();
    if s.len() < 2 {
        return Err(RRuleError(format!("invalid BYDAY token: {tok:?}")));
    }
    let (ord_str, wd_str) = s.split_at(s.len() - 2);
    let weekday = Weekday::parse(wd_str)
        .ok_or_else(|| RRuleError(format!("invalid BYDAY weekday: {tok:?}")))?;
    let ordinal = if ord_str.is_empty() {
        None
    } else {
        let ord: i16 = ord_str
            .parse()
            .map_err(|_| RRuleError(format!("invalid BYDAY ordinal: {tok:?}")))?;
        if ord == 0 || ord.unsigned_abs() > 53 {
            return Err(RRuleError(format!("BYDAY ordinal out of range: {tok:?}")));
        }
        Some(ord)
    };
    Ok(ByDay { ordinal, weekday })
}

pub fn parse_rrule(raw: &str) -> Result<RRule, RRuleError> {
    let trimmed = raw.trim().strip_prefix("RRULE:").unwrap_or(raw.trim());
    if trimmed.is_empty() {
        return Err(RRuleError("empty RRULE".into()));
    }

    let mut freq: Option<Freq> = None;
    let mut interval: u32 = 1;
    let mut count: Option<u32> = None;
    let mut until: Option<DateTimeValue> = None;
    let mut bysecond = Vec::new();
    let mut byminute = Vec::new();
    let mut byhour = Vec::new();
    let mut byday = Vec::new();
    let mut bymonthday = Vec::new();
    let mut byyearday = Vec::new();
    let mut byweekno = Vec::new();
    let mut bymonth = Vec::new();
    let mut bysetpos = Vec::new();
    let mut wkst = Weekday::Mon;

    for part in trimmed.split(';') {
        if part.trim().is_empty() {
            continue;
        }
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| RRuleError(format!("RRULE part missing '=': {part:?}")))?;
        let key = k.trim().to_ascii_uppercase();
        let val = v.trim();
        match key.as_str() {
            "FREQ" => {
                freq = Some(match val.to_ascii_uppercase().as_str() {
                    "SECONDLY" => Freq::Secondly,
                    "MINUTELY" => Freq::Minutely,
                    "HOURLY" => Freq::Hourly,
                    "DAILY" => Freq::Daily,
                    "WEEKLY" => Freq::Weekly,
                    "MONTHLY" => Freq::Monthly,
                    "YEARLY" => Freq::Yearly,
                    _ => return Err(RRuleError(format!("unsupported FREQ: {val:?}"))),
                });
            }
            "INTERVAL" => {
                let n: i64 = val
                    .parse()
                    .map_err(|_| RRuleError(format!("invalid INTERVAL: {val:?}")))?;
                if n <= 0 {
                    return Err(RRuleError(format!("INTERVAL must be >= 1, got {n}")));
                }
                interval = n as u32;
            }
            "COUNT" => {
                let n: i64 = val
                    .parse()
                    .map_err(|_| RRuleError(format!("invalid COUNT: {val:?}")))?;
                if n <= 0 {
                    return Err(RRuleError(format!("COUNT must be >= 1, got {n}")));
                }
                count = Some(n as u32);
            }
            "UNTIL" => {
                until = Some(
                    parse_ical_datetime(val, None, None)
                        .map_err(|e| RRuleError(format!("invalid UNTIL {val:?}: {e}")))?,
                );
            }
            "BYSECOND" => {
                for tok in val.split(',') {
                    let n: u8 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYSECOND: {tok:?}")))?;
                    if n > 59 {
                        return Err(RRuleError(format!("BYSECOND out of range: {n}")));
                    }
                    bysecond.push(n);
                }
            }
            "BYMINUTE" => {
                for tok in val.split(',') {
                    let n: u8 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYMINUTE: {tok:?}")))?;
                    if n > 59 {
                        return Err(RRuleError(format!("BYMINUTE out of range: {n}")));
                    }
                    byminute.push(n);
                }
            }
            "BYHOUR" => {
                for tok in val.split(',') {
                    let n: u8 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYHOUR: {tok:?}")))?;
                    if n > 23 {
                        return Err(RRuleError(format!("BYHOUR out of range: {n}")));
                    }
                    byhour.push(n);
                }
            }
            "BYDAY" => {
                for tok in val.split(',') {
                    byday.push(parse_byday(tok)?);
                }
            }
            "BYMONTHDAY" => {
                for tok in val.split(',') {
                    let n: i16 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYMONTHDAY: {tok:?}")))?;
                    if n == 0 || !(-31..=31).contains(&n) {
                        return Err(RRuleError(format!("BYMONTHDAY out of range: {n}")));
                    }
                    bymonthday.push(n as i8);
                }
            }
            "BYYEARDAY" => {
                for tok in val.split(',') {
                    let n: i16 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYYEARDAY: {tok:?}")))?;
                    if n == 0 || !(-366..=366).contains(&n) {
                        return Err(RRuleError(format!("BYYEARDAY out of range: {n}")));
                    }
                    byyearday.push(n);
                }
            }
            "BYWEEKNO" => {
                for tok in val.split(',') {
                    let n: i16 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYWEEKNO: {tok:?}")))?;
                    if n == 0 || !(-53..=53).contains(&n) {
                        return Err(RRuleError(format!("BYWEEKNO out of range: {n}")));
                    }
                    byweekno.push(n as i8);
                }
            }
            "BYMONTH" => {
                for tok in val.split(',') {
                    let n: u8 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYMONTH: {tok:?}")))?;
                    if !(1..=12).contains(&n) {
                        return Err(RRuleError(format!("BYMONTH out of range: {n}")));
                    }
                    bymonth.push(n);
                }
            }
            "BYSETPOS" => {
                for tok in val.split(',') {
                    let n: i32 = tok
                        .trim()
                        .parse()
                        .map_err(|_| RRuleError(format!("invalid BYSETPOS: {tok:?}")))?;
                    if n == 0 || !(-366..=366).contains(&n) {
                        return Err(RRuleError(format!("BYSETPOS out of range: {n}")));
                    }
                    bysetpos.push(n);
                }
            }
            "WKST" => {
                wkst = Weekday::parse(&val.to_ascii_uppercase())
                    .ok_or_else(|| RRuleError(format!("invalid WKST: {val:?}")))?;
            }
            other => {
                return Err(RRuleError(format!("unknown RRULE key: {other:?}")));
            }
        }
    }

    let freq = freq.ok_or_else(|| RRuleError("RRULE missing FREQ".into()))?;
    if count.is_some() && until.is_some() {
        return Err(RRuleError(
            "RRULE cannot specify both COUNT and UNTIL".into(),
        ));
    }
    if !bysetpos.is_empty()
        && bysecond.is_empty()
        && byminute.is_empty()
        && byhour.is_empty()
        && byday.is_empty()
        && bymonthday.is_empty()
        && byyearday.is_empty()
        && byweekno.is_empty()
        && bymonth.is_empty()
    {
        return Err(RRuleError(
            "BYSETPOS requires at least one other BY* rule part".into(),
        ));
    }

    Ok(RRule {
        freq,
        interval,
        count,
        until,
        bysecond,
        byminute,
        byhour,
        byday,
        bymonthday,
        byyearday,
        byweekno,
        bymonth,
        bysetpos,
        wkst,
    })
}

fn days_in_month(year: i16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn is_leap_year(year: i16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_year(year: i16) -> i16 {
    if is_leap_year(year) {
        366
    } else {
        365
    }
}

fn add_days(d: Date, n: i64) -> Option<Date> {
    d.checked_add(Span::new().days(n)).ok()
}

fn resolve_monthday_in_month(year: i16, month: u8, mday: i8) -> Option<Date> {
    let dim = days_in_month(year, month) as i8;
    let day = if mday > 0 { mday } else { dim + 1 + mday };
    if day >= 1 && day <= dim {
        Date::new(year, month as i8, day).ok()
    } else {
        None
    }
}

fn matches_byday_list(d: Date, byday: &[ByDay]) -> bool {
    let wd = Weekday::from_date(d);
    byday.iter().any(|b| b.weekday == wd)
}

fn expand_byday_in_month(year: i16, month: u8, byday: &[ByDay]) -> Vec<Date> {
    let dim = days_in_month(year, month);
    let mut all_dates = Vec::with_capacity(dim as usize);
    for day in 1..=dim {
        if let Ok(d) = Date::new(year, month as i8, day as i8) {
            all_dates.push(d);
        }
    }
    let mut out = Vec::new();
    for spec in byday {
        let matching: Vec<Date> = all_dates
            .iter()
            .copied()
            .filter(|d| Weekday::from_date(*d) == spec.weekday)
            .collect();
        match spec.ordinal {
            None => out.extend(matching),
            Some(ord) if ord > 0 => {
                if let Some(&d) = matching.get((ord - 1) as usize) {
                    out.push(d);
                }
            }
            Some(ord) => {
                let back = ord.unsigned_abs() as usize;
                if back <= matching.len() {
                    out.push(matching[matching.len() - back]);
                }
            }
        }
    }
    out
}

fn expand_byday_in_year(year: i16, byday: &[ByDay]) -> Vec<Date> {
    let diy = days_in_year(year);
    let jan1 = match Date::new(year, 1, 1) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    let mut all_dates = Vec::with_capacity(diy as usize);
    for offset in 0..diy {
        if let Some(d) = add_days(jan1, i64::from(offset)) {
            all_dates.push(d);
        }
    }
    let mut out = Vec::new();
    for spec in byday {
        let matching: Vec<Date> = all_dates
            .iter()
            .copied()
            .filter(|d| Weekday::from_date(*d) == spec.weekday)
            .collect();
        match spec.ordinal {
            None => out.extend(matching),
            Some(ord) if ord > 0 => {
                if let Some(&d) = matching.get((ord - 1) as usize) {
                    out.push(d);
                }
            }
            Some(ord) => {
                let back = ord.unsigned_abs() as usize;
                if back <= matching.len() {
                    out.push(matching[matching.len() - back]);
                }
            }
        }
    }
    out
}

fn week1_start_of_year(year: i16, wkst: Weekday) -> Option<Date> {
    let jan1 = Date::new(year, 1, 1).ok()?;
    let jan1_wd = Weekday::from_date(jan1).mon0();
    let offset_to_wkst = (jan1_wd - wkst.mon0()).rem_euclid(7);
    let week_start = add_days(jan1, -i64::from(offset_to_wkst))?;
    // Number of days from Jan 1 inside that first candidate week: 7 - offset_to_wkst.
    // RFC 5545 §3.3.10: week 1 is the first week with >= 4 days in the new year.
    let days_in_new_year = 7 - offset_to_wkst;
    if days_in_new_year >= 4 {
        Some(week_start)
    } else {
        add_days(week_start, 7)
    }
}

fn weeks_in_year(year: i16, wkst: Weekday) -> Option<(Date, i8)> {
    let w1 = week1_start_of_year(year, wkst)?;
    let next_w1 = week1_start_of_year(year + 1, wkst)?;
    let diff = w1.until(next_w1).ok()?.get_days();
    Some((w1, (diff / 7) as i8))
}

fn filter_bymonth_and_bymonthday(dates: Vec<Date>, rule: &RRule) -> Vec<Date> {
    dates
        .into_iter()
        .filter(|d| {
            if !rule.bymonth.is_empty() && !rule.bymonth.contains(&(d.month() as u8)) {
                return false;
            }
            if !rule.bymonthday.is_empty() {
                let dim = days_in_month(d.year(), d.month() as u8) as i8;
                let day = d.day();
                let matches_md = rule.bymonthday.iter().any(|&md| {
                    let resolved = if md > 0 { md } else { dim + 1 + md };
                    day == resolved
                });
                if !matches_md {
                    return false;
                }
            }
            true
        })
        .collect()
}

fn expand_times_for_dates(mut dates: Vec<Date>, base_dt: DateTime, rule: &RRule) -> Vec<DateTime> {
    dates.sort();
    dates.dedup();
    let mut hours: Vec<i8> = if rule.byhour.is_empty() {
        vec![base_dt.hour()]
    } else {
        rule.byhour.iter().map(|&h| h as i8).collect()
    };
    let mut minutes: Vec<i8> = if rule.byminute.is_empty() {
        vec![base_dt.minute()]
    } else {
        rule.byminute.iter().map(|&m| m as i8).collect()
    };
    let mut seconds: Vec<i8> = if rule.bysecond.is_empty() {
        vec![base_dt.second()]
    } else {
        rule.bysecond.iter().map(|&s| s as i8).collect()
    };
    hours.sort();
    hours.dedup();
    minutes.sort();
    minutes.dedup();
    seconds.sort();
    seconds.dedup();

    let mut out = Vec::new();
    for d in dates {
        for &h in &hours {
            for &m in &minutes {
                for &s in &seconds {
                    if let Ok(dt) = DateTime::new(d.year(), d.month(), d.day(), h, m, s, 0) {
                        out.push(dt);
                    }
                }
            }
        }
    }
    apply_bysetpos(out, &rule.bysetpos)
}

fn apply_bysetpos(mut items: Vec<DateTime>, bysetpos: &[i32]) -> Vec<DateTime> {
    items.sort();
    items.dedup();
    if bysetpos.is_empty() || items.is_empty() {
        return items;
    }
    let len = items.len() as i32;
    let mut selected = Vec::new();
    for &pos in bysetpos {
        let idx = if pos > 0 { pos - 1 } else { len + pos };
        if idx >= 0 && idx < len {
            selected.push(items[idx as usize]);
        }
    }
    selected.sort();
    selected.dedup();
    selected
}

fn yearly_candidates(year: i16, start_dt: DateTime, rule: &RRule) -> Vec<DateTime> {
    let dates = if !rule.byweekno.is_empty() {
        let Some((w1, num_weeks)) = weeks_in_year(year, rule.wkst) else {
            return Vec::new();
        };
        let mut wd_dates = Vec::new();
        for &wn in &rule.byweekno {
            let resolved = if wn > 0 { wn } else { num_weeks + 1 + wn };
            if resolved < 1 || resolved > num_weeks {
                continue;
            }
            if let Some(ws) = add_days(w1, i64::from(resolved - 1) * 7) {
                for off in 0..7 {
                    if let Some(d) = add_days(ws, off) {
                        wd_dates.push(d);
                    }
                }
            }
        }
        let filtered = if !rule.byday.is_empty() {
            wd_dates
                .into_iter()
                .filter(|d| matches_byday_list(*d, &rule.byday))
                .collect()
        } else {
            let start_wd = Weekday::from_date(start_dt.date());
            wd_dates
                .into_iter()
                .filter(|d| Weekday::from_date(*d) == start_wd)
                .collect()
        };
        filter_bymonth_and_bymonthday(filtered, rule)
    } else if !rule.byyearday.is_empty() {
        let diy = days_in_year(year);
        let Some(jan1) = Date::new(year, 1, 1).ok() else {
            return Vec::new();
        };
        let mut yd_dates = Vec::new();
        for &yd in &rule.byyearday {
            let resolved = if yd > 0 { yd } else { diy + 1 + yd };
            if resolved >= 1 && resolved <= diy {
                if let Some(d) = add_days(jan1, i64::from(resolved - 1)) {
                    yd_dates.push(d);
                }
            }
        }
        let mut filtered = filter_bymonth_and_bymonthday(yd_dates, rule);
        if !rule.byday.is_empty() {
            filtered.retain(|d| matches_byday_list(*d, &rule.byday));
        }
        filtered
    } else if !rule.bymonth.is_empty() {
        let mut months = rule.bymonth.clone();
        months.sort();
        months.dedup();
        let mut md_dates = Vec::new();
        for m in months {
            if !rule.byday.is_empty() && !rule.bymonthday.is_empty() {
                let mut candidates = Vec::new();
                for &md in &rule.bymonthday {
                    if let Some(d) = resolve_monthday_in_month(year, m, md) {
                        candidates.push(d);
                    }
                }
                let byday_dates = expand_byday_in_month(year, m, &rule.byday);
                for d in candidates {
                    if byday_dates.contains(&d) {
                        md_dates.push(d);
                    }
                }
            } else if !rule.byday.is_empty() {
                md_dates.extend(expand_byday_in_month(year, m, &rule.byday));
            } else if !rule.bymonthday.is_empty() {
                for &md in &rule.bymonthday {
                    if let Some(d) = resolve_monthday_in_month(year, m, md) {
                        md_dates.push(d);
                    }
                }
            } else if let Ok(d) = Date::new(year, m as i8, start_dt.day()) {
                md_dates.push(d);
            }
        }
        md_dates
    } else if !rule.byday.is_empty() {
        let mut dates = expand_byday_in_year(year, &rule.byday);
        if !rule.bymonthday.is_empty() {
            dates = filter_bymonth_and_bymonthday(dates, rule);
        }
        dates
    } else if !rule.bymonthday.is_empty() {
        let mut dates = Vec::new();
        for &md in &rule.bymonthday {
            if let Some(d) = resolve_monthday_in_month(year, start_dt.month() as u8, md) {
                dates.push(d);
            }
        }
        dates
    } else {
        Date::new(year, start_dt.month(), start_dt.day())
            .into_iter()
            .collect()
    };

    expand_times_for_dates(dates, start_dt, rule)
}

fn monthly_candidates(year: i16, month: u8, start_dt: DateTime, rule: &RRule) -> Vec<DateTime> {
    if !rule.bymonth.is_empty() && !rule.bymonth.contains(&month) {
        return Vec::new();
    }
    let dates = if !rule.byday.is_empty() && !rule.bymonthday.is_empty() {
        let mut md_dates = Vec::new();
        for &md in &rule.bymonthday {
            if let Some(d) = resolve_monthday_in_month(year, month, md) {
                md_dates.push(d);
            }
        }
        let bd_dates = expand_byday_in_month(year, month, &rule.byday);
        md_dates
            .into_iter()
            .filter(|d| bd_dates.contains(d))
            .collect()
    } else if !rule.byday.is_empty() {
        expand_byday_in_month(year, month, &rule.byday)
    } else if !rule.bymonthday.is_empty() {
        rule.bymonthday
            .iter()
            .filter_map(|&md| resolve_monthday_in_month(year, month, md))
            .collect()
    } else {
        Date::new(year, month as i8, start_dt.day())
            .into_iter()
            .collect()
    };

    expand_times_for_dates(dates, start_dt, rule)
}

fn weekly_candidates(week_start: Date, start_dt: DateTime, rule: &RRule) -> Vec<DateTime> {
    let mut dates = Vec::new();
    for off in 0..7 {
        if let Some(d) = add_days(week_start, off) {
            dates.push(d);
        }
    }
    let filtered_wd: Vec<Date> = if !rule.byday.is_empty() {
        dates
            .into_iter()
            .filter(|d| matches_byday_list(*d, &rule.byday))
            .collect()
    } else {
        let target_wd = Weekday::from_date(start_dt.date());
        dates
            .into_iter()
            .filter(|d| Weekday::from_date(*d) == target_wd)
            .collect()
    };
    let filtered = filter_bymonth_and_bymonthday(filtered_wd, rule);
    expand_times_for_dates(filtered, start_dt, rule)
}

fn daily_candidates(day: Date, start_dt: DateTime, rule: &RRule) -> Vec<DateTime> {
    let mut dates = filter_bymonth_and_bymonthday(vec![day], rule);
    if !rule.byday.is_empty() {
        dates.retain(|d| matches_byday_list(*d, &rule.byday));
    }
    expand_times_for_dates(dates, start_dt, rule)
}

fn matches_subday_filters(
    dt: DateTime,
    rule: &RRule,
    check_hour: bool,
    check_min: bool,
    check_sec: bool,
) -> bool {
    if !rule.bymonth.is_empty() && !rule.bymonth.contains(&(dt.month() as u8)) {
        return false;
    }
    if !rule.bymonthday.is_empty() {
        let dim = days_in_month(dt.year(), dt.month() as u8) as i8;
        let matches_md = rule.bymonthday.iter().any(|&md| {
            let resolved = if md > 0 { md } else { dim + 1 + md };
            dt.day() == resolved
        });
        if !matches_md {
            return false;
        }
    }
    if !rule.byday.is_empty() && !matches_byday_list(dt.date(), &rule.byday) {
        return false;
    }
    if check_hour && !rule.byhour.is_empty() && !rule.byhour.contains(&(dt.hour() as u8)) {
        return false;
    }
    if check_min && !rule.byminute.is_empty() && !rule.byminute.contains(&(dt.minute() as u8)) {
        return false;
    }
    if check_sec && !rule.bysecond.is_empty() && !rule.bysecond.contains(&(dt.second() as u8)) {
        return false;
    }
    true
}

fn local_dt_of(val: &DateTimeValue, default_tz: &TimeZone) -> (DateTime, TimeZone) {
    match val {
        DateTimeValue::AllDay(d) => (d.at(0, 0, 0, 0), default_tz.clone()),
        DateTimeValue::Floating(dt) => (*dt, default_tz.clone()),
        DateTimeValue::Utc(ts) => (ts.to_zoned(TimeZone::UTC).datetime(), TimeZone::UTC),
        DateTimeValue::Zoned { dt, tzid } => {
            let tz = resolve_tz(tzid).unwrap_or_else(|| default_tz.clone());
            (*dt, tz)
        }
    }
}

fn dt_to_utc(
    dt: DateTime,
    event_tz: &TimeZone,
    is_utc_mode: bool,
) -> Result<Timestamp, RRuleError> {
    let tz = if is_utc_mode {
        &TimeZone::UTC
    } else {
        event_tz
    };
    tz.to_ambiguous_zoned(dt)
        .compatible()
        .map(|z| z.timestamp())
        .map_err(|e| RRuleError(e.to_string()))
}

fn until_cutoff_ts(until: &DateTimeValue, event_tz: &TimeZone) -> Result<Timestamp, RRuleError> {
    match until {
        DateTimeValue::AllDay(d) => {
            let dt = d.at(23, 59, 59, 0);
            event_tz
                .to_ambiguous_zoned(dt)
                .compatible()
                .map(|z| z.timestamp())
                .map_err(|e| RRuleError(e.to_string()))
        }
        other => to_utc_timestamp(other, event_tz).map_err(RRuleError),
    }
}

fn expand_rrule_timestamps(
    start: &DateTimeValue,
    rule: &RRule,
    window_end: Timestamp,
    display_tz: &TimeZone,
) -> Result<Vec<i64>, RRuleError> {
    let (start_dt, event_tz) = local_dt_of(start, display_tz);
    let start_ts = to_utc_timestamp(start, display_tz).map_err(RRuleError)?;
    let is_utc_mode = matches!(start, DateTimeValue::Utc(_));
    let until_ts = match &rule.until {
        Some(u) => Some(until_cutoff_ts(u, &event_tz)?),
        None => None,
    };

    // Guard upper timestamp bound when stopping unbounded or UNTIL rules beyond window.
    let hard_end_ts = match until_ts {
        Some(u) if u < window_end => u,
        _ => window_end,
    };

    let mut out = Vec::new();
    let mut emitted_count: u32 = 0;
    let mut empty_periods: usize = 0;

    let accept_candidate =
        |cand_dt: DateTime, cand_ts: Timestamp, out: &mut Vec<i64>, emitted: &mut u32| -> bool {
            if cand_ts < start_ts && cand_dt < start_dt {
                return true;
            }
            if let Some(u) = until_ts {
                if cand_ts > u {
                    return false;
                }
            }
            if let Some(c) = rule.count {
                if *emitted >= c {
                    return false;
                }
            } else if cand_ts > hard_end_ts {
                return false;
            }
            if out.len() >= MAX_INSTANCES {
                return false;
            }
            *emitted += 1;
            out.push(cand_ts.as_second());
            true
        };

    match rule.freq {
        Freq::Yearly => {
            let mut year = start_dt.year();
            loop {
                let Some(period_floor) = Date::new(year, 1, 1)
                    .ok()
                    .and_then(|d| d.at(0, 0, 0, 0).checked_sub(Span::new().days(8)).ok())
                    .and_then(|dt| dt_to_utc(dt, &event_tz, is_utc_mode).ok())
                else {
                    break;
                };
                if period_floor > hard_end_ts {
                    break;
                }
                let candidates = yearly_candidates(year, start_dt, rule);
                if candidates.is_empty() {
                    empty_periods += 1;
                    if empty_periods > MAX_EMPTY_PERIODS {
                        break;
                    }
                } else {
                    empty_periods = 0;
                    for dt in candidates {
                        let ts = dt_to_utc(dt, &event_tz, is_utc_mode)?;
                        if !accept_candidate(dt, ts, &mut out, &mut emitted_count) {
                            return Ok(out);
                        }
                    }
                }
                match year.checked_add(rule.interval as i16) {
                    Some(y) if y <= 9999 => year = y,
                    _ => break,
                }
            }
        }
        Freq::Monthly => {
            let mut total_months: i32 =
                i32::from(start_dt.year()) * 12 + i32::from(start_dt.month() - 1);
            loop {
                let year_i32 = total_months.div_euclid(12);
                if year_i32 > 9999 {
                    break;
                }
                let year = year_i32 as i16;
                let month = (total_months.rem_euclid(12) + 1) as u8;
                let Some(period_floor) = Date::new(year, month as i8, 1)
                    .ok()
                    .and_then(|d| d.at(0, 0, 0, 0).checked_sub(Span::new().days(1)).ok())
                    .and_then(|dt| dt_to_utc(dt, &event_tz, is_utc_mode).ok())
                else {
                    break;
                };
                if period_floor > hard_end_ts {
                    break;
                }
                let candidates = monthly_candidates(year, month, start_dt, rule);
                if candidates.is_empty() {
                    empty_periods += 1;
                    if empty_periods > MAX_EMPTY_PERIODS {
                        break;
                    }
                } else {
                    empty_periods = 0;
                    for dt in candidates {
                        let ts = dt_to_utc(dt, &event_tz, is_utc_mode)?;
                        if !accept_candidate(dt, ts, &mut out, &mut emitted_count) {
                            return Ok(out);
                        }
                    }
                }
                match total_months.checked_add(rule.interval as i32) {
                    Some(next_m) => total_months = next_m,
                    None => break,
                }
            }
        }
        Freq::Weekly => {
            let offset_back =
                (Weekday::from_date(start_dt.date()).mon0() - rule.wkst.mon0()).rem_euclid(7);
            let mut week_start = add_days(start_dt.date(), -i64::from(offset_back))
                .ok_or_else(|| RRuleError("week start date overflow".into()))?;
            loop {
                let period_floor = dt_to_utc(week_start.at(0, 0, 0, 0), &event_tz, is_utc_mode)?;
                if period_floor > hard_end_ts + SignedDuration::from_hours(48) {
                    break;
                }
                let candidates = weekly_candidates(week_start, start_dt, rule);
                if candidates.is_empty() {
                    empty_periods += 1;
                    if empty_periods > MAX_EMPTY_PERIODS {
                        break;
                    }
                } else {
                    empty_periods = 0;
                    for dt in candidates {
                        let ts = dt_to_utc(dt, &event_tz, is_utc_mode)?;
                        if !accept_candidate(dt, ts, &mut out, &mut emitted_count) {
                            return Ok(out);
                        }
                    }
                }
                match add_days(week_start, i64::from(rule.interval) * 7) {
                    Some(next) => week_start = next,
                    None => break,
                }
            }
        }
        Freq::Daily => {
            let mut day = start_dt.date();
            loop {
                let period_floor = dt_to_utc(day.at(0, 0, 0, 0), &event_tz, is_utc_mode)?;
                if period_floor > hard_end_ts + SignedDuration::from_hours(24) {
                    break;
                }
                let candidates = daily_candidates(day, start_dt, rule);
                if candidates.is_empty() {
                    empty_periods += 1;
                    if empty_periods > MAX_EMPTY_PERIODS {
                        break;
                    }
                } else {
                    empty_periods = 0;
                    for dt in candidates {
                        let ts = dt_to_utc(dt, &event_tz, is_utc_mode)?;
                        if !accept_candidate(dt, ts, &mut out, &mut emitted_count) {
                            return Ok(out);
                        }
                    }
                }
                match add_days(day, i64::from(rule.interval)) {
                    Some(next) => day = next,
                    None => break,
                }
            }
        }
        Freq::Hourly | Freq::Minutely | Freq::Secondly => {
            let step = match rule.freq {
                Freq::Hourly => SignedDuration::from_hours(i64::from(rule.interval)),
                Freq::Minutely => SignedDuration::from_mins(i64::from(rule.interval)),
                Freq::Secondly => SignedDuration::from_secs(i64::from(rule.interval)),
                _ => unreachable!(),
            };
            let mut cur_ts = start_ts;
            loop {
                if let Some(u) = until_ts {
                    if cur_ts > u {
                        break;
                    }
                }
                if let Some(c) = rule.count {
                    if emitted_count >= c {
                        break;
                    }
                } else if cur_ts > hard_end_ts {
                    break;
                }
                if out.len() >= MAX_INSTANCES {
                    break;
                }
                let tz = if is_utc_mode {
                    &TimeZone::UTC
                } else {
                    &event_tz
                };
                let cur_dt = cur_ts.to_zoned(tz.clone()).datetime();
                if matches_subday_filters(
                    cur_dt,
                    rule,
                    true,
                    !matches!(rule.freq, Freq::Hourly),
                    matches!(rule.freq, Freq::Secondly),
                ) {
                    emitted_count += 1;
                    out.push(cur_ts.as_second());
                    empty_periods = 0;
                } else {
                    empty_periods += 1;
                    if empty_periods > MAX_EMPTY_PERIODS {
                        break;
                    }
                }
                cur_ts += step;
            }
        }
    }

    Ok(out)
}

pub fn expand_event(
    master: &Event,
    overrides: &[Event],
    window_start: Timestamp,
    window_end: Timestamp,
    display_tz: &TimeZone,
) -> Result<Vec<Occurrence>, RRuleError> {
    if window_end < window_start {
        return Ok(Vec::new());
    }

    let event_tz = master
        .start
        .tzid()
        .and_then(resolve_tz)
        .unwrap_or_else(|| display_tz.clone());
    let master_dur = master
        .effective_duration_secs(&event_tz)
        .map_err(RRuleError)?;
    let start_ts = to_utc_timestamp(&master.start, &event_tz).map_err(RRuleError)?;

    let mut instances: BTreeMap<i64, Occurrence> = BTreeMap::new();
    let make_occ = |ev: &Event, s_utc: i64, dur: i64, is_override: bool| Occurrence {
        uid: ev.uid.clone(),
        start_utc: s_utc,
        end_utc: s_utc + dur,
        summary: ev.summary.clone(),
        location: ev.location.clone(),
        status: ev.status.clone(),
        is_all_day: ev.start.is_all_day(),
        is_floating: ev.start.is_floating(),
        tzid: ev.start.tzid().map(ToOwned::to_owned),
        is_override,
    };

    if let Some(ref rrule_str) = master.rrule {
        let parsed = parse_rrule(rrule_str)?;
        // Search slightly past window_end to ensure events starting right up to window_end are kept,
        // and note expand_rrule_timestamps stops at `window_end` when unbounded.
        for ts in expand_rrule_timestamps(&master.start, &parsed, window_end, &event_tz)? {
            instances.insert(ts, make_occ(master, ts, master_dur, false));
        }
    } else {
        instances.insert(
            start_ts.as_second(),
            make_occ(master, start_ts.as_second(), master_dur, false),
        );
    }

    for rdate in &master.rdates {
        let rts = to_utc_timestamp(rdate, &event_tz)
            .map_err(RRuleError)?
            .as_second();
        instances
            .entry(rts)
            .or_insert_with(|| make_occ(master, rts, master_dur, false));
    }

    for exdate in &master.exdates {
        let ex_ts = to_utc_timestamp(exdate, &event_tz)
            .map_err(RRuleError)?
            .as_second();
        if exdate.is_all_day() || master.start.is_all_day() {
            let ex_d = Timestamp::from_second(ex_ts)
                .map_err(|e| RRuleError(e.to_string()))?
                .to_zoned(event_tz.clone())
                .date();
            instances.retain(|&k, _| {
                Timestamp::from_second(k)
                    .map(|ts| ts.to_zoned(event_tz.clone()).date() != ex_d)
                    .unwrap_or(true)
            });
        } else {
            instances.remove(&ex_ts);
        }
    }

    // Apply RECURRENCE-ID overrides in chronological order.
    let mut matching_overrides: Vec<&Event> = overrides
        .iter()
        .filter(|o| o.uid == master.uid && o.recurrence_id.is_some())
        .collect();
    matching_overrides.sort_by_key(|o| {
        o.recurrence_id
            .as_ref()
            .and_then(|r| to_utc_timestamp(r, &event_tz).ok())
            .map(|t| t.as_second())
            .unwrap_or(0)
    });

    for ov in matching_overrides {
        let Some(ref rec_id) = ov.recurrence_id else {
            continue;
        };
        let rec_ts = to_utc_timestamp(rec_id, &event_tz)
            .map_err(RRuleError)?
            .as_second();
        if ov.recurrence_this_and_future {
            instances.retain(|&k, _| k < rec_ts);
        } else {
            instances.remove(&rec_ts);
        }

        if !ov
            .status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
        {
            let ov_tz = ov
                .start
                .tzid()
                .and_then(resolve_tz)
                .unwrap_or_else(|| event_tz.clone());
            let ov_start = to_utc_timestamp(&ov.start, &ov_tz)
                .map_err(RRuleError)?
                .as_second();
            let ov_dur = ov.effective_duration_secs(&ov_tz).map_err(RRuleError)?;
            instances.insert(ov_start, make_occ(ov, ov_start, ov_dur, true));
        }
    }

    let ws = window_start.as_second();
    let we = window_end.as_second();
    let mut out: Vec<Occurrence> = instances
        .into_values()
        .filter(|occ| {
            if occ.end_utc == occ.start_utc {
                occ.start_utc >= ws && occ.start_utc <= we
            } else {
                occ.end_utc > ws && occ.start_utc <= we
            }
        })
        .collect();
    out.sort_by_key(|o| o.start_utc);
    Ok(out)
}
