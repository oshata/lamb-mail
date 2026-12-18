use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::Timestamp;
use lm_ical::imip::{build_rsvp_reply, parse_imip, ImipMethod};
use lm_ical::nl::parse_natural_event;
use lm_ical::parser::{build_simple_event_ics, parse_calendar};
use lm_ical::rrule::{expand_event, parse_rrule, MAX_INSTANCES};
use lm_ical::tz::{parse_ical_datetime, resolve_tz, to_utc_timestamp, DateTimeValue};

fn ts_utc(y: i16, m: i8, d: i8, h: i8, min: i8, s: i8) -> Timestamp {
    DateTime::new(y, m, d, h, min, s, 0)
        .unwrap()
        .to_zoned(TimeZone::UTC)
        .unwrap()
        .timestamp()
}

fn expand_dates(ics: &str, tz: &TimeZone, wy1: i16, wy2: i16) -> Vec<String> {
    let cal = parse_calendar(ics).expect("parse ics");
    let master = &cal.events[0];
    let occs = expand_event(
        master,
        &cal.events[1..],
        ts_utc(wy1, 1, 1, 0, 0, 0),
        ts_utc(wy2, 12, 31, 23, 59, 59),
        tz,
    )
    .expect("expand");
    occs.into_iter()
        .map(|o| {
            let z = Timestamp::from_second(o.start_utc)
                .unwrap()
                .to_zoned(tz.clone());
            format!("{:04}-{:02}-{:02}", z.year(), z.month(), z.day())
        })
        .collect()
}

