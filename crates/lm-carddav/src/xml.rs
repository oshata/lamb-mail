use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::vcard::VCardVersion;
use crate::CardDavError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressBookCollection {
    pub url: String,
    pub display_name: String,
    pub sync_token: Option<String>,
    pub read_only: bool,
    pub preferred_vcard_version: VCardVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncDelta {
    pub changed: Vec<(String, String)>,
    pub deleted: Vec<String>,
    pub next_sync_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteVCardResource {
    pub href: String,
    pub etag: Option<String>,
    pub vcard_data: String,
}

pub fn propfind_principal_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop><d:current-user-principal/></d:prop>
</d:propfind>"#
}

pub fn propfind_addressbook_home_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav">
  <d:prop><card:addressbook-home-set/></d:prop>
</d:propfind>"#
}

pub fn propfind_addressbooks_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav">
  <d:prop>
    <d:resourcetype/>
    <d:displayname/>
    <d:current-user-privilege-set/>
    <d:sync-token/>
    <card:supported-address-data/>
  </d:prop>
</d:propfind>"#
}

pub fn sync_collection_xml(sync_token: Option<&str>) -> String {
    let tok = match sync_token {
        Some(t) if !t.is_empty() => format!("<d:sync-token>{}</d:sync-token>", xml_escape(t)),
        _ => "<d:sync-token/>".to_string(),
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:sync-collection xmlns:d="DAV:">
  {tok}
  <d:sync-level>1</d:sync-level>
  <d:prop><d:getetag/></d:prop>
</d:sync-collection>"#
    )
}

pub fn propfind_etags_xml() -> &'static str {
    r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop><d:getetag/></d:prop>
</d:propfind>"#
}

pub fn addressbook_multiget_xml(hrefs: &[String]) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?>
<card:addressbook-multiget xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav">
  <d:prop>
    <d:getetag/>
    <card:address-data/>
  </d:prop>
"#,
    );
    for h in hrefs {
        out.push_str("  <d:href>");
        out.push_str(&xml_escape(h));
        out.push_str("</d:href>\n");
    }
    out.push_str("</card:addressbook-multiget>");
    out
}

