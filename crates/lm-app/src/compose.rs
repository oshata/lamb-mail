//! Building an RFC 5322 message — the last thing between a compose window and
//! 04 §7's queue.
//!
//! # ⚠⚠ IN RUST, NOT IN THE WEBVIEW, AND THAT IS A SECURITY DECISION
//!
//! It would be shorter to assemble the headers in TypeScript with a template
//! string. That is also how a `Subject` containing CRLF becomes a `Bcc:` the
//! user never addressed, and how a non-ASCII subject goes out as raw UTF-8 in a
//! header — the identical bug class `lm_imap::mutf7` was written to close on
//! `SELECT` the day before. ❗ Every value that reaches a header here goes
//! through [`lm_mime::encode_word`], which encodes anything outside
//! `0x20..=0x7E` and therefore cannot emit a line break.

/// The two-letter day and three-letter month names RFC 5322 §3.3 fixes.
///
/// ⚠ Not locale-dependent and must never become so: these are wire tokens, not
/// display text. A localised month name is a date no server can parse.
const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Format a unix timestamp as RFC 5322 §3.3's `date-time`, in UTC.
///
/// ⚠ UTC and `+0000` always. A local offset would need a timezone database this
/// app does not carry, and `+0000` is correct rather than merely convenient —
/// the instant is the same one either way.
///
/// ⚠⚠ The clock is a PARAMETER, for the reason `housekeeping_once` gives: a
/// function that reads `SystemTime::now()` inside cannot be tested against a
/// known date.
pub fn rfc5322_date(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);

    // Howard Hinnant's civil_from_days. ⚠ Written out rather than approximated:
    // a "close enough" date arithmetic is wrong exactly at month and leap-year
    // boundaries, which is where anyone would look last.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mth <= 2 { y + 1 } else { y };

    // ⚠ 1970-01-01 was a Thursday, which is why DAYS starts there.
    let dow = DAYS[days.rem_euclid(7) as usize];
    let mon = MONTHS[(mth - 1) as usize];
    format!("{dow}, {d:02} {mon} {year} {h:02}:{m:02}:{s:02} +0000")
}

/// A `Message-ID`, which RFC 5322 says SHOULD be present and unique.
///
/// ⚠ The right-hand side is the sender's domain rather than a made-up one: a
/// message-id whose domain does not exist is a common spam signal, and the
/// address the user is sending from is the one domain we know is real.
pub fn message_id(from: &str, unix: i64, nonce: &str) -> String {
    let domain = from
        .rsplit('@')
        .next()
        .unwrap_or("localhost")
        .trim_end_matches('>');
    format!("<{unix}.{nonce}@{domain}>")
}

pub const MAX_ATTACHMENTS_BYTES: usize = 25 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attachment {
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Outbound message fields for RFC 5322 assembly.
///
/// ⚠ Deliberately carries **no `bcc` field**: Bcc belongs strictly in the SMTP
/// envelope (`build_envelope`), never in the RFC 5322 header block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeDraft {
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub html_body: Option<String>,
    pub attachments: Vec<Attachment>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub reply_to: Option<String>,
    pub priority: Option<String>,
}

const B64_ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode bytes as RFC 2045 standard base64, wrapped at 76 characters with CRLF.
pub fn encode_base64_mime(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut raw = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        raw.push(B64_ALPHA[(n >> 18) & 0x3f] as char);
        raw.push(B64_ALPHA[(n >> 12) & 0x3f] as char);
        raw.push(if chunk.len() > 1 {
            B64_ALPHA[(n >> 6) & 0x3f] as char
        } else {
            '='
        });
        raw.push(if chunk.len() > 2 {
            B64_ALPHA[n & 0x3f] as char
        } else {
            '='
        });
    }
    let mut wrapped = String::with_capacity(raw.len() + raw.len() / 76 * 2);
    for (i, line) in raw.as_bytes().chunks(76).enumerate() {
        if i > 0 {
            wrapped.push_str("\r\n");
        }
        wrapped.push_str(std::str::from_utf8(line).unwrap_or(""));
    }
    wrapped
}

/// Decode standard base64, ignoring ASCII whitespace.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte 0x{b:02x}")),
        }
    };
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    let num_chunks = clean.len() / 4;
    for (idx, q) in clean.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == num_chunks;
        let pad = if is_last {
            match (q[2] == b'=', q[3] == b'=') {
                (true, true) => 2,
                (false, true) => 1,
                (false, false) => 0,
                (true, false) => return Err("malformed base64 padding".into()),
            }
        } else {
            if q[2] == b'=' || q[3] == b'=' {
                return Err("base64 padding before final quartet".into());
            }
            0
        };
        if q[0] == b'=' || q[1] == b'=' {
            return Err("malformed base64 padding".into());
        }
        let a = val(q[0])? as u32;
        let b = val(q[1])? as u32;
        let c = if pad < 2 { val(q[2])? as u32 } else { 0 };
        let d = if pad == 0 { val(q[3])? as u32 } else { 0 };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        if pad < 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if pad == 0 {
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

fn sanitize_mime_type(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((ty, sub)) = trimmed.split_once('/') {
        let ok = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        };
        if ok(ty) && ok(sub) {
            return format!("{}/{}", ty.to_ascii_lowercase(), sub.to_ascii_lowercase());
        }
    }
    "application/octet-stream".into()
}

fn sanitize_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\\'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "attachment.bin".into()
    } else {
        lm_mime::encode_word(trimmed)
    }
}

fn strip_msg_id(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .trim_matches(['<', '>'])
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '<' | '>') && !c.is_whitespace())
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn clean_msg_id(raw: &str) -> Option<String> {
    strip_msg_id(raw).map(|s| format!("<{s}>"))
}

