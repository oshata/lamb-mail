use std::collections::BTreeMap;

use lm_ical::parser::{parse_calendar, Component};

use crate::MULTIGET_BATCH_SIZE;

/// Compare `(href, etag)` sets and return `(to_fetch_hrefs, to_delete_hrefs)` — 05 §2.
pub fn diff_etags(
    local: &[(String, String)],
    remote: &[(String, String)],
) -> (Vec<String>, Vec<String>) {
    let local_map: BTreeMap<&str, &str> = local
        .iter()
        .map(|(h, e)| (h.as_str(), e.as_str()))
        .collect();
    let remote_map: BTreeMap<&str, &str> = remote
        .iter()
        .map(|(h, e)| (h.as_str(), e.as_str()))
        .collect();

    let mut to_fetch = Vec::new();
    for (href, remote_etag) in remote {
        match local_map.get(href.as_str()) {
            Some(local_etag) if *local_etag == remote_etag.as_str() => {}
            _ => to_fetch.push(href.clone()),
        }
    }

    let mut to_delete = Vec::new();
    for (href, _) in local {
        if !remote_map.contains_key(href.as_str()) {
            to_delete.push(href.clone());
        }
    }

    (to_fetch, to_delete)
}

/// Split hrefs into multiget batches of 50 (`MULTIGET_BATCH_SIZE`).
pub fn chunk_multiget_hrefs(hrefs: &[String]) -> Vec<&[String]> {
    if hrefs.is_empty() {
        return Vec::new();
    }
    hrefs.chunks(MULTIGET_BATCH_SIZE).collect()
}

fn normalized_props(comp: &Component) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for prop in &comp.properties {
        let name = prop.name.to_ascii_uppercase();
        if matches!(name.as_str(), "SEQUENCE" | "DTSTAMP" | "LAST-MODIFIED") {
            continue;
        }
        map.entry(name).or_default().push(prop.to_ical_line());
    }
    for vals in map.values_mut() {
        vals.sort();
    }
    map
}

/// 05 §2: Return true iff two iCalendar payloads differ in more than `SEQUENCE` / `DTSTAMP` / `LAST-MODIFIED`.
pub fn conflicts_materially(local_ical: &str, server_ical: &str) -> bool {
    let (Ok(local_cal), Ok(server_cal)) = (parse_calendar(local_ical), parse_calendar(server_ical))
    else {
        return local_ical.trim() != server_ical.trim();
    };
    if local_cal.events.len() != server_cal.events.len() {
        return true;
    }
    for (l, s) in local_cal.events.iter().zip(server_cal.events.iter()) {
        if normalized_props(&l.raw_component) != normalized_props(&s.raw_component) {
            return true;
        }
    }
    false
}
