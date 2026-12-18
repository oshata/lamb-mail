//! Apple Mail `.mbox`/`.plist`, Thunderbird profile, and vCard 3.0/4.0 importer & exporter (FR-1.7, FR-6.3, 03 §14).

use std::path::{Path, PathBuf};

use lm_blob::Blobs;
use lm_carddav::vcard::{build_vcard_from_fields, parse_vcard, VCardVersion};
use lm_ingest::{from_mime, store_bodies, thread_messages, Delivery, Ingestor, RawRetention};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::contacts::{list_contacts, save_contact, ContactInput};

const MAX_IMPORT_MESSAGE_BYTES: usize = 25 * 1024 * 1024;
const DECODE_BUDGET: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ImportedAccountHint {
    pub email: String,
    pub display_name: Option<String>,
    pub imap_host: Option<String>,
    pub imap_port: Option<i64>,
    pub smtp_host: Option<String>,
    pub smtp_port: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ImportReportDto {
    pub source_kind: String,
    pub mailbox_name: String,
    pub imported: i64,
    pub skipped_duplicates: i64,
    pub errors: i64,
    pub discovered_accounts: Vec<ImportedAccountHint>,
}

/// Split an mbox byte stream on RFC 4155 `From ` separator lines and unescape `>From `.
pub fn split_mbox_messages(bytes: &[u8]) -> Vec<Vec<u8>> {
    let text = String::from_utf8_lossy(bytes);
    let mut messages: Vec<Vec<u8>> = Vec::new();
    let mut current: Option<String> = None;

    for raw_line in text.split_inclusive('\n') {
        let stripped = raw_line.trim_end_matches(&['\r', '\n'][..]);
        if stripped.starts_with("From ") && stripped.contains(':') {
            if let Some(prev) = current.take() {
                if !prev.trim().is_empty() && prev.len() <= MAX_IMPORT_MESSAGE_BYTES {
                    messages.push(prev.into_bytes());
                }
            }
            current = Some(String::new());
            continue;
        }
        if let Some(ref mut buf) = current {
            if buf.len() + raw_line.len() > MAX_IMPORT_MESSAGE_BYTES {
                continue;
            }
            if let Some(rest) = raw_line.strip_prefix(">From ") {
                buf.push_str("From ");
                buf.push_str(rest);
            } else {
                buf.push_str(raw_line);
            }
        }
    }
    if let Some(last) = current.take() {
        if !last.trim().is_empty() && last.len() <= MAX_IMPORT_MESSAGE_BYTES {
            messages.push(last.into_bytes());
        }
    }

    // Fallback: a single raw RFC 5322 message file without `From ` envelope
    if messages.is_empty()
        && !bytes.is_empty()
        && bytes.len() <= MAX_IMPORT_MESSAGE_BYTES
        && (text.contains("From:") || text.contains("Subject:") || text.contains("Message-ID:"))
    {
        messages.push(bytes.to_vec());
    }
    messages
}

fn xml_between<'a>(src: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = src.find(&open)? + open.len();
    let end = start + src[start..].find(&close)?;
    Some(src[start..end].trim())
}

/// Extract account configuration hints from an exported Apple Mail XML plist (`Accounts.plist`).
pub fn parse_apple_mail_plist(xml: &str) -> Vec<ImportedAccountHint> {
    let mut hints = Vec::new();
    for chunk in xml.split("<dict>").skip(1) {
        let block = chunk.split("</dict>").next().unwrap_or(chunk);
        let email = extract_plist_key_str(block, "EmailAddresses")
            .or_else(|| extract_plist_key_str(block, "Username"))
            .filter(|s| s.contains('@'));
        let Some(email) = email else {
            continue;
        };
        let display_name = extract_plist_key_str(block, "FullUserName")
            .or_else(|| extract_plist_key_str(block, "AccountName"));
        let hostname = extract_plist_key_str(block, "Hostname");
        let port = extract_plist_key_int(block, "PortNumber");
        let acct_type = extract_plist_key_str(block, "AccountType").unwrap_or_default();
        let is_smtp = acct_type.to_ascii_lowercase().contains("smtp");

        hints.push(ImportedAccountHint {
            email,
            display_name,
            imap_host: if !is_smtp { hostname.clone() } else { None },
            imap_port: if !is_smtp { port } else { None },
            smtp_host: if is_smtp { hostname } else { None },
            smtp_port: if is_smtp { port } else { None },
        });
    }
    hints
}

