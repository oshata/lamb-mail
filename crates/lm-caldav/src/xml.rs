use quick_xml::events::Event;
use url::Url;

use crate::{CalDavError, CalendarCollection, RemoteResource, SyncDelta};

pub fn propfind_principal_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:current-user-principal/>
  </d:prop>
</d:propfind>"#
}

pub fn propfind_calendar_home_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <c:calendar-home-set/>
  </d:prop>
</d:propfind>"#
}

pub fn propfind_collections_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:a="http://apple.com/ns/ical/">
  <d:prop>
    <d:resourcetype/>
    <d:displayname/>
    <a:calendar-color/>
    <c:supported-calendar-component-set/>
    <c:calendar-timezone/>
    <d:current-user-privilege-set/>
    <d:sync-token/>
    <cs:getctag/>
  </d:prop>
</d:propfind>"#
}

pub fn sync_collection_xml(sync_token: Option<&str>) -> String {
    let token_xml = match sync_token {
        Some(tok) if !tok.is_empty() => format!("<d:sync-token>{}</d:sync-token>", xml_escape(tok)),
        _ => "<d:sync-token/>".to_string(),
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:sync-collection xmlns:d="DAV:">
  {token_xml}
  <d:sync-level>1</d:sync-level>
  <d:prop>
    <d:getetag/>
  </d:prop>
</d:sync-collection>"#
    )
}

pub fn propfind_etags_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:getetag/>
  </d:prop>
</d:propfind>"#
}

pub fn calendar_multiget_xml(hrefs: &[String]) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <d:getetag/>
    <c:calendar-data/>
  </d:prop>
"#,
    );
    for href in hrefs {
        out.push_str("  <d:href>");
        out.push_str(&xml_escape(href));
        out.push_str("</d:href>\n");
    }
    out.push_str("</c:calendar-multiget>");
    out
}

pub fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

pub fn resolve_href(base_url: &str, href: &str) -> String {
    let trimmed = href.trim();
    if let Ok(base) = Url::parse(base_url) {
        if let Ok(joined) = base.join(trimmed) {
            return joined.to_string();
        }
    }
    trimmed.to_string()
}

pub fn normalize_etag(raw: &str) -> String {
    raw.trim().to_string()
}

fn push_text(target: &mut String, text: &str) {
    if let Ok(unescaped) = quick_xml::escape::unescape(text) {
        target.push_str(&unescaped);
    } else {
        target.push_str(text);
    }
}

pub fn parse_principal_href(xml: &str) -> Option<String> {
    extract_nested_href(xml, b"current-user-principal")
}

pub fn parse_calendar_home_href(xml: &str) -> Option<String> {
    extract_nested_href(xml, b"calendar-home-set")
}