fn make_ics(dtstart: &str, rrule: &str, tzid: Option<&str>) -> String {
    let start_line = match tzid {
        Some(t) => format!("DTSTART;TZID={t}:{dtstart}"),
        None if dtstart.len() == 8 => format!("DTSTART;VALUE=DATE:{dtstart}"),
        None => format!("DTSTART:{dtstart}"),
    };
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:test@e.test\r\n{start_line}\r\n\
         RRULE:{rrule}\r\nSUMMARY:Test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
fn rfc5545_daily_and_weekly_examples() {
    let ny = resolve_tz("America/New_York").unwrap();

    // 1. Daily for 10 occurrences
    let d1 = expand_dates(
        &make_ics(
            "19970902T090000",
            "FREQ=DAILY;COUNT=10",
            Some("America/New_York"),
        ),
        &ny,
        1997,
        1997,
    );
    assert_eq!(
        d1,
        vec![
            "1997-09-02",
            "1997-09-03",
            "1997-09-04",
            "1997-09-05",
            "1997-09-06",
            "1997-09-07",
            "1997-09-08",
            "1997-09-09",
            "1997-09-10",
            "1997-09-11",
        ]
    );

    // 2. Daily until Dec 24, 1997 -> 114 days
    let d2 = expand_dates(
        &make_ics(
            "19970902T090000",
            "FREQ=DAILY;UNTIL=19971224T000000Z",
            Some("America/New_York"),
        ),
        &ny,
        1997,
        1998,
    );
    assert_eq!(d2.len(), 113); // 09:00 EST on Dec 24 is 14:00Z > 00:00Z cutoff, stops Dec 23!
    assert_eq!(d2.last().map(String::as_str), Some("1997-12-23"));

    // 3. Every 10 days, 5 occurrences
    let d3 = expand_dates(
        &make_ics(
            "19970902T090000",
            "FREQ=DAILY;INTERVAL=10;COUNT=5",
            Some("America/New_York"),
        ),
        &ny,
        1997,
        1997,
    );
    assert_eq!(
        d3,
        vec![
            "1997-09-02",
            "1997-09-12",
            "1997-09-22",
            "1997-10-02",
            "1997-10-12"
        ]
    );

    // 4. Every day in Jan for 3 years
    let d4 = expand_dates(
        &make_ics(
            "19980101T090000",
            "FREQ=YEARLY;UNTIL=20000131T140000Z;BYMONTH=1;BYDAY=SU,MO,TU,WE,TH,FR,SA",
            Some("America/New_York"),
        ),
        &ny,
        1998,
        2000,
    );
    assert_eq!(d4.len(), 93);
    assert_eq!(d4.last().map(String::as_str), Some("2000-01-31"));

    // 5. Weekly for 10 occurrences
    let d5 = expand_dates(
        &make_ics(
            "19970902T090000",
            "FREQ=WEEKLY;COUNT=10",
            Some("America/New_York"),
        ),
        &ny,
        1997,
        1997,
    );
    assert_eq!(d5.len(), 10);
    assert_eq!(d5[0], "1997-09-02");
    assert_eq!(d5[9], "1997-11-04");

    // 6. Weekly on Tuesday and Thursday for 8 occurrences
    let d6 = expand_dates(
        &make_ics(
            "19970902T090000",
            "FREQ=WEEKLY;COUNT=8;WKST=SU;BYDAY=TU,TH",
            Some("America/New_York"),
        ),
        &ny,
        1997,
        1997,
    );
    assert_eq!(
        d6,
        vec![
            "1997-09-02",
            "1997-09-04",
            "1997-09-09",
            "1997-09-11",
            "1997-09-16",
            "1997-09-18",
            "1997-09-23",
            "1997-09-25",
        ]
    );
}

#[test]
fn rfc5545_wkst_mo_vs_su_differs_cleanly() {
    let ny = resolve_tz("America/New_York").unwrap();
    let wkst_mo = expand_dates(
        &make_ics(
            "19970805T090000",
            "FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=MO",
            Some("America/New_York"),
        ),
        &ny,
        1997,
        1997,
    );
    assert_eq!(
        wkst_mo,
        vec!["1997-08-05", "1997-08-10", "1997-08-19", "1997-08-24"]
    );

    let wkst_su = expand_dates(
        &make_ics(
            "19970805T090000",
            "FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=SU",
            Some("America/New_York"),
        ),
        &ny,
        1997,
        1997,
    );
    assert_eq!(
        wkst_su,
        vec!["1997-08-05", "1997-08-17", "1997-08-19", "1997-08-31"]
    );
}

#[test]
fn rfc5545_monthly_ordinals_negative_days_and_friday_13th() {
    let utc = TimeZone::UTC;

    // 1st Friday for 5 occurrences
    let m1 = expand_dates(
        &make_ics("19970905T090000Z", "FREQ=MONTHLY;COUNT=5;BYDAY=1FR", None),
        &utc,
        1997,
        1998,
    );
    assert_eq!(
        m1,
        vec![
            "1997-09-05",
            "1997-10-03",
            "1997-11-07",
            "1997-12-05",
            "1998-01-02"
        ]
    );

    // Every other month on 1st and last Sunday
    let m2 = expand_dates(
        &make_ics(
            "19970907T090000Z",
            "FREQ=MONTHLY;INTERVAL=2;COUNT=6;BYDAY=1SU,-1SU",
            None,
        ),
        &utc,
        1997,
        1998,
    );
    assert_eq!(
        m2,
        vec![
            "1997-09-07",
            "1997-09-28",
            "1997-11-02",
            "1997-11-30",
            "1998-01-04",
            "1998-01-25",
        ]
    );

    // Second-to-last Monday of the month
    let m3 = expand_dates(
        &make_ics("19970922T090000Z", "FREQ=MONTHLY;COUNT=4;BYDAY=-2MO", None),
        &utc,
        1997,
        1998,
    );
    assert_eq!(
        m3,
        vec!["1997-09-22", "1997-10-20", "1997-11-17", "1997-12-22"]
    );

    // Third-to-last day of the month (-3)
    let m4 = expand_dates(
        &make_ics(
            "19970928T090000Z",
            "FREQ=MONTHLY;COUNT=6;BYMONTHDAY=-3",
            None,
        ),
        &utc,
        1997,
        1998,
    );
    assert_eq!(
        m4,
        vec![
            "1997-09-28",
            "1997-10-29",
            "1997-11-28",
            "1997-12-29",
            "1998-01-29",
            "1998-02-26",
        ]
    );

    // 1st and last day (1,-1)
    let m5 = expand_dates(
        &make_ics(
            "19970930T090000Z",
            "FREQ=MONTHLY;COUNT=5;BYMONTHDAY=1,-1",
            None,
        ),
        &utc,
        1997,
        1998,
    );
    assert_eq!(
        m5,
        vec![
            "1997-09-30",
            "1997-10-01",
            "1997-10-31",
            "1997-11-01",
            "1997-11-30"
        ]
    );

    // Every 18 months on days 10..15
    let m6 = expand_dates(
        &make_ics(
            "19970910T090000Z",
            "FREQ=MONTHLY;INTERVAL=18;COUNT=8;BYMONTHDAY=10,11,12,13,14,15",
            None,
        ),
        &utc,
        1997,
        1999,
    );
    assert_eq!(
        m6,
        vec![
            "1997-09-10",
            "1997-09-11",
            "1997-09-12",
            "1997-09-13",
            "1997-09-14",
            "1997-09-15",
            "1999-03-10",
            "1999-03-11",
        ]
    );

    // Friday the 13th
    let f13 = expand_dates(
        &make_ics(
            "19970902T090000Z",
            "FREQ=MONTHLY;COUNT=4;BYDAY=FR;BYMONTHDAY=13",
            None,
        ),
        &utc,
        1997,
        2000,
    );
    assert_eq!(
        f13,
        vec!["1998-02-13", "1998-03-13", "1998-11-13", "1999-08-13"]
    );
}

#[test]
fn rfc5545_yearly_weekno_yearday_and_bysetpos_examples() {
    let utc = TimeZone::UTC;

    // Yearly in June and July for 6 occurrences
    let y1 = expand_dates(
        &make_ics("19970610T090000Z", "FREQ=YEARLY;COUNT=6;BYMONTH=6,7", None),
        &utc,
        1997,
        2001,
    );
    assert_eq!(
        y1,
        vec![
            "1997-06-10",
            "1997-07-10",
            "1998-06-10",
            "1998-07-10",
            "1999-06-10",
            "1999-07-10",
        ]
    );

    // Every 3rd year on 1st, 100th, and 200th day (includes leap year 2000!)
    let y2 = expand_dates(
        &make_ics(
            "19970101T090000Z",
            "FREQ=YEARLY;INTERVAL=3;COUNT=6;BYYEARDAY=1,100,200",
            None,
        ),
        &utc,
        1997,
        2002,
    );
    assert_eq!(
        y2,
        vec![
            "1997-01-01",
            "1997-04-10",
            "1997-07-19",
            "2000-01-01",
            "2000-04-09",
            "2000-07-18",
        ]
    );

    // Every 20th Monday of the year
    let y3 = expand_dates(
        &make_ics("19970519T090000Z", "FREQ=YEARLY;COUNT=3;BYDAY=20MO", None),
        &utc,
        1997,
        2000,
    );
    assert_eq!(y3, vec!["1997-05-19", "1998-05-18", "1999-05-17"]);

    // Monday of week number 20
    let y4 = expand_dates(
        &make_ics(
            "19970512T090000Z",
            "FREQ=YEARLY;COUNT=3;BYWEEKNO=20;BYDAY=MO",
            None,
        ),
        &utc,
        1997,
        2000,
    );
    assert_eq!(y4, vec!["1997-05-12", "1998-05-11", "1999-05-17"]);

    // US Presidential Election Day (Tuesday after 1st Monday in Nov, every 4 years)
    let elec = expand_dates(
        &make_ics(
            "19961105T090000Z",
            "FREQ=YEARLY;INTERVAL=4;COUNT=3;BYMONTH=11;BYDAY=TU;BYMONTHDAY=2,3,4,5,6,7,8",
            None,
        ),
        &utc,
        1996,
        2006,
    );
    assert_eq!(elec, vec!["1996-11-05", "2000-11-07", "2004-11-02"]);

    // BYSETPOS=3 across TU,WE,TH
    let sp1 = expand_dates(
        &make_ics(
            "19970904T090000Z",
            "FREQ=MONTHLY;COUNT=3;BYDAY=TU,WE,TH;BYSETPOS=3",
            None,
        ),
        &utc,
        1997,
        1998,
    );
    assert_eq!(sp1, vec!["1997-09-04", "1997-10-07", "1997-11-06"]);

    // BYSETPOS=-2 across weekdays (second-to-last weekday of month)
    let sp2 = expand_dates(
        &make_ics(
            "19970929T090000Z",
            "FREQ=MONTHLY;COUNT=3;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-2",
            None,
        ),
        &utc,
        1997,
        1998,
    );
    assert_eq!(sp2, vec!["1997-09-29", "1997-10-30", "1997-11-27"]);
}

#[test]
fn dst_transitions_preserve_wall_clock_and_shift_gap() {
    let ny = resolve_tz("America/New_York").unwrap();
    let berlin = resolve_tz("Europe/Berlin").unwrap();
    let win_eastern = resolve_tz("Eastern Standard Time").unwrap();
    assert_eq!(win_eastern.iana_name(), Some("America/New_York"));

    // Weekly Sunday 10:00 across 2026-03-08 US spring-forward
    let ics = make_ics(
        "20260301T100000",
        "FREQ=WEEKLY;COUNT=3",
        Some("America/New_York"),
    );
    let cal = parse_calendar(&ics).unwrap();
    let occs = expand_event(
        &cal.events[0],
        &[],
        ts_utc(2026, 2, 1, 0, 0, 0),
        ts_utc(2026, 4, 1, 0, 0, 0),
        &ny,
    )
    .unwrap();
    assert_eq!(occs.len(), 3);
    for occ in &occs {
        let z = Timestamp::from_second(occ.start_utc)
            .unwrap()
            .to_zoned(ny.clone());
        assert_eq!(
            z.hour(),
            10,
            "local hour must stay 10 across DST transition"
        );
        assert_eq!(z.minute(), 0);
    }
    // March 1 is EST (-5 -> 15:00Z), March 8 & March 15 are EDT (-4 -> 14:00Z)
    assert_eq!(occs[0].start_utc, ts_utc(2026, 3, 1, 15, 0, 0).as_second());
    assert_eq!(occs[1].start_utc, ts_utc(2026, 3, 8, 14, 0, 0).as_second());
    assert_eq!(occs[2].start_utc, ts_utc(2026, 3, 15, 14, 0, 0).as_second());

    // Spring-forward gap: 2026-03-08 02:30 in America/New_York shifts forward to 03:30 EDT (07:30Z)
    let gap = parse_ical_datetime("20260308T023000", Some("Eastern Standard Time"), None).unwrap();
    assert_eq!(
        to_utc_timestamp(&gap, &ny).unwrap(),
        ts_utc(2026, 3, 8, 7, 30, 0)
    );

    // Berlin 2026-03-29 CET->CEST (UTC+1 -> UTC+2) stays 09:00 local
    let de_ics = make_ics(
        "20260322T090000",
        "FREQ=WEEKLY;COUNT=2",
        Some("W. Europe Standard Time"),
    );
    let de_cal = parse_calendar(&de_ics).unwrap();
    let de_occs = expand_event(
        &de_cal.events[0],
        &[],
        ts_utc(2026, 3, 1, 0, 0, 0),
        ts_utc(2026, 4, 15, 0, 0, 0),
        &berlin,
    )
    .unwrap();
    assert_eq!(
        de_occs[0].start_utc,
        ts_utc(2026, 3, 22, 8, 0, 0).as_second()
    );
    assert_eq!(
        de_occs[1].start_utc,
        ts_utc(2026, 3, 29, 7, 0, 0).as_second()
    );
}

#[test]
fn rdate_exdate_recurrence_id_and_thisandfuture() {
    let ics = concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:series-1\r\n",
        "DTSTART:20260105T100000Z\r\n",
        "DURATION:PT1H\r\n",
        "RRULE:FREQ=WEEKLY;COUNT=4\r\n",
        "EXDATE:20260112T100000Z\r\n",
        "RDATE:20260114T150000Z\r\n",
        "SUMMARY:Sync\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:series-1\r\n",
        "RECURRENCE-ID:20260119T100000Z\r\n",
        "DTSTART:20260119T113000Z\r\n",
        "DTEND:20260119T123000Z\r\n",
        "SUMMARY:Moved Sync\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:series-1\r\n",
        "RECURRENCE-ID;RANGE=THISANDFUTURE:20260126T100000Z\r\n",
        "DTSTART:20260126T160000Z\r\n",
        "DTEND:20260126T170000Z\r\n",
        "SUMMARY:Later Sync\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n"
    );
    let cal = parse_calendar(ics).unwrap();
    assert_eq!(cal.events.len(), 3);
    let occs = expand_event(
        &cal.events[0],
        &cal.events[1..],
        ts_utc(2026, 1, 1, 0, 0, 0),
        ts_utc(2026, 2, 1, 0, 0, 0),
        &TimeZone::UTC,
    )
    .unwrap();
    // 1) Jan 5 10:00Z
    // 2) Jan 12 excluded by EXDATE
    // 3) Jan 14 15:00Z added by RDATE
    // 4) Jan 19 10:00Z replaced by Jan 19 11:30Z override
    // 5) Jan 26 10:00Z truncated & replaced by THISANDFUTURE Jan 26 16:00Z
    assert_eq!(occs.len(), 4);
    assert_eq!(occs[0].start_utc, ts_utc(2026, 1, 5, 10, 0, 0).as_second());
    assert_eq!(occs[1].start_utc, ts_utc(2026, 1, 14, 15, 0, 0).as_second());
    assert_eq!(
        occs[2].start_utc,
        ts_utc(2026, 1, 19, 11, 30, 0).as_second()
    );
    assert!(occs[2].is_override);
    assert_eq!(occs[2].summary.as_deref(), Some("Moved Sync"));
    assert_eq!(occs[3].start_utc, ts_utc(2026, 1, 26, 16, 0, 0).as_second());
    assert!(occs[3].is_override);
    assert_eq!(occs[3].summary.as_deref(), Some("Later Sync"));
}