fn extract_plist_key_str(block: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let pos = block.find(&needle)? + needle.len();
    let tail = &block[pos..];
    // Handle `<string>...</string>` or first `<string>` inside `<array>...</array>`
    xml_between(tail, "string").map(ToString::to_string)
}

fn extract_plist_key_int(block: &str, key: &str) -> Option<i64> {
    let needle = format!("<key>{key}</key>");
    let pos = block.find(&needle)? + needle.len();
    let tail = &block[pos..];
    xml_between(tail, "integer")?.parse().ok()
}

fn ensure_import_account(conn: &Connection, now_utc: i64) -> Result<i64, String> {
    if let Some(id) = conn
        .query_row("SELECT id FROM accounts ORDER BY id LIMIT 1", [], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|e| e.to_string())?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO accounts
           (uuid, display_name, email, kind, protocol_config, secret_handle,
            sync_policy, enabled, state, created_at, updated_at)
         VALUES ('local-import', 'Imported Mail', 'import@local', 'imap', '{}',
                 'import:none', '{}', 1, '{}', ?1, ?1)",
        [now_utc],
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

fn ensure_mailbox(conn: &Connection, account_id: i64, name: &str) -> Result<i64, String> {
    let clean = name.trim();
    let mb_name = if clean.is_empty() { "Imported" } else { clean };
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM mailboxes WHERE account_id = ?1 AND lower(path) = lower(?2) LIMIT 1",
            params![account_id, mb_name],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO mailboxes (account_id, name, path, delimiter)
         VALUES (?1, ?2, ?2, '/')",
        params![account_id, mb_name],
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

fn message_already_imported(
    conn: &Connection,
    account_id: i64,
    msgid: &str,
) -> Result<bool, String> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM messages WHERE account_id = ?1 AND message_id_hdr = ?2 LIMIT 1",
            params![account_id, msgid],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(exists.is_some())
}

fn ingest_mbox_bytes(
    conn: &Connection,
    blobs: &Blobs,
    account_id: i64,
    mailbox_id: i64,
    bytes: &[u8],
    now_utc: i64,
) -> Result<(i64, i64, i64), String> {
    let raw_msgs = split_mbox_messages(bytes);
    let ingestor = Ingestor::from_store(conn).map_err(|e| e.to_string())?;
    let mut batch = Vec::new();
    let mut skipped = 0i64;
    let mut errors = 0i64;

    for raw in raw_msgs {
        let parsed = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let delivery = Delivery {
            account_id,
            mailbox_ids: vec![mailbox_id],
            date_received: now_utc,
            remote_ids: Vec::new(),
            thread_id: None,
            flags: 1, // imported mail is marked read so it doesn't swamp unread counts
            flag_colours: 0,
        };
        let mut im = from_mime(&raw, &parsed, delivery, DECODE_BUDGET);
        if im.message_id_hdr.is_none() {
            let synth = lm_blob::hash(&raw);
            im.message_id_hdr = Some(format!("import-{synth}@local"));
        }
        if let Some(ref msgid) = im.message_id_hdr {
            if message_already_imported(conn, account_id, msgid)? {
                skipped += 1;
                continue;
            }
        }
        if store_bodies(
            blobs,
            &raw,
            &parsed,
            &mut im,
            RawRetention::Retain,
            DECODE_BUDGET,
        )
        .is_err()
        {
            errors += 1;
            continue;
        }
        batch.push(im);
    }

    if batch.is_empty() {
        return Ok((0, skipped, errors));
    }

    let ids = ingestor
        .ingest(conn, &batch, now_utc)
        .map_err(|e| e.to_string())?;
    let _ = thread_messages(conn, &ids);
    Ok((ids.len() as i64, skipped, errors))
}

/// Import an Apple Mail `.mbox` bundle or standard RFC 4155 `.mbox` file (FR-1.7).
pub fn import_mbox_path(
    conn: &Connection,
    blobs: &Blobs,
    path: &Path,
    mailbox_name: Option<&str>,
    now_utc: i64,
) -> Result<ImportReportDto, String> {
    if !path.exists() {
        return Err(format!("import path does not exist: {}", path.display()));
    }

    let mut discovered_accounts = Vec::new();
    let mbox_file: PathBuf = if path.is_dir() {
        // Check sibling/child plist files inside Apple Mail export directory
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            let ep = entry.path();
            if ep.extension().and_then(|s| s.to_str()) == Some("plist") {
                if let Ok(xml) = std::fs::read_to_string(&ep) {
                    discovered_accounts.extend(parse_apple_mail_plist(&xml));
                }
            }
        }
        let inner = path.join("mbox");
        if inner.is_file() {
            inner
        } else {
            return Err(format!(
                "directory {} does not contain an Apple Mail `mbox` file",
                path.display()
            ));
        }
    } else {
        if let Some(parent) = path.parent() {
            let plist = parent.join("Accounts.plist");
            if plist.is_file() {
                if let Ok(xml) = std::fs::read_to_string(&plist) {
                    discovered_accounts.extend(parse_apple_mail_plist(&xml));
                }
            }
        }
        path.to_path_buf()
    };

    let bytes = std::fs::read(&mbox_file)
        .map_err(|e| format!("failed to read {}: {e}", mbox_file.display()))?;
    let derived_name = mailbox_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| "Imported".into());

    let account_id = ensure_import_account(conn, now_utc)?;
    let mailbox_id = ensure_mailbox(conn, account_id, &derived_name)?;
    let (imported, skipped_duplicates, errors) =
        ingest_mbox_bytes(conn, blobs, account_id, mailbox_id, &bytes, now_utc)?;

    Ok(ImportReportDto {
        source_kind: "mbox".into(),
        mailbox_name: derived_name,
        imported,
        skipped_duplicates,
        errors,
        discovered_accounts,
    })
}