fn extract_nested_href(xml: &str, container_local: &[u8]) -> Option<String> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut container_depth = 0usize;
    let mut in_href = false;
    let mut href_text = String::new();

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let n = e.name();
                let local = n.local_name();
                if container_depth > 0 {
                    container_depth += 1;
                    if local.as_ref() == b"href" {
                        in_href = true;
                        href_text.clear();
                    }
                } else if local.as_ref() == container_local {
                    container_depth = 1;
                }
            }
            Ok(Event::End(_)) => {
                if in_href {
                    let trimmed = href_text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                    in_href = false;
                }
                container_depth = container_depth.saturating_sub(1);
            }
            Ok(Event::Text(t)) if in_href => {
                if let Ok(s) = t.decode() {
                    push_text(&mut href_text, &s);
                }
            }
            Ok(Event::CData(t)) if in_href => {
                if let Ok(s) = t.decode() {
                    href_text.push_str(&s);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

#[derive(Default)]
struct ParsedCollectionDraft {
    href: String,
    is_calendar: bool,
    display_name: String,
    colour: Option<String>,
    timezone: Option<String>,
    sync_token: Option<String>,
    ctag: Option<String>,
    has_privilege_set: bool,
    can_write: bool,
    supports_vevent: bool,
    supports_vtodo: bool,
    has_component_set: bool,
}

pub fn parse_calendar_collections(
    xml: &str,
    base_url: &str,
) -> Result<Vec<CalendarCollection>, CalDavError> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = Vec::new();

    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut current: Option<ParsedCollectionDraft> = None;
    let mut text_buf = String::new();

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if local.as_slice() == b"response"
                    && stack.iter().all(|s| s.as_slice() != b"response")
                {
                    current = Some(ParsedCollectionDraft::default());
                } else if let Some(ref mut cur) = current {
                    if stack.last().map(Vec::as_slice) == Some(b"current-user-privilege-set")
                        || stack.iter().any(|s| s.as_slice() == b"privilege")
                    {
                        cur.has_privilege_set = true;
                        if matches!(local.as_slice(), b"write" | b"write-content" | b"all") {
                            cur.can_write = true;
                        }
                    }
                    if stack.last().map(Vec::as_slice) == Some(b"supported-calendar-component-set")
                        && local.as_slice() == b"comp"
                    {
                        cur.has_component_set = true;
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"name" {
                                let v = String::from_utf8_lossy(&attr.value).to_ascii_uppercase();
                                if v == "VEVENT" {
                                    cur.supports_vevent = true;
                                } else if v == "VTODO" {
                                    cur.supports_vtodo = true;
                                }
                            }
                        }
                    }
                    if local.as_slice() == b"current-user-privilege-set" {
                        cur.has_privilege_set = true;
                    }
                    if local.as_slice() == b"calendar"
                        && stack.last().map(Vec::as_slice) == Some(b"resourcetype")
                    {
                        cur.is_calendar = true;
                    }
                }
                stack.push(local);
                text_buf.clear();
            }
            Ok(Event::Empty(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if let Some(ref mut cur) = current {
                    if local.as_slice() == b"calendar"
                        && stack.last().map(Vec::as_slice) == Some(b"resourcetype")
                    {
                        cur.is_calendar = true;
                    } else if matches!(local.as_slice(), b"write" | b"write-content" | b"all")
                        && stack
                            .iter()
                            .any(|s| s.as_slice() == b"current-user-privilege-set")
                    {
                        cur.has_privilege_set = true;
                        cur.can_write = true;
                    } else if local.as_slice() == b"comp"
                        && stack.last().map(Vec::as_slice)
                            == Some(b"supported-calendar-component-set")
                    {
                        cur.has_component_set = true;
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"name" {
                                let v = String::from_utf8_lossy(&attr.value).to_ascii_uppercase();
                                if v == "VEVENT" {
                                    cur.supports_vevent = true;
                                } else if v == "VTODO" {
                                    cur.supports_vtodo = true;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    push_text(&mut text_buf, &s);
                }
            }
            Ok(Event::CData(t)) => {
                if let Ok(s) = t.decode() {
                    text_buf.push_str(&s);
                }
            }
            Ok(Event::End(_)) => {
                let popped = stack.pop().unwrap_or_default();
                if popped.as_slice() == b"response" {
                    if let Some(cur) = current.take() {
                        // 05 §1: skip collections advertising VTODO without VEVENT.
                        let supports_vevent = if cur.has_component_set {
                            cur.supports_vevent
                        } else {
                            true
                        };
                        let vtodo_only = cur.supports_vtodo && !supports_vevent;
                        if cur.is_calendar && !vtodo_only && !cur.href.is_empty() {
                            let url = resolve_href(base_url, &cur.href);
                            let read_only = cur.has_privilege_set && !cur.can_write;
                            out.push(CalendarCollection {
                                url,
                                display_name: if cur.display_name.is_empty() {
                                    "Calendar".to_string()
                                } else {
                                    cur.display_name
                                },
                                colour: cur.colour,
                                timezone: cur.timezone,
                                sync_token: cur.sync_token,
                                ctag: cur.ctag,
                                read_only,
                                supports_vevent,
                                supports_vtodo: cur.supports_vtodo,
                            });
                        }
                    }
                } else if let Some(ref mut cur) = current {
                    let val = text_buf.trim();
                    if !val.is_empty() {
                        match popped.as_slice() {
                            b"href" if stack.last().map(Vec::as_slice) == Some(b"response") => {
                                if cur.href.is_empty() {
                                    cur.href = val.to_string();
                                }
                            }
                            b"displayname" => cur.display_name = val.to_string(),
                            b"calendar-color" => cur.colour = Some(val.to_string()),
                            b"calendar-timezone" => cur.timezone = Some(val.to_string()),
                            b"sync-token" => cur.sync_token = Some(val.to_string()),
                            b"getctag" => cur.ctag = Some(val.to_string()),
                            _ => {}
                        }
                    }
                }
                text_buf.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(CalDavError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }

    Ok(out)
}

#[derive(Default)]
struct PropstatItem {
    status: Option<u16>,
    etag: Option<String>,
    ical_data: Option<String>,
}

#[derive(Default)]
struct SyncResponseDraft {
    href: String,
    response_status: Option<u16>,
    propstats: Vec<PropstatItem>,
}

fn parse_http_status_code(raw: &str) -> Option<u16> {
    raw.split_whitespace()
        .find_map(|tok| tok.parse::<u16>().ok())
}

pub fn parse_sync_collection(xml: &str, http_status: u16) -> Result<SyncDelta, CalDavError> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut delta = SyncDelta::default();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut current_resp: Option<SyncResponseDraft> = None;
    let mut current_propstat: Option<PropstatItem> = None;
    let mut text_buf = String::new();
    let mut saw_valid_sync_token_error = false;

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if local.as_slice() == b"valid-sync-token" {
                    saw_valid_sync_token_error = true;
                } else if local.as_slice() == b"response" {
                    current_resp = Some(SyncResponseDraft::default());
                } else if local.as_slice() == b"propstat" && current_resp.is_some() {
                    current_propstat = Some(PropstatItem::default());
                }
                stack.push(local);
                text_buf.clear();
            }
            Ok(Event::Empty(e)) => {
                if e.name().local_name().as_ref() == b"valid-sync-token" {
                    saw_valid_sync_token_error = true;
                }
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    push_text(&mut text_buf, &s);
                }
            }
            Ok(Event::CData(t)) => {
                if let Ok(s) = t.decode() {
                    text_buf.push_str(&s);
                }
            }
            Ok(Event::End(_)) => {
                let popped = stack.pop().unwrap_or_default();
                let val = text_buf.trim();
                match popped.as_slice() {
                    b"sync-token" if current_resp.is_none() => {
                        if !val.is_empty() {
                            delta.next_sync_token = Some(val.to_string());
                        }
                    }
                    b"href" => {
                        if let Some(ref mut resp) = current_resp {
                            if stack.last().map(Vec::as_slice) == Some(b"response")
                                && resp.href.is_empty()
                            {
                                resp.href = val.to_string();
                            }
                        }
                    }
                    b"status" => {
                        if let Some(code) = parse_http_status_code(val) {
                            if let Some(ref mut ps) = current_propstat {
                                ps.status = Some(code);
                            } else if let Some(ref mut resp) = current_resp {
                                resp.response_status = Some(code);
                            }
                        }
                    }
                    b"getetag" => {
                        if let Some(ref mut ps) = current_propstat {
                            if !val.is_empty() {
                                ps.etag = Some(normalize_etag(val));
                            }
                        }
                    }
                    b"propstat" => {
                        if let (Some(ref mut resp), Some(ps)) =
                            (&mut current_resp, current_propstat.take())
                        {
                            resp.propstats.push(ps);
                        }
                    }
                    b"response" => {
                        if let Some(resp) = current_resp.take() {
                            if !resp.href.is_empty() {
                                if resp.response_status == Some(404) {
                                    delta.deleted.push(resp.href);
                                } else {
                                    let mut found_etag = None;
                                    let mut deleted_prop = false;
                                    for ps in resp.propstats {
                                        if ps.status == Some(404) {
                                            deleted_prop = true;
                                        } else if ps.status.is_none_or(|c| (200..300).contains(&c))
                                        {
                                            if let Some(etag) = ps.etag {
                                                found_etag = Some(etag);
                                            }
                                        }
                                    }
                                    if let Some(etag) = found_etag {
                                        delta.changed.push((resp.href, etag));
                                    } else if deleted_prop {
                                        delta.deleted.push(resp.href);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                text_buf.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(CalDavError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }

    if saw_valid_sync_token_error {
        return Err(CalDavError::SyncTokenExpired);
    }
    if http_status == 403 || http_status == 401 {
        return Err(CalDavError::Unauthorized);
    }
    if !(200..300).contains(&http_status) {
        return Err(CalDavError::HttpStatus {
            code: http_status,
            body: xml.to_string(),
        });
    }

    Ok(delta)
}

pub fn parse_etag_list(xml: &str) -> Result<Vec<(String, String)>, CalDavError> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut current_resp: Option<SyncResponseDraft> = None;
    let mut current_propstat: Option<PropstatItem> = None;
    let mut text_buf = String::new();

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if local.as_slice() == b"response" {
                    current_resp = Some(SyncResponseDraft::default());
                } else if local.as_slice() == b"propstat" && current_resp.is_some() {
                    current_propstat = Some(PropstatItem::default());
                }
                stack.push(local);
                text_buf.clear();
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    push_text(&mut text_buf, &s);
                }
            }
            Ok(Event::CData(t)) => {
                if let Ok(s) = t.decode() {
                    text_buf.push_str(&s);
                }
            }
            Ok(Event::End(_)) => {
                let popped = stack.pop().unwrap_or_default();
                let val = text_buf.trim();
                match popped.as_slice() {
                    b"href" => {
                        if let Some(ref mut resp) = current_resp {
                            if stack.last().map(Vec::as_slice) == Some(b"response")
                                && resp.href.is_empty()
                            {
                                resp.href = val.to_string();
                            }
                        }
                    }
                    b"status" => {
                        if let (Some(ref mut ps), Some(code)) =
                            (&mut current_propstat, parse_http_status_code(val))
                        {
                            ps.status = Some(code);
                        }
                    }
                    b"getetag" => {
                        if let Some(ref mut ps) = current_propstat {
                            if !val.is_empty() {
                                ps.etag = Some(normalize_etag(val));
                            }
                        }
                    }
                    b"propstat" => {
                        if let (Some(ref mut resp), Some(ps)) =
                            (&mut current_resp, current_propstat.take())
                        {
                            resp.propstats.push(ps);
                        }
                    }
                    b"response" => {
                        if let Some(resp) = current_resp.take() {
                            if !resp.href.is_empty() {
                                for ps in resp.propstats {
                                    if ps.status.is_none_or(|c| (200..300).contains(&c)) {
                                        if let Some(etag) = ps.etag {
                                            out.push((resp.href, etag));
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                text_buf.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(CalDavError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }

    Ok(out)
}

pub fn parse_multiget(xml: &str) -> Result<Vec<RemoteResource>, CalDavError> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut current_resp: Option<SyncResponseDraft> = None;
    let mut current_propstat: Option<PropstatItem> = None;
    let mut text_buf = String::new();

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if local.as_slice() == b"response" {
                    current_resp = Some(SyncResponseDraft::default());
                } else if local.as_slice() == b"propstat" && current_resp.is_some() {
                    current_propstat = Some(PropstatItem::default());
                }
                stack.push(local);
                text_buf.clear();
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    push_text(&mut text_buf, &s);
                }
            }
            Ok(Event::CData(t)) => {
                if let Ok(s) = t.decode() {
                    text_buf.push_str(&s);
                }
            }
            Ok(Event::End(_)) => {
                let popped = stack.pop().unwrap_or_default();
                let raw_val = text_buf.trim();
                match popped.as_slice() {
                    b"href" => {
                        if let Some(ref mut resp) = current_resp {
                            if stack.last().map(Vec::as_slice) == Some(b"response")
                                && resp.href.is_empty()
                            {
                                resp.href = raw_val.to_string();
                            }
                        }
                    }
                    b"status" => {
                        if let (Some(ref mut ps), Some(code)) =
                            (&mut current_propstat, parse_http_status_code(raw_val))
                        {
                            ps.status = Some(code);
                        }
                    }
                    b"getetag" => {
                        if let Some(ref mut ps) = current_propstat {
                            if !raw_val.is_empty() {
                                ps.etag = Some(normalize_etag(raw_val));
                            }
                        }
                    }
                    b"calendar-data" => {
                        if let Some(ref mut ps) = current_propstat {
                            if !raw_val.is_empty() {
                                ps.ical_data = Some(raw_val.to_string());
                            }
                        }
                    }
                    b"propstat" => {
                        if let (Some(ref mut resp), Some(ps)) =
                            (&mut current_resp, current_propstat.take())
                        {
                            resp.propstats.push(ps);
                        }
                    }
                    b"response" => {
                        if let Some(resp) = current_resp.take() {
                            if !resp.href.is_empty() {
                                let mut etag = None;
                                let mut ical_data = None;
                                for ps in resp.propstats {
                                    if ps.status.is_none_or(|c| (200..300).contains(&c)) {
                                        if ps.etag.is_some() {
                                            etag = ps.etag;
                                        }
                                        if ps.ical_data.is_some() {
                                            ical_data = ps.ical_data;
                                        }
                                    }
                                }
                                if let Some(ical) = ical_data {
                                    out.push(RemoteResource {
                                        href: resp.href,
                                        etag,
                                        ical_data: ical,
                                    });
                                }
                            }
                        }
                    }
                    _ => {}
                }
                text_buf.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(CalDavError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }

    Ok(out)
}