fn xml_escape(raw: &str) -> String {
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

pub fn parse_addressbook_home_href(xml: &str) -> Option<String> {
    extract_nested_href(xml, b"addressbook-home-set")
}

fn extract_nested_href(xml: &str, container_local: &[u8]) -> Option<String> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut in_href = false;
    let mut href = String::new();
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if depth > 0 {
                    depth += 1;
                    if local.as_slice() == b"href" {
                        in_href = true;
                        href.clear();
                    }
                } else if local.as_slice() == container_local {
                    depth = 1;
                }
            }
            Ok(Event::End(_)) => {
                if in_href {
                    let t = href.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                    in_href = false;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Text(t)) if in_href => {
                if let Ok(s) = t.decode() {
                    push_text(&mut href, &s);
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
struct BookDraft {
    href: String,
    is_book: bool,
    display_name: String,
    sync_token: Option<String>,
    has_privilege_set: bool,
    can_write: bool,
    supports_v4: bool,
    supports_v3: bool,
}

pub fn parse_addressbooks(
    xml: &str,
    base_url: &str,
) -> Result<Vec<AddressBookCollection>, CardDavError> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut cur: Option<BookDraft> = None;
    let mut text = String::new();

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if local.as_slice() == b"response"
                    && stack.iter().all(|s| s.as_slice() != b"response")
                {
                    cur = Some(BookDraft::default());
                } else if let Some(ref mut d) = cur {
                    if local.as_slice() == b"addressbook"
                        && stack.last().map(Vec::as_slice) == Some(b"resourcetype")
                    {
                        d.is_book = true;
                    } else if local.as_slice() == b"current-user-privilege-set" {
                        d.has_privilege_set = true;
                    } else if matches!(local.as_slice(), b"write" | b"write-content" | b"all")
                        && stack
                            .iter()
                            .any(|s| s.as_slice() == b"current-user-privilege-set")
                    {
                        d.has_privilege_set = true;
                        d.can_write = true;
                    } else if local.as_slice() == b"address-data-type" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"version" {
                                let v = String::from_utf8_lossy(&attr.value);
                                if v.starts_with('4') {
                                    d.supports_v4 = true;
                                } else if v.starts_with('3') {
                                    d.supports_v3 = true;
                                }
                            }
                        }
                    }
                }
                stack.push(local);
                text.clear();
            }
            Ok(Event::Empty(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if let Some(ref mut d) = cur {
                    if local.as_slice() == b"addressbook"
                        && stack.last().map(Vec::as_slice) == Some(b"resourcetype")
                    {
                        d.is_book = true;
                    } else if matches!(local.as_slice(), b"write" | b"write-content" | b"all")
                        && stack
                            .iter()
                            .any(|s| s.as_slice() == b"current-user-privilege-set")
                    {
                        d.has_privilege_set = true;
                        d.can_write = true;
                    } else if local.as_slice() == b"address-data-type" {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"version" {
                                let v = String::from_utf8_lossy(&attr.value);
                                if v.starts_with('4') {
                                    d.supports_v4 = true;
                                } else if v.starts_with('3') {
                                    d.supports_v3 = true;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    push_text(&mut text, &s);
                }
            }
            Ok(Event::End(_)) => {
                let popped = stack.pop().unwrap_or_default();
                if popped.as_slice() == b"response" {
                    if let Some(d) = cur.take() {
                        if d.is_book && !d.href.is_empty() {
                            let preferred = if d.supports_v4 && !d.supports_v3 {
                                VCardVersion::V4
                            } else {
                                VCardVersion::V3
                            };
                            out.push(AddressBookCollection {
                                url: resolve_href(base_url, &d.href),
                                display_name: if d.display_name.is_empty() {
                                    "Contacts".into()
                                } else {
                                    d.display_name
                                },
                                sync_token: d.sync_token,
                                read_only: d.has_privilege_set && !d.can_write,
                                preferred_vcard_version: preferred,
                            });
                        }
                    }
                } else if let Some(ref mut d) = cur {
                    let v = text.trim();
                    if !v.is_empty() {
                        match popped.as_slice() {
                            b"href" if stack.last().map(Vec::as_slice) == Some(b"response") => {
                                if d.href.is_empty() {
                                    d.href = v.to_string();
                                }
                            }
                            b"displayname" => d.display_name = v.to_string(),
                            b"sync-token" => d.sync_token = Some(v.to_string()),
                            _ => {}
                        }
                    }
                }
                text.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(CardDavError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

fn parse_status_code(raw: &str) -> Option<u16> {
    raw.split_whitespace().find_map(|w| w.parse::<u16>().ok())
}

#[derive(Default)]
struct PropstatDraft {
    status: Option<u16>,
    etag: Option<String>,
    vcard_data: Option<String>,
}

#[derive(Default)]
struct RespDraft {
    href: String,
    status: Option<u16>,
    propstats: Vec<PropstatDraft>,
}

pub fn parse_sync_collection(xml: &str, http_status: u16) -> Result<SyncDelta, CardDavError> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut delta = SyncDelta::default();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut resp: Option<RespDraft> = None;
    let mut ps: Option<PropstatDraft> = None;
    let mut text = String::new();
    let mut expired = false;

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if local.as_slice() == b"valid-sync-token" {
                    expired = true;
                } else if local.as_slice() == b"response" {
                    resp = Some(RespDraft::default());
                } else if local.as_slice() == b"propstat" && resp.is_some() {
                    ps = Some(PropstatDraft::default());
                }
                stack.push(local);
                text.clear();
            }
            Ok(Event::Empty(e)) => {
                if e.name().local_name().as_ref() == b"valid-sync-token" {
                    expired = true;
                }
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    push_text(&mut text, &s);
                }
            }
            Ok(Event::CData(t)) => {
                if let Ok(s) = t.decode() {
                    text.push_str(&s);
                }
            }
            Ok(Event::End(_)) => {
                let popped = stack.pop().unwrap_or_default();
                let v = text.trim();
                match popped.as_slice() {
                    b"sync-token" if resp.is_none() => {
                        if !v.is_empty() {
                            delta.next_sync_token = Some(v.to_string());
                        }
                    }
                    b"href" => {
                        if let Some(ref mut d) = resp {
                            if stack.last().map(Vec::as_slice) == Some(b"response")
                                && d.href.is_empty()
                            {
                                d.href = v.to_string();
                            }
                        }
                    }
                    b"status" => {
                        if let Some(code) = parse_status_code(v) {
                            if let Some(ref mut p) = ps {
                                p.status = Some(code);
                            } else if let Some(ref mut d) = resp {
                                d.status = Some(code);
                            }
                        }
                    }
                    b"getetag" => {
                        if let Some(ref mut p) = ps {
                            if !v.is_empty() {
                                p.etag = Some(v.to_string());
                            }
                        }
                    }
                    b"propstat" => {
                        if let (Some(ref mut d), Some(p)) = (&mut resp, ps.take()) {
                            d.propstats.push(p);
                        }
                    }
                    b"response" => {
                        if let Some(d) = resp.take() {
                            if !d.href.is_empty() {
                                if d.status == Some(404) {
                                    delta.deleted.push(d.href);
                                } else {
                                    for p in d.propstats {
                                        if p.status.is_none_or(|c| (200..300).contains(&c)) {
                                            if let Some(etag) = p.etag {
                                                delta.changed.push((d.href.clone(), etag));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                text.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(CardDavError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }

    if expired {
        return Err(CardDavError::SyncTokenExpired);
    }
    if http_status == 401 || http_status == 403 {
        return Err(CardDavError::Unauthorized);
    }
    if !(200..300).contains(&http_status) {
        return Err(CardDavError::HttpStatus {
            code: http_status,
            body: xml.to_string(),
        });
    }
    Ok(delta)
}

pub fn parse_multiget(xml: &str) -> Result<Vec<RemoteVCardResource>, CardDavError> {
    let mut r = quick_xml::Reader::from_str(xml);
    r.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut resp: Option<RespDraft> = None;
    let mut ps: Option<PropstatDraft> = None;
    let mut text = String::new();

    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let local = e.name().local_name().as_ref().to_vec();
                if local.as_slice() == b"response" {
                    resp = Some(RespDraft::default());
                } else if local.as_slice() == b"propstat" && resp.is_some() {
                    ps = Some(PropstatDraft::default());
                }
                stack.push(local);
                text.clear();
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.decode() {
                    push_text(&mut text, &s);
                }
            }
            Ok(Event::CData(t)) => {
                if let Ok(s) = t.decode() {
                    text.push_str(&s);
                }
            }
            Ok(Event::End(_)) => {
                let popped = stack.pop().unwrap_or_default();
                let v = text.trim();
                match popped.as_slice() {
                    b"href" => {
                        if let Some(ref mut d) = resp {
                            if stack.last().map(Vec::as_slice) == Some(b"response")
                                && d.href.is_empty()
                            {
                                d.href = v.to_string();
                            }
                        }
                    }
                    b"status" => {
                        if let (Some(ref mut p), Some(c)) = (&mut ps, parse_status_code(v)) {
                            p.status = Some(c);
                        }
                    }
                    b"getetag" => {
                        if let Some(ref mut p) = ps {
                            if !v.is_empty() {
                                p.etag = Some(v.to_string());
                            }
                        }
                    }
                    b"address-data" => {
                        if let Some(ref mut p) = ps {
                            if !v.is_empty() {
                                p.vcard_data = Some(v.to_string());
                            }
                        }
                    }
                    b"propstat" => {
                        if let (Some(ref mut d), Some(p)) = (&mut resp, ps.take()) {
                            d.propstats.push(p);
                        }
                    }
                    b"response" => {
                        if let Some(d) = resp.take() {
                            if !d.href.is_empty() {
                                let mut etag = None;
                                let mut vcard_data = None;
                                for p in d.propstats {
                                    if p.status.is_none_or(|c| (200..300).contains(&c)) {
                                        if p.etag.is_some() {
                                            etag = p.etag;
                                        }
                                        if p.vcard_data.is_some() {
                                            vcard_data = p.vcard_data;
                                        }
                                    }
                                }
                                if let Some(data) = vcard_data {
                                    out.push(RemoteVCardResource {
                                        href: d.href,
                                        etag,
                                        vcard_data: data,
                                    });
                                }
                            }
                        }
                    }
                    _ => {}
                }
                text.clear();
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(CardDavError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}