#[test]
fn malformed_and_unbounded_inputs_never_panic_and_cap_cleanly() {
    for bad in [
        "",
        "FREQ=DAILY;INTERVAL=-1",
        "FREQ=DAILY;COUNT=5;UNTIL=20260101T000000Z",
        "FREQ=MONTHLY;BYMONTH=13",
        "FREQ=WEEKLY;BYDAY=0MO",
        "FREQ=DAILY;BYSETPOS=1",
        "NOT_AN_RRULE",
    ] {
        assert!(parse_rrule(bad).is_err(), "{bad:?} must fail validation");
    }

    assert!(parse_calendar("garbage\r\nnot ical\r\n").is_err());

    // Infinite hourly rule bounded at MAX_INSTANCES over huge window
    let ics = make_ics("20260101T000000Z", "FREQ=HOURLY", None);
    let cal = parse_calendar(&ics).unwrap();
    let occs = expand_event(
        &cal.events[0],
        &[],
        ts_utc(2026, 1, 1, 0, 0, 0),
        ts_utc(2040, 1, 1, 0, 0, 0),
        &TimeZone::UTC,
    )
    .unwrap();
    assert_eq!(occs.len(), MAX_INSTANCES);
    for w in occs.windows(2) {
        assert!(
            w[0].start_utc < w[1].start_utc,
            "occurrences must be strictly monotonic"
        );
    }

    // Feb 30 unsatisfiable rule terminates cleanly with empty set
    let unsat = make_ics(
        "20260101T090000Z",
        "FREQ=MONTHLY;BYMONTH=2;BYMONTHDAY=30",
        None,
    );
    let cal_unsat = parse_calendar(&unsat).unwrap();
    let empty = expand_event(
        &cal_unsat.events[0],
        &[],
        ts_utc(2026, 1, 1, 0, 0, 0),
        ts_utc(2030, 1, 1, 0, 0, 0),
        &TimeZone::UTC,
    )
    .unwrap();
    assert!(empty.is_empty());
}