/// Build the deduplicated SMTP envelope recipient list from `to`, `cc`, and `bcc`.
pub fn build_envelope(
    from: &str,
    to: &[String],
    cc: &[String],
    bcc: &[String],
) -> crate::submit::Envelope {
    let mut seen = std::collections::HashSet::new();
    let mut all = Vec::new();
    for addr in to.iter().chain(cc.iter()).chain(bcc.iter()) {
        let trimmed = addr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            all.push(trimmed.to_string());
        }
    }
    crate::submit::Envelope {
        from: from.trim().to_string(),
        to: all,
    }
}

/// Assemble a full RFC 5322 message (with optional `Cc`, `In-Reply-To`, and `References`).
pub fn build_full_message(draft: &ComposeDraft, unix: i64, nonce: &str) -> Vec<u8> {
    // ⚠⚠ EVERY header value goes through `encode_word` (or `clean_msg_id`).
    // That makes CRLF injection into headers impossible.
    let from_h = lm_mime::encode_word(&draft.from);
    let subject_h = lm_mime::encode_word(&draft.subject);

    let mut head = format!("From: {from_h}\r\n");

    if !draft.to.is_empty() {
        let to_h = draft
            .to
            .iter()
            .map(|t| lm_mime::encode_word(t))
            .collect::<Vec<_>>()
            .join(", ");
        head.push_str(&format!("To: {to_h}\r\n"));
    } else if draft.cc.is_empty() {
        head.push_str("To: undisclosed-recipients:;\r\n");
    }

    if !draft.cc.is_empty() {
        let cc_h = draft
            .cc
            .iter()
            .map(|c| lm_mime::encode_word(c))
            .collect::<Vec<_>>()
            .join(", ");
        head.push_str(&format!("Cc: {cc_h}\r\n"));
    }

    head.push_str(&format!(
        "Subject: {subject_h}\r\n\
         Date: {}\r\n\
         Message-ID: {}\r\n",
        rfc5322_date(unix),
        message_id(&draft.from, unix, nonce),
    ));

    if let Some(rt) = draft
        .reply_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        head.push_str(&format!("Reply-To: {}\r\n", lm_mime::encode_word(rt)));
    }

    match draft
        .priority
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("high") => head.push_str("X-Priority: 1\r\nImportance: High\r\n"),
        Some("low") => head.push_str("X-Priority: 5\r\nImportance: Low\r\n"),
        _ => {}
    }

    if let Some(irt) = draft.in_reply_to.as_deref().and_then(clean_msg_id) {
        head.push_str(&format!("In-Reply-To: {irt}\r\n"));
    }

    let refs: Vec<String> = draft
        .references
        .iter()
        .filter_map(|r| clean_msg_id(r))
        .collect();
    if !refs.is_empty() {
        head.push_str(&format!("References: {}\r\n", refs.join(" ")));
    }

    head.push_str("MIME-Version: 1.0\r\n");

    let html = draft.html_body.as_deref().filter(|h| !h.trim().is_empty());

    let mut out = head.into_bytes();

    match (html, draft.attachments.is_empty()) {
        (None, true) => {
            append_text_part(&mut out, "text/plain; charset=utf-8", &draft.body);
        }
        (Some(h), true) => {
            let alt = format!("----=_lm_alt_{unix}_{nonce}");
            append_alternative_part(&mut out, &draft.body, h, &alt);
        }
        (html_opt, false) => {
            let mix = format!("----=_lm_mix_{unix}_{nonce}");
            out.extend_from_slice(
                format!("Content-Type: multipart/mixed; boundary=\"{mix}\"\r\n\r\n").as_bytes(),
            );
            out.extend_from_slice(format!("--{mix}\r\n").as_bytes());
            if let Some(h) = html_opt {
                let alt = format!("----=_lm_alt_{unix}_{nonce}");
                append_alternative_part(&mut out, &draft.body, h, &alt);
            } else {
                append_text_part(&mut out, "text/plain; charset=utf-8", &draft.body);
            }
            for att in &draft.attachments {
                let mime = sanitize_mime_type(&att.mime_type);
                let fname = sanitize_filename(&att.filename);
                let b64 = encode_base64_mime(&att.bytes);
                out.extend_from_slice(format!("--{mix}\r\n").as_bytes());
                out.extend_from_slice(
                    format!(
                        "Content-Type: {mime}; name=\"{fname}\"\r\n\
                         Content-Disposition: attachment; filename=\"{fname}\"\r\n\
                         Content-Transfer-Encoding: base64\r\n\
                         \r\n"
                    )
                    .as_bytes(),
                );
                if !b64.is_empty() {
                    out.extend_from_slice(b64.as_bytes());
                    out.extend_from_slice(b"\r\n");
                }
            }
            out.extend_from_slice(format!("--{mix}--\r\n").as_bytes());
        }
    }

    out
}

