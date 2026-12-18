//! Local Contacts, CardDAV sync storage, Previous Recipients (FR-6.2), and
//! ranked recipient autocomplete (05 §8.2).

use lm_carddav::ranking::{rank_recipients, CandidateInput, RecipientSource};
use lm_carddav::vcard::{build_vcard_from_fields, VCardVersion};
use lm_store::StoreError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ContactInfo {
    pub id: i64,
    pub address_book_id: i64,
    pub uid: String,
    pub display_name: String,
    pub given_name: Option<String>,
    pub family_name: Option<String>,
    pub organization: Option<String>,
    pub title: Option<String>,
    pub birthday: Option<String>,
    pub is_vip: bool,
    pub emails: Vec<String>,
    pub phones: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ContactInput {
    pub id: Option<i64>,
    pub display_name: String,
    pub given_name: Option<String>,
    pub family_name: Option<String>,
    pub organization: Option<String>,
    pub title: Option<String>,
    pub birthday: Option<String>,
    pub is_vip: bool,
    pub emails: Vec<String>,
    pub phones: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct RecipientSuggestion {
    pub addr: String,
    pub name: Option<String>,
    pub source: String,
    pub is_vip: bool,
    pub in_thread: bool,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct PreviousRecipient {
    pub addr: String,
    pub name: Option<String>,
    pub send_count: i64,
    pub last_used: i64,
}

pub fn ensure_default_address_book(conn: &Connection) -> Result<i64, StoreError> {
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM address_books WHERE account_id IS NULL AND url IS NULL ORDER BY id LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO address_books (account_id, name, url, sync_token, read_only)
         VALUES (NULL, 'Local Contacts', NULL, NULL, 0)",
        [],
    )?;
    Ok(conn.last_insert_rowid())
}

fn b64_encode_auth(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn extract_host_only(url: &str) -> Option<String> {
    let after = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = after.split('/').next()?;
    let host_port = authority.rsplit('@').next()?;
    if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        Some(host_port[1..end].to_string())
    } else {
        Some(host_port.split(':').next()?.to_string())
    }
}

/// Sync contacts from a remote CardDAV server into SQLite.
/// Respects egress policy (refuses in `local-only` mode).
pub fn sync_carddav(
    conn: &Connection,
    raw_url: &str,
    username: &str,
    password: &str,
) -> Result<String, String> {
    let settings = crate::ai::get_ai_settings(conn).map_err(|e| e.to_string())?;
    if settings.egress_mode == "local-only" {
        return Err("CardDAV sync is disabled in local-only mode.".into());
    }
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err("CardDAV URL is required.".into());
    }
    let host = extract_host_only(trimmed).ok_or_else(|| "Invalid CardDAV URL.".to_string())?;
    let mut policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    policy
        .allow(&host, lm_policy::HostKind::MailOrCalendar)
        .map_err(|e| e.to_string())?;
    let http = lm_policy::HttpClient::new(policy, std::time::Duration::from_secs(20))
        .map_err(|e| e.to_string())?;
    let auth = if !username.trim().is_empty() {
        Some(format!(
            "Basic {}",
            b64_encode_auth(format!("{}:{}", username.trim(), password).as_bytes())
        ))
    } else {
        None
    };

    let client = lm_carddav::CardDavClient::new(&http, auth);
    let books = client.discover(trimmed).map_err(|e| e.to_string())?;
    let mut book_count = 0usize;
    let mut contact_count = 0usize;
    for book in books {
        let existing_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM address_books WHERE url = ?1 LIMIT 1",
                [&book.url],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let ab_id = match existing_id {
            Some(id) => id,
            None => {
                conn.execute(
                    "INSERT INTO address_books (account_id, name, url, sync_token, read_only)
                     VALUES (NULL, ?1, ?2, ?3, ?4)",
                    params![
                        book.display_name,
                        book.url,
                        book.sync_token,
                        if book.read_only { 1i64 } else { 0i64 }
                    ],
                )
                .map_err(|e| e.to_string())?;
                conn.last_insert_rowid()
            }
        };
        let delta = client
            .sync_collection(&book.url, None)
            .map_err(|e| e.to_string())?;
        let hrefs: Vec<String> = delta.changed.into_iter().map(|(h, _)| h).collect();
        if !hrefs.is_empty() {
            let resources = client
                .fetch_multiget(&book.url, &hrefs)
                .map_err(|e| e.to_string())?;
            for res in resources {
                let Ok(card) = lm_carddav::vcard::parse_vcard(&res.vcard_data) else {
                    continue;
                };
                let uid = card.uid.clone().unwrap_or_else(|| res.href.clone());
                let display = card
                    .display_name
                    .clone()
                    .or_else(|| {
                        let full = [
                            card.given_name.as_deref().unwrap_or(""),
                            card.family_name.as_deref().unwrap_or(""),
                        ]
                        .join(" ")
                        .trim()
                        .to_string();
                        (!full.is_empty()).then_some(full)
                    })
                    .unwrap_or_else(|| "Contact".to_string());
                let existing_cid: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM contacts WHERE address_book_id = ?1 AND uid = ?2",
                        params![ab_id, uid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| e.to_string())?;
                let cid = if let Some(id) = existing_cid {
                    conn.execute(
                        "UPDATE contacts SET display_name=?2, given_name=?3, family_name=?4, organization=?5, title=?6, birthday=?7, raw_vcard=?8, etag=?9 WHERE id=?1",
                        params![
                            id,
                            display,
                            card.given_name,
                            card.family_name,
                            card.organization,
                            card.title,
                            card.birthday,
                            res.vcard_data,
                            res.etag
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                    let _ =
                        conn.execute("DELETE FROM contact_addresses WHERE contact_id = ?1", [id]);
                    id
                } else {
                    conn.execute(
                        "INSERT INTO contacts (address_book_id, uid, href, etag, display_name, given_name, family_name, organization, title, birthday, is_vip, raw_vcard)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11)",
                        params![
                            ab_id,
                            uid,
                            res.href,
                            res.etag,
                            display,
                            card.given_name,
                            card.family_name,
                            card.organization,
                            card.title,
                            card.birthday,
                            res.vcard_data
                        ],
                    )
                    .map_err(|e| e.to_string())?;
                    conn.last_insert_rowid()
                };
                for (i, em) in card.emails.iter().enumerate() {
                    let _ = conn.execute(
                        "INSERT INTO contact_addresses (contact_id, kind, value, is_preferred) VALUES (?1, 'email', ?2, ?3)",
                        params![cid, em.value, if i == 0 { 1i64 } else { 0i64 }],
                    );
                }
                for (i, ph) in card.phones.iter().enumerate() {
                    let _ = conn.execute(
                        "INSERT INTO contact_addresses (contact_id, kind, value, is_preferred) VALUES (?1, 'tel', ?2, ?3)",
                        params![cid, ph.value, if i == 0 { 1i64 } else { 0i64 }],
                    );
                }
                contact_count += 1;
            }
        }
        book_count += 1;
    }
    Ok(format!(
        "Synced {book_count} address book(s), {contact_count} contact(s)."
    ))
}

pub fn list_contacts(conn: &Connection) -> Result<Vec<ContactInfo>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, address_book_id, uid, COALESCE(display_name, ''), given_name, family_name,
                organization, title, birthday, is_vip
           FROM contacts
          ORDER BY LOWER(COALESCE(display_name, '')), id",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(ContactInfo {
                id: r.get(0)?,
                address_book_id: r.get(1)?,
                uid: r.get(2)?,
                display_name: r.get(3)?,
                given_name: r.get(4)?,
                family_name: r.get(5)?,
                organization: r.get(6)?,
                title: r.get(7)?,
                birthday: r.get(8)?,
                is_vip: r.get::<_, i64>(9)? != 0,
                emails: Vec::new(),
                phones: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::with_capacity(rows.len());
    let mut addr_stmt = conn.prepare(
        "SELECT kind, value FROM contact_addresses WHERE contact_id = ?1 ORDER BY is_preferred DESC, rowid ASC",
    )?;
    for mut c in rows {
        let pairs = addr_stmt
            .query_map([c.id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (kind, value) in pairs {
            match kind.as_str() {
                "email" => c.emails.push(value),
                "tel" => c.phones.push(value),
                _ => {}
            }
        }
        out.push(c);
    }
    Ok(out)
}

pub fn save_contact(conn: &Connection, input: ContactInput) -> Result<ContactInfo, String> {
    let display = input.display_name.trim().to_string();
    if display.is_empty() {
        return Err("display name is required".into());
    }
    let book_id = ensure_default_address_book(conn).map_err(|e| e.to_string())?;
    let clean_emails: Vec<String> = input
        .emails
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let clean_phones: Vec<String> = input
        .phones
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let norm_bday = match input
        .birthday
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            lm_carddav::vcard::normalize_birthday(raw)
                .ok_or_else(|| "birthday must be YYYY-MM-DD or --MM-DD".to_string())?,
        ),
        None => None,
    };

    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let contact_id = if let Some(existing_id) = input.id {
        let (uid, existing_raw, read_only): (String, String, i64) = tx
            .query_row(
                "SELECT c.uid, c.raw_vcard, b.read_only
                   FROM contacts c
                   JOIN address_books b ON b.id = c.address_book_id
                  WHERE c.id = ?1",
                [existing_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| "contact not found".to_string())?;
        if read_only != 0 {
            return Err("cannot edit a read-only address book contact".into());
        }
        let vcard = build_vcard_from_fields(
            &uid,
            &display,
            input.given_name.as_deref(),
            input.family_name.as_deref(),
            input.organization.as_deref(),
            input.title.as_deref(),
            norm_bday.as_deref(),
            &clean_emails,
            &clean_phones,
            Some(&existing_raw),
            VCardVersion::V3,
        );
        let raw_vcard = vcard.to_vcard_string(VCardVersion::V3);
        tx.execute(
            "UPDATE contacts
                SET display_name = ?2,
                    given_name   = ?3,
                    family_name  = ?4,
                    organization = ?5,
                    title        = ?6,
                    birthday     = ?7,
                    is_vip       = ?8,
                    raw_vcard    = ?9
              WHERE id = ?1",
            params![
                existing_id,
                display,
                input.given_name,
                input.family_name,
                input.organization,
                input.title,
                norm_bday,
                if input.is_vip { 1i64 } else { 0i64 },
                raw_vcard
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM contact_addresses WHERE contact_id = ?1",
            [existing_id],
        )
        .map_err(|e| e.to_string())?;
        existing_id
    } else {
        let uid = format!(
            "lm-{}",
            lm_blob::hash(format!("{display}:{}", clean_emails.join(",")).as_bytes())
                .get(..16)
                .unwrap_or("contact")
        );
        let unique_uid = if tx
            .query_row(
                "SELECT 1 FROM contacts WHERE address_book_id = ?1 AND uid = ?2",
                params![book_id, uid],
                |_| Ok(()),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .is_some()
        {
            let count: i64 = tx
                .query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM contacts", [], |r| {
                    r.get(0)
                })
                .unwrap_or(1);
            format!("{uid}-{count}")
        } else {
            uid
        };
        let vcard = build_vcard_from_fields(
            &unique_uid,
            &display,
            input.given_name.as_deref(),
            input.family_name.as_deref(),
            input.organization.as_deref(),
            input.title.as_deref(),
            norm_bday.as_deref(),
            &clean_emails,
            &clean_phones,
            None,
            VCardVersion::V3,
        );
        let raw_vcard = vcard.to_vcard_string(VCardVersion::V3);
        tx.execute(
            "INSERT INTO contacts (address_book_id, uid, display_name, given_name, family_name,
                                   organization, title, birthday, is_vip, raw_vcard)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                book_id,
                unique_uid,
                display,
                input.given_name,
                input.family_name,
                input.organization,
                input.title,
                norm_bday,
                if input.is_vip { 1i64 } else { 0i64 },
                raw_vcard
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.last_insert_rowid()
    };

    for (idx, addr) in clean_emails.iter().enumerate() {
        tx.execute(
            "INSERT INTO contact_addresses (contact_id, kind, value, is_preferred)
             VALUES (?1, 'email', ?2, ?3)",
            params![contact_id, addr, if idx == 0 { 1i64 } else { 0i64 }],
        )
        .map_err(|e| e.to_string())?;
    }
    for (idx, tel) in clean_phones.iter().enumerate() {
        tx.execute(
            "INSERT INTO contact_addresses (contact_id, kind, value, is_preferred)
             VALUES (?1, 'tel', ?2, ?3)",
            params![contact_id, tel, if idx == 0 { 1i64 } else { 0i64 }],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;

    let uid: String = conn
        .query_row(
            "SELECT uid FROM contacts WHERE id = ?1",
            [contact_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;

    Ok(ContactInfo {
        id: contact_id,
        address_book_id: book_id,
        uid,
        display_name: display,
        given_name: input.given_name,
        family_name: input.family_name,
        organization: input.organization,
        title: input.title,
        birthday: norm_bday,
        is_vip: input.is_vip,
        emails: clean_emails,
        phones: clean_phones,
    })
}

pub fn delete_contact(conn: &Connection, id: i64) -> Result<(), String> {
    let read_only: Option<i64> = conn
        .query_row(
            "SELECT b.read_only FROM contacts c JOIN address_books b ON b.id = c.address_book_id WHERE c.id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    match read_only {
        None => return Err("contact not found".into()),
        Some(ro) if ro != 0 => return Err("cannot delete a read-only address book contact".into()),
        Some(_) => {}
    }
    conn.execute("DELETE FROM contacts WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Extract `(optional display name, lowercase email)` from an address string.
pub fn split_name_addr(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim();
    if let (Some(l), Some(r)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if l < r {
            let name = trimmed[..l].trim().trim_matches('"').trim();
            let addr = trimmed[l + 1..r].trim().to_ascii_lowercase();
            let name_opt = if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            };
            return (name_opt, addr);
        }
    }
    (None, trimmed.to_ascii_lowercase())
}

pub fn record_previous_recipients(
    conn: &Connection,
    raw_recipients: &[String],
    now_utc: i64,
) -> Result<(), StoreError> {
    for raw in raw_recipients {
        let (name, addr) = split_name_addr(raw);
        if addr.is_empty() || !addr.contains('@') {
            continue;
        }
        conn.execute(
            "INSERT INTO previous_recipients (addr, name, send_count, last_used)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(addr) DO UPDATE SET
               send_count = previous_recipients.send_count + 1,
               last_used  = MAX(previous_recipients.last_used, excluded.last_used),
               name       = COALESCE(excluded.name, previous_recipients.name)",
            params![addr, name, now_utc],
        )?;
    }
    Ok(())
}

pub fn list_previous_recipients(conn: &Connection) -> Result<Vec<PreviousRecipient>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT addr, name, send_count, last_used
           FROM previous_recipients
          ORDER BY last_used DESC, send_count DESC, addr ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(PreviousRecipient {
                addr: r.get(0)?,
                name: r.get(1)?,
                send_count: r.get(2)?,
                last_used: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn clear_previous_recipients(
    conn: &Connection,
    addr: Option<&str>,
) -> Result<usize, StoreError> {
    let changed = match addr.map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => conn.execute(
            "DELETE FROM previous_recipients WHERE LOWER(addr) = LOWER(?1)",
            [a],
        )?,
        None => conn.execute("DELETE FROM previous_recipients", [])?,
    };
    Ok(changed)
}

#[derive(Deserialize)]
struct PartyJson {
    #[serde(default)]
    name: Option<String>,
    addr: String,
}

pub fn suggest_recipients(
    conn: &Connection,
    query: &str,
    thread_id: Option<i64>,
    now_utc: i64,
    limit: usize,
) -> Result<Vec<RecipientSuggestion>, StoreError> {
    let mut candidates = Vec::new();

    // 1. Thread participants (05 §8.2: +1.0 bonus)
    if let Some(tid) = thread_id {
        let mut tstmt = conn.prepare(
            "SELECT sender_addr, sender_name, to_addrs, cc_addrs FROM messages WHERE thread_id = ?1",
        )?;
        let rows = tstmt.query_map([tid], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (s_addr, s_name, to_json, cc_json) = row?;
            if let Some(addr) = s_addr.filter(|a| !a.trim().is_empty()) {
                candidates.push(CandidateInput {
                    addr,
                    name: s_name,
                    organization: None,
                    source: RecipientSource::PreviousRecipient,
                    is_vip: false,
                    in_same_thread: true,
                    send_count: 1,
                    last_used_utc: None,
                });
            }
            for raw in [to_json, cc_json].into_iter().flatten() {
                if let Ok(list) = serde_json::from_str::<Vec<PartyJson>>(&raw) {
                    for p in list {
                        if !p.addr.trim().is_empty() {
                            candidates.push(CandidateInput {
                                addr: p.addr,
                                name: p.name,
                                organization: None,
                                source: RecipientSource::PreviousRecipient,
                                is_vip: false,
                                in_same_thread: true,
                                send_count: 1,
                                last_used_utc: None,
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Contacts (`source_weight = 1.0`, `is_vip` +0.5)
    let mut cstmt = conn.prepare(
        "SELECT ca.value, c.display_name, c.organization, c.is_vip
           FROM contact_addresses ca
           JOIN contacts c ON c.id = ca.contact_id
          WHERE ca.kind = 'email'",
    )?;
    for row in cstmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)? != 0,
        ))
    })? {
        let (addr, name, organization, is_vip) = row?;
        candidates.push(CandidateInput {
            addr,
            name,
            organization,
            source: RecipientSource::Contact,
            is_vip,
            in_same_thread: false,
            send_count: 0,
            last_used_utc: None,
        });
    }

    // 3. Previous recipients (`source_weight = 0.6`, recency + send_count)
    let mut pstmt =
        conn.prepare("SELECT addr, name, send_count, last_used FROM previous_recipients")?;
    for row in pstmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })? {
        let (addr, name, send_count, last_used) = row?;
        candidates.push(CandidateInput {
            addr,
            name,
            organization: None,
            source: RecipientSource::PreviousRecipient,
            is_vip: false,
            in_same_thread: false,
            send_count,
            last_used_utc: Some(last_used),
        });
    }

    Ok(rank_recipients(candidates, query, now_utc, limit.max(1))
        .into_iter()
        .map(|r| RecipientSuggestion {
            addr: r.addr,
            name: r.name,
            source: match r.source {
                RecipientSource::Contact => "contact".to_string(),
                RecipientSource::PreviousRecipient => "previous".to_string(),
            },
            is_vip: r.is_vip,
            in_thread: r.in_same_thread,
            score: r.score,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::Store;

    fn test_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn contact_crud_preserves_unknown_vcard_properties_and_normalizes_bday() {
        let (_d, store) = test_store();
        let conn = store.conn();
        let saved = save_contact(
            conn,
            ContactInput {
                id: None,
                display_name: "Alice".into(),
                given_name: Some("Alice".into()),
                family_name: Some("Jones".into()),
                organization: Some("Acme".into()),
                title: None,
                birthday: Some("19900514".into()),
                is_vip: true,
                emails: vec!["alice@example.org".into()],
                phones: vec!["+15550001".into()],
            },
        )
        .expect("save");
        assert_eq!(saved.birthday.as_deref(), Some("1990-05-14"));

        // Inject X-CUSTOM-CARD property directly into raw_vcard, then update via save_contact.
        let raw: String = conn
            .query_row(
                "SELECT raw_vcard FROM contacts WHERE id = ?1",
                [saved.id],
                |r| r.get(0),
            )
            .unwrap();
        let with_x = raw.replace("END:VCARD", "X-CUSTOM-CARD:keep-me\r\nEND:VCARD");
        conn.execute(
            "UPDATE contacts SET raw_vcard = ?2 WHERE id = ?1",
            params![saved.id, with_x],
        )
        .unwrap();

        let updated = save_contact(
            conn,
            ContactInput {
                id: Some(saved.id),
                display_name: "Alice Updated".into(),
                given_name: Some("Alice".into()),
                family_name: Some("Jones".into()),
                organization: Some("Acme".into()),
                title: Some("Lead".into()),
                birthday: Some("--0514".into()),
                is_vip: false,
                emails: vec!["alice.new@example.org".into()],
                phones: vec![],
            },
        )
        .expect("update");
        assert_eq!(updated.birthday.as_deref(), Some("--05-14"));

        let raw_after: String = conn
            .query_row(
                "SELECT raw_vcard FROM contacts WHERE id = ?1",
                [saved.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            raw_after.contains("X-CUSTOM-CARD:keep-me"),
            "unknown vCard property must survive edit"
        );
        assert_eq!(list_contacts(conn).unwrap().len(), 1);

        delete_contact(conn, saved.id).unwrap();
        assert!(list_contacts(conn).unwrap().is_empty());
    }

    #[test]
    fn previous_recipients_upsert_and_clear_and_ranked_suggestions_honor_thread_bonus() {
        let (_d, store) = test_store();
        let conn = store.conn();
        let now = 1_750_000_000;

        conn.execute(
            "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config, secret_handle, sync_policy, enabled, state, created_at, updated_at)
             VALUES (1, 'acc-1', 'Primary', 'me@example.test', 'imap', '{}', 'sec-1', '{}', 1, '{}', ?1, ?1)",
            [now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, base_subject, message_count, unread_count, has_flagged, participants, last_date)
             VALUES (77, 'Q4 Plan', 1, 0, 0, '[]', ?1)",
            [now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (account_id, thread_id, subject, base_subject, sender_addr, sender_display, to_addrs, date_received, body_state, created_at, updated_at)
             VALUES (1, 77, 'Q4 Plan', 'Q4 Plan', 'peer@example.test', 'Thread Peer', '[{\"name\":\"Extra\",\"addr\":\"extra@example.test\"}]', ?1, 'none', ?1, ?1)",
            [now],
        )
        .unwrap();

        save_contact(
            conn,
            ContactInput {
                id: None,
                display_name: "VIP Boss".into(),
                given_name: None,
                family_name: None,
                organization: None,
                title: None,
                birthday: None,
                is_vip: true,
                emails: vec!["vip@example.test".into()],
                phones: vec![],
            },
        )
        .unwrap();

        record_previous_recipients(
            conn,
            &[
                "Stale Typo <typo@example.test>".into(),
                "peer@example.test".into(),
            ],
            now - 10,
        )
        .unwrap();

        let ranked = suggest_recipients(conn, "example.test", Some(77), now, 10).unwrap();
        assert_eq!(
            ranked[0].addr, "peer@example.test",
            "same-thread participant must rank first above VIP"
        );
        assert!(ranked[0].in_thread);
        assert!(ranked
            .iter()
            .any(|r| r.addr == "vip@example.test" && r.is_vip));

        assert_eq!(
            clear_previous_recipients(conn, Some("typo@example.test")).unwrap(),
            1
        );
        assert_eq!(list_previous_recipients(conn).unwrap().len(), 1);
        assert_eq!(clear_previous_recipients(conn, None).unwrap(), 1);
        assert!(list_previous_recipients(conn).unwrap().is_empty());
    }
}