fn collect_thunderbird_mboxes(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            let clean = name.strip_suffix(".sbd").unwrap_or(&name);
            let sub_prefix = if prefix.is_empty() {
                clean.to_string()
            } else {
                format!("{prefix}/{clean}")
            };
            collect_thunderbird_mboxes(&p, &sub_prefix, out);
            continue;
        }
        if name.contains('.') && !name.ends_with(".mbox") {
            continue; // skip .msf, .dat, .json, .sqlite, .html, etc.
        }
        let folder_name = name.strip_suffix(".mbox").unwrap_or(&name);
        let full = if prefix.is_empty() {
            folder_name.to_string()
        } else {
            format!("{prefix}/{folder_name}")
        };
        out.push((full, p));
    }
}

/// Import mail folders from a Thunderbird profile directory (`Mail/` and `ImapMail/`).
pub fn import_thunderbird_profile(
    conn: &Connection,
    blobs: &Blobs,
    profile_dir: &Path,
    now_utc: i64,
) -> Result<ImportReportDto, String> {
    if !profile_dir.is_dir() {
        return Err(format!(
            "Thunderbird profile directory not found: {}",
            profile_dir.display()
        ));
    }
    let mut files = Vec::new();
    for root in ["Mail", "ImapMail"] {
        let sub = profile_dir.join(root);
        if sub.is_dir() {
            collect_thunderbird_mboxes(&sub, "Thunderbird", &mut files);
        }
    }
    if files.is_empty() {
        return Err("no Thunderbird mail folders found under Mail/ or ImapMail/".into());
    }

    let account_id = ensure_import_account(conn, now_utc)?;
    let mut total_imported = 0i64;
    let mut total_skipped = 0i64;
    let mut total_errors = 0i64;

    for (folder, file) in files {
        let Ok(bytes) = std::fs::read(&file) else {
            total_errors += 1;
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        let mb_id = ensure_mailbox(conn, account_id, &folder)?;
        let (imp, skip, err) = ingest_mbox_bytes(conn, blobs, account_id, mb_id, &bytes, now_utc)?;
        total_imported += imp;
        total_skipped += skip;
        total_errors += err;
    }

    Ok(ImportReportDto {
        source_kind: "thunderbird".into(),
        mailbox_name: "Thunderbird".into(),
        imported: total_imported,
        skipped_duplicates: total_skipped,
        errors: total_errors,
        discovered_accounts: Vec::new(),
    })
}

/// Export all contacts in canonical vCard 4.0 format (FR-6.3).
pub fn export_contacts_vcard(conn: &Connection) -> Result<String, String> {
    let contacts = list_contacts(conn).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(contacts.len());
    for c in contacts {
        let vc = build_vcard_from_fields(
            &c.uid,
            &c.display_name,
            c.given_name.as_deref(),
            c.family_name.as_deref(),
            c.organization.as_deref(),
            c.title.as_deref(),
            c.birthday.as_deref(),
            &c.emails,
            &c.phones,
            None,
            VCardVersion::V4,
        );
        out.push(vc.to_vcard_string(VCardVersion::V4));
    }
    Ok(out.join("\r\n"))
}

/// Import one or more vCard 3.0/4.0 records into the local address book (FR-6.3).
pub fn import_contacts_vcard(conn: &Connection, vcard_text: &str) -> Result<i64, String> {
    let norm = vcard_text.replace("\r\n", "\n");
    let mut blocks = Vec::new();
    let mut buf = String::new();
    let mut inside = false;
    for line in norm.lines() {
        let t = line.trim();
        if t.eq_ignore_ascii_case("BEGIN:VCARD") {
            inside = true;
            buf.clear();
        }
        if inside {
            buf.push_str(line);
            buf.push('\n');
        }
        if t.eq_ignore_ascii_case("END:VCARD") && inside {
            inside = false;
            blocks.push(buf.clone());
        }
    }

    let mut count = 0i64;
    for block in blocks {
        let vc = parse_vcard(&block)?;
        let display_name = vc
            .display_name
            .or_else(|| vc.emails.first().map(|e| e.value.clone()))
            .unwrap_or_else(|| "Imported Contact".into());
        save_contact(
            conn,
            ContactInput {
                id: None,
                display_name,
                given_name: vc.given_name,
                family_name: vc.family_name,
                organization: vc.organization,
                title: vc.title,
                birthday: vc.birthday,
                is_vip: false,
                emails: vc.emails.into_iter().map(|e| e.value).collect(),
                phones: vc.phones.into_iter().map(|p| p.value).collect(),
            },
        )?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::Store;
    use tempfile::TempDir;

    fn sample_mbox() -> Vec<u8> {
        b"From alice@example.com Mon Dec 15 10:00:00 2026\r\n\
From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Subject: Q4 Budget\r\n\
Message-ID: <budget-1@example.com>\r\n\
Date: Mon, 15 Dec 2026 10:00:00 +0000\r\n\
\r\n\
>From time to time we review budgets.\r\n\
From bob@example.com Mon Dec 15 11:00:00 2026\r\n\
From: Bob <bob@example.com>\r\n\
To: Alice <alice@example.com>\r\n\
Subject: Re: Q4 Budget\r\n\
In-Reply-To: <budget-1@example.com>\r\n\
References: <budget-1@example.com>\r\n\
Message-ID: <budget-2@example.com>\r\n\
Date: Mon, 15 Dec 2026 11:00:00 +0000\r\n\
\r\n\
Looks good!\r\n"
            .to_vec()
    }

    #[test]
    fn mbox_import_ingests_threads_blobs_and_deduplicates_on_reimport() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        let blobs = Blobs::open(dir.path().join("blobs")).unwrap();
        let mbox_file = dir.path().join("Archive.mbox");
        std::fs::write(&mbox_file, sample_mbox()).unwrap();

        let r1 = import_mbox_path(store.conn(), &blobs, &mbox_file, None, 1_765_800_000).unwrap();
        assert_eq!(r1.imported, 2);
        assert_eq!(r1.skipped_duplicates, 0);
        assert_eq!(r1.mailbox_name, "Archive");

        // Re-importing the exact same mbox must deduplicate both messages by Message-ID
        let r2 = import_mbox_path(store.conn(), &blobs, &mbox_file, None, 1_765_800_100).unwrap();
        assert_eq!(r2.imported, 0, "re-import must deduplicate by Message-ID");
        assert_eq!(r2.skipped_duplicates, 2);

        let body: String = store
            .conn()
            .query_row(
                "SELECT fts_body FROM messages WHERE message_id_hdr = 'budget-1@example.com'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(body.contains("From time to time"));
    }

    #[test]
    fn apple_mail_bundle_and_plist_and_thunderbird_profile_import() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        let blobs = Blobs::open(dir.path().join("blobs")).unwrap();

        let bundle = dir.path().join("Sent Messages.mbox");
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("mbox"), sample_mbox()).unwrap();
        std::fs::write(
            bundle.join("Accounts.plist"),
            r#"<plist><array><dict>
                <key>EmailAddresses</key><array><string>ada@example.org</string></array>
                <key>FullUserName</key><string>Ada Lovelace</string>
                <key>Hostname</key><string>imap.example.org</string>
                <key>PortNumber</key><integer>993</integer>
                <key>AccountType</key><string>IMAPAccount</string>
            </dict></array></plist>"#,
        )
        .unwrap();

        let rep = import_mbox_path(
            store.conn(),
            &blobs,
            &bundle,
            Some("AppleSent"),
            1_765_800_000,
        )
        .unwrap();
        assert_eq!(rep.imported, 2);
        assert_eq!(rep.discovered_accounts.len(), 1);
        assert_eq!(rep.discovered_accounts[0].email, "ada@example.org");
        assert_eq!(rep.discovered_accounts[0].imap_port, Some(993));

        // Thunderbird profile tree
        let tb = dir.path().join("tb-profile");
        let tb_mail = tb.join("Mail").join("Local Folders");
        std::fs::create_dir_all(&tb_mail).unwrap();
        std::fs::write(tb_mail.join("Inbox.msf"), b"ignore me").unwrap();
        std::fs::write(
            tb_mail.join("Projects"),
            b"From x@tb.test Mon Dec 15 12:00:00 2026\r\nFrom: x@tb.test\r\nSubject: TB\r\nMessage-ID: <tb-1@tb.test>\r\n\r\nHello TB\r\n",
        )
        .unwrap();

        let tb_rep = import_thunderbird_profile(store.conn(), &blobs, &tb, 1_765_800_050).unwrap();
        assert_eq!(tb_rep.imported, 1);
    }

    #[test]
    fn vcard_export_and_import_roundtrips_contacts_and_birthdays() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        let conn = store.conn();

        let raw_vc = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Grace Hopper\r\nN:Hopper;Grace;;;\r\nEMAIL:grace@navy.example\r\nTEL:+15550100\r\nBDAY:1906-12-09\r\nORG:US Navy\r\nEND:VCARD\r\n";
        let imported = import_contacts_vcard(conn, raw_vc).unwrap();
        assert_eq!(imported, 1);

        let (bday, addr): (Option<String>, String) = conn
            .query_row(
                "SELECT c.birthday, a.value
                   FROM contacts c
                   JOIN contact_addresses a ON a.contact_id = c.id
                  WHERE c.display_name = 'Grace Hopper' AND a.kind = 'email'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            bday.as_deref(),
            Some("1906-12-09"),
            "vcard import must populate contact_addresses and birthday"
        );
        assert_eq!(addr, "grace@navy.example");

        let exported = export_contacts_vcard(conn).unwrap();
        assert!(exported.contains("VERSION:4.0"));
        assert!(exported.contains("FN:Grace Hopper"));
        assert!(exported.contains("BDAY:1906-12-09"));
    }
}