fn append_text_part(out: &mut Vec<u8>, content_type: &str, body: &str) {
    // ⚠ A body that is pure ASCII is `7bit`; anything else needs `8bit`, which
    // requires the server to advertise `8BITMIME`.
    let cte = if body.is_ascii() { "7bit" } else { "8bit" };
    // ⚠ CRLF throughout: RFC 5322 line endings are CRLF, and `lm-smtp` does the
    // dot-stuffing but not the line-ending conversion.
    let normalised = body.replace("\r\n", "\n").replace('\n', "\r\n");
    out.extend_from_slice(
        format!(
            "Content-Type: {content_type}\r\n\
             Content-Transfer-Encoding: {cte}\r\n\
             \r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(normalised.as_bytes());
    if !normalised.ends_with("\r\n") {
        out.extend_from_slice(b"\r\n");
    }
}

fn append_alternative_part(out: &mut Vec<u8>, plain: &str, html: &str, boundary: &str) {
    out.extend_from_slice(
        format!("Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n").as_bytes(),
    );
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    append_text_part(out, "text/plain; charset=utf-8", plain);
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    let wrapped_html = format!("<!DOCTYPE html><html><body>{html}</body></html>");
    append_text_part(out, "text/html; charset=utf-8", &wrapped_html);
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
}

/// Assemble the message.
///
/// ⚠ `to` is the envelope recipient list AND what goes in the `To:` header
/// here, because this builder is only used for the simple case. ❗ When Bcc
/// exists they must diverge — the envelope carries the Bcc'd address and the
/// header must not — and that divergence is exactly why
/// `lm_store::operations`' `Submit` keeps the envelope in `target` separately
/// from the message in `payload`.
#[cfg(test)]
pub fn build_message(
    from: &str,
    to: &[String],
    subject: &str,
    body: &str,
    unix: i64,
    nonce: &str,
) -> Vec<u8> {
    build_full_message(
        &ComposeDraft {
            from: from.to_string(),
            to: to.to_vec(),
            cc: Vec::new(),
            subject: subject.to_string(),
            body: body.to_string(),
            html_body: None,
            attachments: Vec::new(),
            in_reply_to: None,
            references: Vec::new(),
            reply_to: None,
            priority: None,
        },
        unix,
        nonce,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyMode {
    Reply,
    ReplyAll,
    Forward,
}

impl ReplyMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "reply" => Some(Self::Reply),
            "reply_all" => Some(Self::ReplyAll),
            "forward" => Some(Self::Forward),
            _ => None,
        }
    }
}

/// Pre-filled fields handed to `<Compose/>` when replying or forwarding.
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ComposeSeed {
    pub account_id: i64,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
}

#[derive(serde::Deserialize, Default)]
struct StoredAddr {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    addr: Option<String>,
}

fn parse_addrs(json: Option<&str>) -> Vec<StoredAddr> {
    let Some(raw) = json else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<StoredAddr>>(raw).unwrap_or_default()
}

fn addrs_only(list: &[StoredAddr]) -> Vec<String> {
    list.iter()
        .filter_map(|a| a.addr.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn format_addrs(list: &[StoredAddr]) -> String {
    list.iter()
        .filter_map(|a| {
            let addr = a.addr.as_deref()?.trim();
            if addr.is_empty() {
                return None;
            }
            match a.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                Some(name) => Some(format!("{name} <{addr}>")),
                None => Some(addr.to_string()),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn prefix_subject(orig: &str, mode: ReplyMode) -> String {
    let trimmed = orig.trim();
    let lower = trimmed.to_ascii_lowercase();
    match mode {
        ReplyMode::Reply | ReplyMode::ReplyAll => {
            if lower.starts_with("re:") {
                trimmed.to_string()
            } else {
                format!("Re: {trimmed}")
            }
        }
        ReplyMode::Forward => {
            if lower.starts_with("fwd:") || lower.starts_with("fw:") {
                trimmed.to_string()
            } else {
                format!("Fwd: {trimmed}")
            }
        }
    }
}

fn extract_plain_body(
    conn: &rusqlite::Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    fts_body: Option<&str>,
    preview: Option<&str>,
) -> Result<String, lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    let hash: Option<String> = conn
        .query_row(
            "SELECT blob_hash FROM message_parts
              WHERE message_id = ?1
                AND LOWER(mime_type) = 'text/plain'
                AND blob_hash IS NOT NULL
              ORDER BY part_path
              LIMIT 1",
            [message_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(h) = hash {
        if let Ok(bytes) = blobs.get(&h) {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    if let Some(fts) = fts_body.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(fts.to_string());
    }
    Ok(preview.unwrap_or("").trim().to_string())
}

/// Build a [`ComposeSeed`] from a stored message for Reply, Reply All, or Forward.
pub fn draft_from_message(
    conn: &rusqlite::Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    mode: ReplyMode,
) -> Result<Option<ComposeSeed>, lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    struct Row {
        account_id: i64,
        self_email: String,
        message_id_hdr: Option<String>,
        references_hdr: Option<String>,
        subject: Option<String>,
        sender_addr: Option<String>,
        sender_display: String,
        to_addrs: Option<String>,
        cc_addrs: Option<String>,
        reply_to_addrs: Option<String>,
        date_sent: Option<i64>,
        date_received: i64,
        fts_body: Option<String>,
        preview: Option<String>,
    }

    let row: Option<Row> = conn
        .query_row(
            "SELECT m.account_id, a.email, m.message_id_hdr, m.references_hdr, m.subject,
                    m.sender_addr, m.sender_display, m.to_addrs, m.cc_addrs,
                    m.reply_to_addrs, m.date_sent, m.date_received, m.fts_body, m.preview
               FROM messages m
               JOIN accounts a ON a.id = m.account_id
              WHERE m.id = ?1",
            [message_id],
            |r| {
                Ok(Row {
                    account_id: r.get(0)?,
                    self_email: r.get(1)?,
                    message_id_hdr: r.get(2)?,
                    references_hdr: r.get(3)?,
                    subject: r.get(4)?,
                    sender_addr: r.get(5)?,
                    sender_display: r.get(6)?,
                    to_addrs: r.get(7)?,
                    cc_addrs: r.get(8)?,
                    reply_to_addrs: r.get(9)?,
                    date_sent: r.get(10)?,
                    date_received: r.get(11)?,
                    fts_body: r.get(12)?,
                    preview: r.get(13)?,
                })
            },
        )
        .optional()?;
    let Some(r) = row else {
        return Ok(None);
    };

    let to_parsed = parse_addrs(r.to_addrs.as_deref());
    let cc_parsed = parse_addrs(r.cc_addrs.as_deref());
    let reply_to = addrs_only(&parse_addrs(r.reply_to_addrs.as_deref()));

    let primary_reply = if !reply_to.is_empty() {
        reply_to
    } else {
        r.sender_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_string()])
            .unwrap_or_default()
    };

    let (to, cc) = match mode {
        ReplyMode::Reply => (primary_reply, Vec::new()),
        ReplyMode::ReplyAll => {
            let self_lc = r.self_email.trim().to_ascii_lowercase();
            let mut seen: std::collections::HashSet<String> = primary_reply
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect();
            let mut cc_out = Vec::new();
            for addr in addrs_only(&to_parsed)
                .into_iter()
                .chain(addrs_only(&cc_parsed))
            {
                let lc = addr.to_ascii_lowercase();
                if lc == self_lc || !seen.insert(lc) {
                    continue;
                }
                cc_out.push(addr);
            }
            (primary_reply, cc_out)
        }
        ReplyMode::Forward => (Vec::new(), Vec::new()),
    };

    let orig_subject = r.subject.as_deref().unwrap_or("");
    let subject = prefix_subject(orig_subject, mode);

    let (in_reply_to, references) = match mode {
        ReplyMode::Reply | ReplyMode::ReplyAll => {
            let irt = r.message_id_hdr.as_deref().and_then(strip_msg_id);
            let mut refs: Vec<String> = r
                .references_hdr
                .as_deref()
                .unwrap_or("")
                .split_whitespace()
                .filter_map(strip_msg_id)
                .collect();
            if let Some(ref id) = irt {
                if !refs.iter().any(|existing| existing == id) {
                    refs.push(id.clone());
                }
            }
            (irt, refs)
        }
        ReplyMode::Forward => (None, Vec::new()),
    };

    let plain = extract_plain_body(
        conn,
        blobs,
        message_id,
        r.fts_body.as_deref(),
        r.preview.as_deref(),
    )?;
    let ts = r.date_sent.unwrap_or(r.date_received);
    let date_str = rfc5322_date(ts);

    let body = match mode {
        ReplyMode::Reply | ReplyMode::ReplyAll => {
            let quoted = plain
                .lines()
                .map(|line| {
                    if line.is_empty() {
                        ">".to_string()
                    } else {
                        format!("> {line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("\n\nOn {date_str}, {} wrote:\n{quoted}", r.sender_display)
        }
        ReplyMode::Forward => {
            let to_line = format_addrs(&to_parsed);
            format!(
                "\n\n---------- Forwarded message ----------\n\
                 From: {}\n\
                 Date: {date_str}\n\
                 Subject: {}\n\
                 To: {to_line}\n\n\
                 {plain}",
                r.sender_display,
                orig_subject.trim()
            )
        }
    };

    Ok(Some(ComposeSeed {
        account_id: r.account_id,
        to,
        cc,
        subject,
        body,
        in_reply_to,
        references,
    }))
}

#[derive(serde::Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SavedDraft {
    pub id: i64,
    pub account_id: i64,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body_plain: String,
    pub body_html: Option<String>,
    pub rich_text: bool,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub remote_synced_at: Option<i64>,
    pub updated_at: i64,
}

impl SavedDraft {
    pub fn from_record(rec: lm_store::drafts::DraftRecord) -> Self {
        Self {
            id: rec.id,
            account_id: rec.account_id,
            to: serde_json::from_str(&rec.to_addrs).unwrap_or_default(),
            cc: serde_json::from_str(&rec.cc_addrs).unwrap_or_default(),
            bcc: serde_json::from_str(&rec.bcc_addrs).unwrap_or_default(),
            subject: rec.subject,
            body_plain: rec.body_plain,
            body_html: rec.body_html,
            rich_text: rec.rich_text,
            in_reply_to: rec.in_reply_to,
            references: serde_json::from_str(&rec.references_hdr).unwrap_or_default(),
            remote_synced_at: rec.remote_synced_at,
            updated_at: rec.updated_at,
        }
    }
}

pub fn drafts_mailbox(
    conn: &rusqlite::Connection,
    account_id: i64,
) -> Result<Option<(i64, String)>, lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            "SELECT id, path FROM mailboxes WHERE account_id = ?1 AND role = 'drafts' ORDER BY id LIMIT 1",
            [account_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?)
}

/// Queue an IMAP `APPEND` of the draft to the account's remote `Drafts` folder.
pub fn enqueue_draft_remote_sync(
    conn: &rusqlite::Connection,
    draft_id: i64,
    account_id: i64,
    draft: &ComposeDraft,
    now: i64,
) -> Result<Option<(i64, i64)>, lm_store::StoreError> {
    let Some((drafts_mb_id, path)) = drafts_mailbox(conn, account_id)? else {
        return Ok(None);
    };
    let raw = build_full_message(draft, now, &format!("draft-{draft_id}-{now}"));
    let target = serde_json::to_string(&crate::imap_ops::AppendTarget {
        mailbox: path,
        flags: vec!["\\Draft".into(), "\\Seen".into()],
    })
    .map_err(|e| {
        lm_store::StoreError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    })?;
    let idempotency_key = format!("draft-sync:{draft_id}:{}", lm_blob::hash(&raw));
    let out = lm_store::operations::enqueue(
        conn,
        lm_store::operations::NewOperation {
            account_id,
            mailbox_id: Some(drafts_mb_id),
            kind: lm_store::operations::OpKind::Append,
            target,
            payload: raw,
            idempotency_key,
        },
        now,
    )?;
    lm_store::drafts::mark_remote_synced(conn, draft_id, now)?;
    Ok(Some((out.id, drafts_mb_id)))
}

/// Read the default plain-text signature for `account_id`, if non-empty.
pub fn get_account_signature(
    conn: &rusqlite::Connection,
    account_id: i64,
) -> Result<Option<String>, lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    let sig: Option<Option<String>> = conn
        .query_row(
            "SELECT signature_text
               FROM identities
              WHERE account_id = ?1
              ORDER BY is_default DESC, id ASC
              LIMIT 1",
            [account_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?;
    Ok(sig
        .flatten()
        .map(|s| s.trim_end().to_string())
        .filter(|s| !s.trim().is_empty()))
}

/// Save the default plain-text signature for `account_id`, updating or inserting its identity row.
pub fn set_account_signature(
    conn: &rusqlite::Connection,
    account_id: i64,
    signature_text: &str,
) -> Result<(), lm_store::StoreError> {
    use rusqlite::OptionalExtension;
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id
               FROM identities
              WHERE account_id = ?1
              ORDER BY is_default DESC, id ASC
              LIMIT 1",
            [account_id],
            |r| r.get(0),
        )
        .optional()?;
    let trimmed = signature_text.trim_end();
    if let Some(id) = existing {
        conn.execute(
            "UPDATE identities SET signature_text = ?2 WHERE id = ?1",
            rusqlite::params![id, trimmed],
        )?;
        return Ok(());
    }
    let (display_name, email): (String, String) = conn.query_row(
        "SELECT display_name, email FROM accounts WHERE id = ?1",
        [account_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    conn.execute(
        "INSERT INTO identities
           (account_id, display_name, email, signature_text, is_default)
         VALUES (?1, ?2, ?3, ?4, 1)",
        rusqlite::params![account_id, display_name, email, trimmed],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_matches_known_vectors() {
        // ⚠ Three dates anyone can check, spanning a leap year and a century
        // rule, because "close enough" date arithmetic is wrong exactly at the
        // boundaries and nowhere else.
        assert_eq!(rfc5322_date(0), "Thu, 01 Jan 1970 00:00:00 +0000");
        assert_eq!(rfc5322_date(946_684_800), "Sat, 01 Jan 2000 00:00:00 +0000");
        assert_eq!(
            rfc5322_date(1_234_567_890),
            "Fri, 13 Feb 2009 23:31:30 +0000"
        );
    }

    #[test]
    fn a_leap_day_is_not_off_by_one() {
        // 2024-02-29 was a Thursday.
        assert_eq!(
            rfc5322_date(1_709_164_800),
            "Thu, 29 Feb 2024 00:00:00 +0000"
        );
        // And the day after it.
        assert_eq!(
            rfc5322_date(1_709_251_200),
            "Fri, 01 Mar 2024 00:00:00 +0000"
        );
    }

    #[test]
    fn a_crlf_in_any_header_value_cannot_reach_the_header_block() {
        // ❗❗ THE INJECTION ROW. A subject or a display name carrying CRLF would
        // otherwise end the header and start whatever came next.
        let msg = build_message(
            "me@example.test",
            &["you@example.test".into()],
            "Hi\r\nBcc: attacker@example.test",
            "body",
            0,
            "n",
        );
        let text = String::from_utf8_lossy(&msg);
        let head = text.split("\r\n\r\n").next().expect("a head");
        // ⚠⚠ A LINE TEST, NOT A SUBSTRING TEST, AND THE FIRST DRAFT GOT THAT
        // WRONG. `Bcc:` appears inside the encoded word as literal text —
        // `=?UTF-8?Q?Hi=0D=0ABcc:_attacker@...?=` — which is exactly correct:
        // it is DATA. Asserting the substring is absent would demand the
        // encoder mangle the user's text as well as neutralise it.
        // ❗ What must be absent is a HEADER: a line that begins with it.
        assert!(
            !head.lines().any(|l| l.starts_with("Bcc:")),
            "an injected header reached the head: {head:?}"
        );
        assert!(
            head.contains("=0D=0A"),
            "the CRLF must be encoded: {head:?}"
        );
        // ⚠ And the head is exactly the eight headers this builder writes.
        assert_eq!(head.lines().count(), 8, "unexpected header lines: {head:?}");
    }

    #[test]
    fn a_non_ascii_subject_is_encoded_and_the_body_declares_8bit() {
        let msg = build_message(
            "me@example.test",
            &["you@example.test".into()],
            "Caf\u{e9}",
            "Caf\u{e9} body",
            0,
            "n",
        );
        let text = String::from_utf8_lossy(&msg);
        assert!(text.contains("Subject: =?UTF-8?Q?"), "{text}");
        // ⚠ The RAW subject must not appear — that is the mutf7/SELECT bug in
        // its RFC 5322 form.
        assert!(
            !text.contains("Subject: Caf\u{e9}"),
            "raw UTF-8 reached a header: {text}"
        );
        assert!(text.contains("Content-Transfer-Encoding: 8bit"), "{text}");
    }

    #[test]
    fn an_ascii_message_is_declared_7bit_and_left_readable() {
        let msg = build_message(
            "me@example.test",
            &["you@example.test".into()],
            "Lunch",
            "See you at one.",
            0,
            "n",
        );
        let text = String::from_utf8_lossy(&msg);
        assert!(text.contains("Subject: Lunch"), "{text}");
        assert!(text.contains("Content-Transfer-Encoding: 7bit"), "{text}");
    }

    #[test]
    fn the_body_ends_crlf_and_bare_newlines_are_converted() {
        let msg = build_message("me@e.test", &["you@e.test".into()], "s", "one\ntwo", 0, "n");
        let text = String::from_utf8_lossy(&msg);
        let body = text.split("\r\n\r\n").nth(1).expect("a body");
        assert_eq!(body, "one\r\ntwo\r\n", "got {body:?}");
    }

    #[test]
    fn the_message_id_uses_the_senders_own_domain() {
        // ⚠ A made-up domain is a common spam signal; the sending address is the
        // one domain we know exists.
        assert_eq!(
            message_id("me@example.test", 42, "abc"),
            "<42.abc@example.test>"
        );
    }

    #[test]
    fn the_head_and_body_are_separated_by_exactly_one_blank_line() {
        let msg = build_message("a@b.test", &["c@d.test".into()], "s", "b", 0, "n");
        let text = String::from_utf8_lossy(&msg);
        assert_eq!(
            text.matches("\r\n\r\n").count(),
            1,
            "a second blank line would put headers in the body: {text:?}"
        );
    }

    #[test]
    fn bcc_reaches_smtp_envelope_and_never_appears_in_rfc5322_headers() {
        let env = build_envelope(
            "me@example.test",
            &["to@example.test".into()],
            &["cc@example.test".into()],
            &["secret-bcc@example.test".into(), "TO@example.test".into()],
        );
        assert!(
            env.to.iter().any(|r| r == "secret-bcc@example.test"),
            "envelope must include bcc recipients: {env:?}"
        );
        assert_eq!(
            env.to.len(),
            3,
            "envelope should deduplicate case-insensitively"
        );

        let msg = build_full_message(
            &ComposeDraft {
                from: "me@example.test".into(),
                to: vec!["to@example.test".into()],
                cc: vec!["cc@example.test".into()],
                subject: "Subj".into(),
                body: "Body".into(),
                ..Default::default()
            },
            0,
            "n",
        );
        let text = String::from_utf8_lossy(&msg);
        assert!(!text.contains("secret-bcc@example.test"));
        assert!(!text.contains("Bcc:"));
    }

    #[test]
    fn cc_and_threading_headers_are_emitted_and_sanitized_against_crlf() {
        let msg = build_full_message(
            &ComposeDraft {
                from: "me@example.test".into(),
                to: vec!["to@example.test".into()],
                cc: vec!["cc@example.test".into()],
                subject: "Re: Subj".into(),
                body: "Hello".into(),
                in_reply_to: Some("parent@example.test\r\nX-Injected: evil".into()),
                references: vec!["<root@example.test>".into(), "parent@example.test".into()],
                ..Default::default()
            },
            0,
            "n",
        );
        let text = String::from_utf8_lossy(&msg);
        let head = text.split("\r\n\r\n").next().expect("head");
        assert!(head.lines().any(|l| l == "Cc: cc@example.test"), "{head}");
        assert!(
            head.lines()
                .any(|l| l.starts_with("In-Reply-To: <parent@example.test")),
            "In-Reply-To must be emitted and sanitized: {head}"
        );
        assert!(
            !head.lines().any(|l| l.starts_with("X-Injected:")),
            "CRLF injection in In-Reply-To must be stripped: {head}"
        );
        assert!(
            head.lines()
                .any(|l| l == "References: <root@example.test> <parent@example.test>"),
            "{head}"
        );
    }

    fn seed_compose_store() -> (tempfile::TempDir, lm_store::Store, lm_blob::Blobs) {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let s = lm_store::Store::open(dir.path().join("store.db")).expect("open");
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        let c = s.conn();
        c.execute_batch(
            "INSERT INTO accounts
               (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                sync_policy, state, created_at, updated_at)
             VALUES (1,'u','Me','me@example.test','imap','{}','h','{}','{}',0,0);
             INSERT INTO messages
               (id, account_id, message_id_hdr, references_hdr, subject, sender_name,
                sender_addr, sender_display, to_addrs, cc_addrs, reply_to_addrs,
                date_sent, date_received, body_state, flags, fts_body, preview,
                created_at, updated_at)
             VALUES
               (42, 1, 'orig-id@remote.test', '<root@remote.test>', 'Project Update',
                'Alice', 'alice@remote.test', 'Alice <alice@remote.test>',
                '[{\"name\":\"Me\",\"addr\":\"me@example.test\"},{\"name\":\"Bob\",\"addr\":\"bob@remote.test\"}]',
                '[{\"name\":\"Carol\",\"addr\":\"carol@remote.test\"}]',
                '[{\"name\":\"ReplyDesk\",\"addr\":\"desk@remote.test\"}]',
                1709164800, 1709164800, 'full', 0, 'FTS fallback text', 'Preview text', 0, 0);",
        )
        .expect("seed");
        (dir, s, blobs)
    }

    #[test]
    fn reply_uses_reply_to_over_from_prefixes_re_and_sets_threading_headers() {
        let (_d, s, blobs) = seed_compose_store();
        let seed = draft_from_message(s.conn(), &blobs, 42, ReplyMode::Reply)
            .expect("draft")
            .expect("seed");
        assert_eq!(seed.to, vec!["desk@remote.test"]);
        assert!(seed.cc.is_empty());
        assert_eq!(seed.subject, "Re: Project Update");
        assert_eq!(seed.in_reply_to.as_deref(), Some("orig-id@remote.test"));
        assert_eq!(
            seed.references,
            vec!["root@remote.test", "orig-id@remote.test"]
        );
        assert!(seed.body.contains("> FTS fallback text"));
    }

    #[test]
    fn reply_does_not_double_prefix_re() {
        let (_d, s, blobs) = seed_compose_store();
        s.conn()
            .execute(
                "UPDATE messages SET subject = 'Re: Already' WHERE id = 42",
                [],
            )
            .unwrap();
        let seed = draft_from_message(s.conn(), &blobs, 42, ReplyMode::Reply)
            .expect("draft")
            .expect("seed");
        assert_eq!(seed.subject, "Re: Already");
    }

    #[test]
    fn reply_all_includes_other_recipients_in_cc_and_excludes_self() {
        let (_d, s, blobs) = seed_compose_store();
        let seed = draft_from_message(s.conn(), &blobs, 42, ReplyMode::ReplyAll)
            .expect("draft")
            .expect("seed");
        assert_eq!(seed.to, vec!["desk@remote.test"]);
        assert_eq!(
            seed.cc,
            vec!["bob@remote.test", "carol@remote.test"],
            "ReplyAll Cc must include other recipients and exclude self"
        );
    }

    #[test]
    fn forward_leaves_recipients_empty_prefixes_fwd_and_omits_threading_headers() {
        let (_d, s, blobs) = seed_compose_store();
        let seed = draft_from_message(s.conn(), &blobs, 42, ReplyMode::Forward)
            .expect("draft")
            .expect("seed");
        assert!(seed.to.is_empty());
        assert!(seed.cc.is_empty());
        assert_eq!(seed.subject, "Fwd: Project Update");
        assert!(seed.in_reply_to.is_none());
        assert!(seed.references.is_empty());
        assert!(seed
            .body
            .contains("---------- Forwarded message ----------"));
        assert!(seed.body.contains("From: Alice <alice@remote.test>"));
        assert!(seed.body.contains("FTS fallback text"));
    }

    #[test]
    fn draft_prefers_text_plain_blob_and_falls_back_to_fts_body() {
        let (_d, s, blobs) = seed_compose_store();
        let hash = blobs.put(b"Line one\n\nLine three").expect("put blob");
        s.conn()
            .execute(
                "INSERT INTO message_parts (message_id, part_path, mime_type, size_bytes, blob_hash)
                 VALUES (42, '1', 'text/plain', 19, ?1)",
                [&hash],
            )
            .unwrap();
        let seed = draft_from_message(s.conn(), &blobs, 42, ReplyMode::Reply)
            .expect("draft")
            .expect("seed");
        assert!(seed.body.contains("> Line one\n>\n> Line three"));
        assert!(!seed.body.contains("FTS fallback text"));
    }

    #[test]
    fn base64_encode_decode_round_trips_and_wraps_at_76_chars() {
        let data: Vec<u8> = (0u8..=255).collect();
        let encoded = encode_base64_mime(&data);
        for line in encoded.split("\r\n") {
            assert!(line.len() <= 76, "line exceeded 76 chars: {}", line.len());
        }
        let decoded = decode_base64(&encoded).expect("decode");
        assert_eq!(decoded, data);
        assert_eq!(decode_base64("").expect("empty"), Vec::<u8>::new());
        assert!(decode_base64("abc").is_err());
        assert!(decode_base64("ab=c").is_err());
    }

    #[test]
    fn rich_text_produces_multipart_alternative_with_plain_and_html_and_parses_via_lm_mime() {
        let raw = build_full_message(
            &ComposeDraft {
                from: "me@example.test".into(),
                to: vec!["you@example.test".into()],
                subject: "Rich".into(),
                body: "Hello bold".into(),
                html_body: Some("Hello <b>bold</b>".into()),
                ..Default::default()
            },
            42,
            "alt1",
        );
        let msg = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        let walked = msg.root.walk();
        let types: Vec<String> = walked.iter().map(|p| p.content_type.full()).collect();
        assert!(
            types.iter().any(|t| t == "text/plain"),
            "multipart/alternative must include a text/plain part: {types:?}"
        );
        assert!(
            types.iter().any(|t| t == "text/html"),
            "multipart/alternative must include a text/html part: {types:?}"
        );
        let plain_part = walked
            .iter()
            .find(|p| p.content_type.full() == "text/plain")
            .unwrap();
        let html_part = walked
            .iter()
            .find(|p| p.content_type.full() == "text/html")
            .unwrap();
        let mut budget = 1024 * 1024;
        let (plain_bytes, _) = lm_mime::decode_body(&raw, plain_part, &mut budget);
        let (html_bytes, _) = lm_mime::decode_body(&raw, html_part, &mut budget);
        assert_eq!(String::from_utf8_lossy(&plain_bytes).trim(), "Hello bold");
        assert!(String::from_utf8_lossy(&html_bytes).contains("Hello <b>bold</b>"));
    }

    #[test]
    fn attachments_produce_multipart_mixed_with_base64_and_parse_back_identically() {
        let payload = vec![0x00, 0xFF, 0x10, 0x89, 0x50, 0x4E, 0x47];
        let raw = build_full_message(
            &ComposeDraft {
                from: "me@example.test".into(),
                to: vec!["you@example.test".into()],
                subject: "File".into(),
                body: "See attached.".into(),
                attachments: vec![Attachment {
                    filename: "pic.png".into(),
                    mime_type: "image/png".into(),
                    bytes: payload.clone(),
                }],
                ..Default::default()
            },
            42,
            "mix1",
        );
        let msg = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        assert_eq!(msg.root.content_type.full(), "multipart/mixed");
        let walked = msg.root.walk();
        let att_part = walked
            .iter()
            .find(|p| p.content_type.full() == "image/png")
            .expect("attachment part");
        assert_eq!(att_part.filename.as_deref(), Some("pic.png"));
        let mut budget = 1024 * 1024;
        let (decoded, _) = lm_mime::decode_body(&raw, att_part, &mut budget);
        assert_eq!(decoded, payload);
    }

    #[test]
    fn rich_text_with_attachments_nests_alternative_inside_mixed() {
        let raw = build_full_message(
            &ComposeDraft {
                from: "me@example.test".into(),
                to: vec!["you@example.test".into()],
                subject: "Both".into(),
                body: "Plain".into(),
                html_body: Some("<p>Rich</p>".into()),
                attachments: vec![Attachment {
                    filename: "doc.txt".into(),
                    mime_type: "text/plain".into(),
                    bytes: b"hello".to_vec(),
                }],
                ..Default::default()
            },
            42,
            "both1",
        );
        let msg = lm_mime::parse_message(&raw, lm_mime::Limits::default());
        assert_eq!(msg.root.content_type.full(), "multipart/mixed");
        let walked = msg.root.walk();
        assert!(walked
            .iter()
            .any(|p| p.content_type.full() == "multipart/alternative"));
        assert!(walked.iter().any(|p| p.content_type.full() == "text/html"));
        assert!(walked
            .iter()
            .any(|p| p.filename.as_deref() == Some("doc.txt")));
    }

    #[test]
    fn attachment_filename_with_crlf_or_quotes_cannot_inject_headers() {
        let raw = build_full_message(
            &ComposeDraft {
                from: "me@example.test".into(),
                to: vec!["you@example.test".into()],
                subject: "Evil".into(),
                body: "Body".into(),
                attachments: vec![Attachment {
                    filename: "../../bad\"\r\nX-Injected: evil.txt".into(),
                    mime_type: "text/plain\r\nX-Bad: 1".into(),
                    bytes: b"data".to_vec(),
                }],
                ..Default::default()
            },
            42,
            "sec1",
        );
        let text = String::from_utf8_lossy(&raw);
        assert!(!text.lines().any(|l| l.starts_with("X-Injected:")));
        assert!(!text.lines().any(|l| l.starts_with("X-Bad:")));
        assert!(text.contains("Content-Type: application/octet-stream;"));
    }

    #[test]
    fn enqueue_draft_remote_sync_queues_draft_seen_append_and_stamps_remote_synced_at() {
        let (_d, store, _blobs) = seed_compose_store();
        let conn = store.conn();
        conn.execute(
            "INSERT INTO mailboxes (id, account_id, name, path, role, role_source)
             VALUES (10, 1, 'Drafts', 'Drafts', 'drafts', 'special-use')",
            [],
        )
        .expect("seed drafts mailbox");

        let draft_id = lm_store::drafts::upsert(
            conn,
            &lm_store::drafts::NewOrUpdateDraft {
                id: None,
                account_id: 1,
                to_addrs: r#"["you@example.test"]"#.into(),
                cc_addrs: "[]".into(),
                bcc_addrs: "[]".into(),
                subject: "Work in progress".into(),
                body_plain: "Half typed".into(),
                body_html: None,
                rich_text: false,
                in_reply_to: None,
                references_hdr: "[]".into(),
            },
            1_788_000_000,
        )
        .expect("upsert draft");

        let queued = enqueue_draft_remote_sync(
            conn,
            draft_id,
            1,
            &ComposeDraft {
                from: "me@example.test".into(),
                to: vec!["you@example.test".into()],
                subject: "Work in progress".into(),
                body: "Half typed".into(),
                ..Default::default()
            },
            1_788_000_030,
        )
        .expect("enqueue")
        .expect("queued");
        assert_eq!(queued.1, 10);

        let (kind, mb, target): (String, Option<i64>, String) = conn
            .query_row(
                "SELECT kind, mailbox_id, target FROM operations WHERE id = ?1",
                [queued.0],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("read append");
        assert_eq!(kind, lm_store::operations::OpKind::Append.as_str());
        assert_eq!(mb, Some(10));
        let parsed: crate::imap_ops::AppendTarget =
            serde_json::from_str(&target).expect("structured target");
        assert_eq!(parsed.mailbox, "Drafts");
        assert_eq!(
            parsed.flags,
            vec!["\\Draft".to_string(), "\\Seen".to_string()]
        );

        let got = lm_store::drafts::get(conn, draft_id)
            .expect("get")
            .expect("draft");
        assert_eq!(got.remote_synced_at, Some(1_788_000_030));
    }

    #[test]
    fn account_signature_round_trips_through_identities_table() {
        let (_d, store, _blobs) = seed_compose_store();
        let conn = store.conn();
        assert_eq!(get_account_signature(conn, 1).expect("empty"), None);

        set_account_signature(conn, 1, "Sent from Lamb Mail\n").expect("insert sig");
        assert_eq!(
            get_account_signature(conn, 1).expect("read"),
            Some("Sent from Lamb Mail".into())
        );

        set_account_signature(conn, 1, "Best regards,\nTester").expect("update sig");
        assert_eq!(
            get_account_signature(conn, 1).expect("read updated"),
            Some("Best regards,\nTester".into())
        );

        set_account_signature(conn, 1, "   ").expect("clear sig");
        assert_eq!(get_account_signature(conn, 1).expect("cleared"), None);
    }

    #[test]
    fn reply_to_and_priority_headers_are_encoded_and_emitted() {
        let high = build_full_message(
            &ComposeDraft {
                from: "me@e.test".into(),
                to: vec!["you@e.test".into()],
                subject: "Urgent".into(),
                body: "Hi".into(),
                reply_to: Some("reply@e.test\r\nBcc: evil@e.test".into()),
                priority: Some("high".into()),
                ..ComposeDraft::default()
            },
            1_788_000_000,
            "hdr1",
        );
        let high_s = String::from_utf8_lossy(&high);
        assert!(high_s.contains("Reply-To: "));
        assert!(!high_s.contains("\r\nBcc: evil@e.test"));
        assert!(high_s.contains("X-Priority: 1\r\nImportance: High\r\n"));

        let low = build_full_message(
            &ComposeDraft {
                from: "me@e.test".into(),
                to: vec!["you@e.test".into()],
                subject: "FYI".into(),
                body: "Low".into(),
                priority: Some("low".into()),
                ..ComposeDraft::default()
            },
            1_788_000_000,
            "hdr2",
        );
        let low_s = String::from_utf8_lossy(&low);
        assert!(low_s.contains("X-Priority: 5\r\nImportance: Low\r\n"));
        assert!(!low_s.contains("Reply-To:"));

        let normal = build_full_message(
            &ComposeDraft {
                from: "me@e.test".into(),
                to: vec!["you@e.test".into()],
                subject: "Normal".into(),
                body: "Hello".into(),
                priority: Some("normal".into()),
                ..ComposeDraft::default()
            },
            1_788_000_000,
            "hdr3",
        );
        let normal_s = String::from_utf8_lossy(&normal);
        assert!(!normal_s.contains("X-Priority:"));
        assert!(!normal_s.contains("Importance:"));
    }
}