#[test]
fn unknown_x_properties_and_folded_lines_round_trip_losslessly() {
    let raw = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Other//Client//EN\r\n",
        "X-WR-CALNAME:Work\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:roundtrip-1\r\n",
        "DTSTART:20260801T090000Z\r\n",
        "DTEND:20260801T100000Z\r\n",
        "SUMMARY:Quarterly review\\, team\r\n",
        "X-APPLE-STRUCTURED-LOCATION;VALUE=URI:geo:37.7749,-122.4194\r\n",
        "X-CUSTOM-PROP:long value that stays intact across fold and\r\n",
        "  unfold cycle\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );
    let cal1 = parse_calendar(raw).unwrap();
    assert_eq!(
        cal1.events[0].summary.as_deref(),
        Some("Quarterly review, team")
    );
    let serialized = cal1.to_ical();
    let cal2 = parse_calendar(&serialized).unwrap();
    assert_eq!(
        cal2.raw.prop("X-WR-CALNAME").map(|p| p.value.as_str()),
        Some("Work")
    );
    let ev2 = &cal2.events[0];
    assert_eq!(
        ev2.raw_component
            .prop("X-APPLE-STRUCTURED-LOCATION")
            .map(|p| p.value.as_str()),
        Some("geo:37.7749,-122.4194")
    );
    assert_eq!(
        ev2.raw_component
            .prop("X-CUSTOM-PROP")
            .map(|p| p.value.as_str()),
        Some("long value that stays intact across fold and unfold cycle")
    );

    let built = build_simple_event_ics(
        "uid-1",
        "Design Review",
        &DateTimeValue::AllDay(Date::new(2026, 9, 14).unwrap()),
        &DateTimeValue::AllDay(Date::new(2026, 9, 15).unwrap()),
        ts_utc(2026, 9, 1, 12, 0, 0),
        Some("Room 4"),
        None,
        None,
    );
    let reparsed = parse_calendar(&built).unwrap();
    assert_eq!(reparsed.events[0].summary.as_deref(), Some("Design Review"));
    assert!(reparsed.events[0].start.is_all_day());
}

#[test]
fn imip_alignment_and_rsvp_reply_contract() {
    let invite = concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:meet-99\r\n",
        "SEQUENCE:3\r\n",
        "DTSTART:20260910T140000Z\r\n",
        "DTEND:20260910T150000Z\r\n",
        "SUMMARY:Roadmap Sync\r\n",
        "ORGANIZER;CN=Alice:mailto:alice@company.test\r\n",
        "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:bob@company.test\r\n",
        "ATTENDEE;PARTSTAT=ACCEPTED:mailto:carol@company.test\r\n",
        "END:VEVENT\r\nEND:VCALENDAR\r\n"
    );

    let aligned = parse_imip(
        invite,
        Some("Alice <alice@company.test>"),
        Some("dkim=pass"),
    )
    .unwrap();
    assert_eq!(aligned.method, ImipMethod::Request);
    assert!(aligned.organizer_aligned);
    assert!(aligned.alignment_note.is_none());

    let spoofed = parse_imip(invite, Some("evil@phish.test"), None).unwrap();
    assert!(!spoofed.organizer_aligned);
    assert!(spoofed.alignment_note.unwrap().contains("does not match"));

    let dkim_fail = parse_imip(invite, Some("alice@company.test"), Some("dkim=fail")).unwrap();
    assert!(!dkim_fail.organizer_aligned);

    let reply_ics = build_rsvp_reply(
        &aligned.event,
        "bob@company.test",
        Some("Bob"),
        "ACCEPTED",
        ts_utc(2026, 9, 9, 10, 0, 0),
    );
    let reparsed = parse_calendar(&reply_ics).unwrap();
    assert_eq!(reparsed.method.as_deref(), Some("REPLY"));
    let ev = &reparsed.events[0];
    assert_eq!(ev.uid, "meet-99");
    assert_eq!(ev.sequence, 3, "attendee RSVP must never bump SEQUENCE");
    assert_eq!(
        ev.attendees.len(),
        1,
        "RFC 6047 REPLY contains only responding attendee"
    );
    assert_eq!(ev.attendees[0].addr, "bob@company.test");
    assert_eq!(ev.attendees[0].partstat.as_deref(), Some("ACCEPTED"));
}

#[test]
fn natural_language_parser_handles_spec_examples_and_rejects_prose() {
    // Reference: Monday 2026-08-10 09:00
    let reference = DateTime::new(2026, 8, 10, 9, 0, 0, 0).unwrap();

    let ex1 = parse_natural_event("lunch with Sam Thursday 1pm at Blue Bottle", reference)
        .expect("ex1 parses");
    assert_eq!(ex1.title, "lunch");
    assert_eq!(ex1.attendees, vec!["Sam"]);
    assert_eq!(ex1.location.as_deref(), Some("Blue Bottle"));
    assert_eq!(
        ex1.start,
        DateTimeValue::Floating(DateTime::new(2026, 8, 13, 13, 0, 0, 0).unwrap())
    );

    let ex2 =
        parse_natural_event("standup every weekday 9:30-9:45", reference).expect("ex2 parses");
    assert_eq!(ex2.title, "standup");
    assert_eq!(
        ex2.rrule.as_deref(),
        Some("FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR")
    );
    assert_eq!(
        ex2.start,
        DateTimeValue::Floating(DateTime::new(2026, 8, 10, 9, 30, 0, 0).unwrap())
    );
    assert_eq!(
        ex2.end,
        DateTimeValue::Floating(DateTime::new(2026, 8, 10, 9, 45, 0, 0).unwrap())
    );

    let ex3 = parse_natural_event(
        "dentist next Tuesday 3pm for 45 minutes, alert 1 hour before",
        reference,
    )
    .expect("ex3 parses");
    assert_eq!(ex3.title, "dentist");
    assert_eq!(ex3.alert_offset_secs, Some(-3600));
    assert_eq!(
        ex3.start,
        DateTimeValue::Floating(DateTime::new(2026, 8, 11, 15, 0, 0, 0).unwrap())
    );
    assert_eq!(
        ex3.end,
        DateTimeValue::Floating(DateTime::new(2026, 8, 11, 15, 45, 0, 0).unwrap())
    );

    assert!(parse_natural_event("hello world what is for dinner", reference).is_none());
}
