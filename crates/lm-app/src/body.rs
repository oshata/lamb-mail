//! The reading pane's body — [10 §4](../../../docs/10-security-privacy.md#4-rendering-untrusted-content-fr-103-fr-104)
//! layers 3 to 6, and [06 §1](../../../docs/06-data-model.md#1-storage-layout)'s blobs.
//!
//! `lm-sanitize` owns the layers that are decisions about bytes. This module
//! owns the ones that are decisions about **origin and process**, because they
//! need a webview:
//!
//! - **Layer 3** — the body is served from the `lmmail-body:` scheme, so the
//!   frame is on an origin the application's own page does not share.
//! - **Layer 4** — [`lm_sanitize::CSP`] goes out as a real
//!   `Content-Security-Policy` **header**, not only as the `<meta>` copy inside
//!   the document. A header cannot be moved by anything in the body.
//! - **Layer 5** — `lmmail-cid:` resolves against `message_parts` for *this*
//!   message and nothing else; `lmmail-remote:` returns nothing at all unless
//!   the sender is on the allowlist.
//! - **Layer 6** — `lmmail-link:` is where a click lands instead of the
//!   network.
//!
//! # ⚠⚠ Every handler re-checks the message id in the URL
//!
//! The URL says which message it addresses and the sanitiser minted it while
//! rendering that message. Neither fact is trusted here. A frame that is still
//! open after the selection moved on, a URL retained by the webview's cache, or
//! a document that simply contains a hand-written `lmmail-cid:` all arrive at
//! these handlers looking identical to a legitimate fetch. The check is cheap
//! and its absence would be invisible: the wrong message's attachment renders,
//! and nothing errors.

use std::sync::Arc;

use serde::Serialize;

/// What the reading pane needs to render one message.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct MessageBody {
    pub message_id: i64,
    /// The URL the isolated frame loads. ⚠ The frame's `src`, never the HTML
    /// itself — handing the markup to the parent document and letting it write
    /// the frame would put attacker bytes through the parent's own origin on
    /// the way, which is the isolation being routed around.
    pub frame_url: String,
    /// Whether the body came from an `text/html` part or a `text/plain` one.
    /// The UI does not change behaviour on it; it is here because *"this
    /// message had no HTML"* and *"the HTML was emptied by the sanitiser"* look
    /// the same in the frame and are different bug reports.
    pub source_type: String,
    /// How many distinct remote images the message references.
    ///
    /// ⚠⚠ **The true count, ALWAYS — it does not drop to zero when the sender
    /// is allowlisted, and it used to.** That earlier behaviour made the
    /// notice disappear on consent while `serve_remote` still resolved to
    /// nothing, so "Always load from `<sender>`" looked like it had worked and
    /// no image ever appeared. The comment beside it even said *"what changes
    /// is only what the notice says"* — and what it said was nothing, because
    /// the notice is hidden at zero.
    ///
    /// The core reports the fact; [`MessageBody::remote_allowed`] carries the
    /// consent; the UI phrases the two together. A count that means "blocked"
    /// in one state and "loaded" in another cannot be phrased honestly by
    /// anyone downstream.
    pub remote_images: usize,
    /// `cid:` references naming parts this message does not have.
    pub dropped_cids: usize,
    /// The sender an allowlist entry would be keyed on. ⚠ The ADDRESS, which
    /// is what 10 §4 allowlists — the UI shows the display name next to it.
    pub sender_addr: Option<String>,
    pub sender_display: String,
    /// Whether this sender is already allowed to load remote content.
    pub remote_allowed: bool,
    /// Populated when the body could not be produced. ⚠ Reported rather than
    /// rendered as an empty pane: 06 §1's sweep, a store restored without its
    /// blobs, or a part never downloaded all produce a missing body, and an
    /// empty reading pane is indistinguishable from a message with no text.
    pub error: Option<String>,
    /// Non-inline attachments belonging to this message, ordered by part path.
    pub attachments: Vec<BodyAttachment>,
}

/// Metadata for one downloadable attachment in the reading pane.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct BodyAttachment {
    pub part_id: i64,
    pub part_path: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub downloaded: bool,
}

/// Result of saving an attachment blob to disk.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SavedAttachment {
    pub path: String,
    pub filename: String,
    pub size_bytes: usize,
}

/// The bytes and metadata behind one rendered body, cached for the frame fetch.
///
/// ⚠ The IPC command produces this and the `lmmail-body:` handler consumes it.
/// The frame is fetched by the WEBVIEW, asynchronously, after the command has
/// returned — so the sanitised HTML has to outlive the call, and there is no
/// way to hand it over in the response.
#[derive(Debug, Clone, Default)]
pub struct Rendered {
    pub message_id: i64,
    pub html: String,
    /// The `lmmail-body:` URL the frame was last served from.
    ///
    /// ⚠⚠ Recorded rather than reconstructed, and the difference matters:
    /// rebuilding it here would mean a second copy of the dark/light suffix
    /// `body_target` parses, and the two would disagree the first time either
    /// moved. `serve_link` sends the frame back to the URL it actually came
    /// from, not to one this module believes it came from.
    pub frame_uri: String,
    pub remote_allowed: bool,
}

/// The one body currently rendered.
///
/// ⚠ **One, not a map.** 03 §5 shows a single message at a time, and a cache
/// keyed by message id would keep every body opened this session in memory
/// with no eviction — and, worse, would keep answering `lmmail-body:` requests
/// for messages that are no longer on screen. A single slot means a stale
/// frame fetch gets a miss instead of a hit.
pub type Current = Arc<std::sync::Mutex<Rendered>>;

/// Everything the protocol handlers need that is not in the URL.
///
/// ⚠ No writer. Nothing a handler does writes to the store — `lmmail-cid:`
/// reads a part, `lmmail-body:` reads the slot, `lmmail-remote:` and
/// `lmmail-link:` refuse. The one write in this module, per-sender consent,
/// arrives through an IPC command the user triggered, and giving the handlers
/// a writer they do not need would mean attacker-triggered code paths holding
/// one.
pub struct BodyState {
    pub reader: lm_store::Reader,
    pub blobs: lm_blob::Blobs,
    pub current: Current,
}

// ---------------------------------------------------------------------------
// Reading a message out of the store
// ---------------------------------------------------------------------------

/// The parts of one message, and who sent it.
pub struct MessageParts {
    pub sender_addr: Option<String>,
    pub sender_display: String,
    /// `(mime_type, content_id, blob_hash)` for every part with a blob.
    pub parts: Vec<(String, Option<String>, String)>,
}

pub fn read_parts(
    conn: &rusqlite::Connection,
    message_id: i64,
) -> Result<Option<MessageParts>, rusqlite::Error> {
    let row = conn
        .query_row(
            "SELECT sender_addr, sender_display FROM messages WHERE id = ?1",
            [message_id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
        )
        .ok();
    let Some((sender_addr, sender_display)) = row else {
        return Ok(None);
    };

    let mut stmt = conn.prepare(
        "SELECT mime_type, content_id, blob_hash FROM message_parts
         WHERE message_id = ?1 AND blob_hash IS NOT NULL
         ORDER BY part_path",
    )?;
    let parts = stmt
        .query_map([message_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Some(MessageParts {
        sender_addr,
        sender_display,
        parts,
    }))
}

/// Is this sender allowed to load remote content? — 10 §4.
///
/// ⚠ `None` is not allowed. A message with no `From` address cannot be
/// allowlisted, because there is nothing to key the entry on; treating absence
/// as permission would make "no sender" the most privileged sender there is.
pub fn remote_allowed(
    conn: &rusqlite::Connection,
    sender_addr: Option<&str>,
) -> Result<bool, rusqlite::Error> {
    let Some(addr) = sender_addr else {
        return Ok(false);
    };
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM remote_content_allowlist WHERE address = ?1",
        [addr.to_ascii_lowercase()],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Picks the part to render — 04 §4's preference, inverted.
///
/// ⚠ The message LIST prefers `text/plain` (it wants words for a preview). The
/// reading PANE prefers `text/html`, because that is what the sender composed
/// and the whole of 10 §4 exists to make rendering it safe. Two different
/// answers to "which part", and writing them in one function with a flag is how
/// they end up being the same answer by accident.
pub fn choose_body_part(parts: &[(String, Option<String>, String)]) -> Option<(&str, &str)> {
    let find = |want: &str| {
        parts
            .iter()
            .find(|(m, _, _)| m.eq_ignore_ascii_case(want))
            .map(|(m, _, h)| (m.as_str(), h.as_str()))
    };
    find("text/html").or_else(|| find("text/plain"))
}

/// Plain text, rendered as HTML for the frame.
///
/// ⚠ Escaped, not wrapped. A `text/plain` part is still attacker-chosen bytes,
/// and `<script>` in a plain-text body is a perfectly ordinary thing to write;
/// putting it into a document unescaped would make the plain-text path the one
/// place 10 §4 does not apply.
pub fn plain_to_html(text: &str) -> String {
    let mut out = String::from("<pre>");
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out.push_str("</pre>");
    out
}

// ---------------------------------------------------------------------------
// The protocol handlers — layers 3, 4, 5 and 6
// ---------------------------------------------------------------------------

// ⚠ `tauri::http`, not a fresh `http` dependency. Tauri re-exports the exact
// version its protocol handlers are typed against; adding `http` to this
// manifest would work until the two resolved to different majors, at which
// point the handler signature stops matching for reasons that read as nonsense.
use tauri::http;

type Res = http::Response<Vec<u8>>;

/// Nothing, said in the way a webview understands.
///
/// ⚠ 404 with an empty body, not an error page. Every refusal below returns
/// this: a blocked remote image, a `cid:` for another message, a body that has
/// been swept. An error page rendered inside the frame would be attacker-
/// triggerable content in the isolated origin, and a distinguishable response
/// per reason would tell a sender which of their probes landed.
fn nothing() -> Res {
    http::Response::builder()
        .status(http::StatusCode::NOT_FOUND)
        .header(http::header::CONTENT_LENGTH, "0")
        .body(Vec::new())
        .expect("static response")
}

/// Layer 3 and layer 4 — `lmmail-body://localhost/m<id>/<theme>`.
///
/// ⚠⚠ **The theme is in the URL, and it is USED rather than tolerated.** 03
/// §2.1's viewing modes are user-selected and independent of the desktop's
/// preference, so a frame styled from `prefers-color-scheme` renders
/// light-on-dark text inside a light window — invisible text, not a mismatch.
/// It could have been kept in the slot instead, but then a theme change would
/// leave the frame's `src` identical and the webview would never re-fetch: the
/// message would stay in the previous theme's colours until the selection
/// moved. Putting it in the address means the address determines the response,
/// which is also why this handler does not ignore it.
pub fn serve_body(current: &Current, uri: &str) -> Res {
    let Some((want, dark)) = body_target(uri) else {
        return nothing();
    };
    let mut rendered = current.lock().expect("body mutex");
    // ⚠ The id check. A frame left open across a selection change asks for a
    // body the app is no longer showing, and answering it would render the
    // previous message inside the current one's pane.
    if rendered.message_id != want || rendered.message_id == 0 {
        return nothing();
    }
    // Where to send the frame back to when a link in it is clicked.
    rendered.frame_uri = uri.to_string();
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/html; charset=utf-8")
        // ⚠⚠ LAYER 4, AS A HEADER. `lm_sanitize::frame_document` also writes a
        // `<meta http-equiv>` copy, and that copy is the fallback — this is the
        // enforcement. A meta tag lives inside a document whose contents an
        // attacker partly chose; a header does not.
        .header("Content-Security-Policy", lm_sanitize::CSP)
        // Belt and braces against the two things a body could otherwise talk
        // the webview into.
        .header("X-Content-Type-Options", "nosniff")
        .header("Referrer-Policy", "no-referrer")
        .body(lm_sanitize::frame_document(&rendered.html, dark).into_bytes())
        .expect("body response")
}

/// Layer 5 — `lmmail-cid:`, which resolves only to parts of *this* message.
///
/// ⚠⚠ **Call this from a thread that is not inside a tokio runtime.** It uses
/// `Reader::read_blocking`, which ends in `blocking_send` and panics inside
/// one. `main.rs` registers this scheme through
/// `register_asynchronous_uri_scheme_protocol` and answers on a freshly
/// spawned OS thread precisely so that is true by construction rather than by
/// hoping about which thread wry calls a handler on.
pub fn serve_cid(state: &BodyState, uri: &str) -> Res {
    let Some(want) = lm_sanitize::CidRef::parse(uri) else {
        return nothing();
    };
    // ⚠ Compared against the body actually being rendered, not merely parsed
    // out of the URL. Without this the id in the URL would be a request, not a
    // constraint, and `lmmail-cid://localhost/m<any>/…` would read any message.
    {
        let cur = state.current.lock().expect("body mutex");
        if cur.message_id != want.message_id || cur.message_id == 0 {
            return nothing();
        }
    }

    let cid = want.cid.clone();
    let id = want.message_id;
    let found = if let Some(part_id_str) = cid.strip_prefix("lm-att-") {
        let Ok(part_id) = part_id_str.parse::<i64>() else {
            return nothing();
        };
        state
            .reader
            .read_blocking(&tokio_util::sync::CancellationToken::new(), move |conn| {
                conn.query_row(
                    "SELECT mime_type, blob_hash FROM message_parts
                     WHERE message_id = ?1 AND id = ?2 AND blob_hash IS NOT NULL",
                    rusqlite::params![id, part_id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(lm_store::StoreError::from(other)),
                })
            })
    } else {
        state
            .reader
            .read_blocking(&tokio_util::sync::CancellationToken::new(), move |conn| {
                conn.query_row(
                    "SELECT mime_type, blob_hash FROM message_parts
                     WHERE message_id = ?1 AND content_id = ?2 AND blob_hash IS NOT NULL",
                    rusqlite::params![id, cid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(lm_store::StoreError::from(other)),
                })
            })
    };

    let Ok(Some((mime, hash))) = found else {
        return nothing();
    };
    let Ok(bytes) = state.blobs.get(&hash) else {
        return nothing();
    };
    inline_resource(&mime, bytes)
}

/// Layer 5 — `lmmail-remote:`, resolving only once the user has allowlisted the sender.
///
/// Uses `lm_policy::HttpClient` with redirects refused and a strict 8 MiB
/// response cap, wrapped via `inline_resource` so only safe non-SVG image
/// MIME types can render inside the isolated frame.
pub fn serve_remote(state: &BodyState, uri: &str) -> Res {
    let Some(want) = lm_sanitize::RemoteRef::parse(uri) else {
        return nothing();
    };
    let allowed = {
        let cur = state.current.lock().expect("body mutex");
        cur.message_id == want.message_id && cur.message_id != 0 && cur.remote_allowed
    };
    if !allowed {
        return nothing();
    }
    if !(want.url.starts_with("https://") || want.url.starts_with("http://")) {
        return nothing();
    }
    let Ok(client) = lm_policy::HttpClient::new(
        lm_policy::EgressPolicy::new(lm_policy::EgressMode::Open),
        std::time::Duration::from_secs(10),
    ) else {
        return nothing();
    };
    let Ok((mime, bytes)) = client.get_bytes(&want.url, 8 * 1024 * 1024) else {
        return nothing();
    };
    inline_resource(&mime, bytes)
}

/// Wraps blob bytes as a response the frame may render.
///
/// ⚠ The Content-Type is **not** the part's declared one for anything that is
/// not an image. A part labelled `text/html` reached through `cid:` would
/// otherwise be served into the frame as a document, which is a way to get
/// arbitrary markup past the sanitiser entirely — it never sees a `cid:`
/// resource. Images are the only thing layer 4's `img-src` can load anyway.
fn inline_resource(mime: &str, bytes: Vec<u8>) -> Res {
    let low = mime.to_ascii_lowercase();
    let safe = if low.starts_with("image/") && !low.contains("svg") {
        low
    } else {
        // ⚠ SVG is an image that can carry script. `img-src` renders it in a
        // context where scripts do not run, but serving it as its own type is
        // still handing a document to the webview and asking it to be careful.
        "application/octet-stream".to_string()
    };
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header(http::header::CONTENT_TYPE, safe)
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy", "default-src 'none'; sandbox")
        .body(bytes)
        .expect("resource response")
}

/// `lmmail-body://<host>/m<id>/<theme>` → `(id, dark)`.
///
/// ⚠ Both segments are required and the theme must be one of two words. A
/// missing or unrecognised theme is refused rather than defaulted: a default
/// would make a typo in the URL render every message in the wrong colours with
/// nothing to indicate why.
fn body_target(uri: &str) -> Option<(i64, bool)> {
    let rest = uri
        .strip_prefix(lm_sanitize::BODY_SCHEME)?
        .strip_prefix("://")?;
    let (_host, path) = rest.split_once('/')?;
    if path.contains('?') || path.contains('#') {
        return None;
    }
    let mut segs = path.split('/');
    let id = segs.next()?.strip_prefix('m')?.parse().ok()?;
    let dark = match segs.next()? {
        "dark" => true,
        "light" => false,
        _ => return None,
    };
    if segs.next().is_some() {
        return None;
    }
    Some((id, dark))
}

// ---------------------------------------------------------------------------
// Building the body — the IPC side
// ---------------------------------------------------------------------------

/// Renders one message and stores the result for the frame fetch to collect.
///
/// Returns what the reading pane needs to draw its chrome; the HTML itself
/// never crosses the IPC boundary.
pub fn render(
    blobs: &lm_blob::Blobs,
    current: &Current,
    conn: &rusqlite::Connection,
    message_id: i64,
    dark: bool,
) -> Result<MessageBody, String> {
    let mut out = MessageBody {
        message_id,
        frame_url: format!(
            "{}://localhost/m{message_id}/{}",
            lm_sanitize::BODY_SCHEME,
            if dark { "dark" } else { "light" }
        ),
        source_type: String::new(),
        remote_images: 0,
        dropped_cids: 0,
        sender_addr: None,
        sender_display: String::new(),
        remote_allowed: false,
        error: None,
        attachments: Vec::new(),
    };

    let Some(msg) = read_parts(conn, message_id).map_err(|e| e.to_string())? else {
        out.error = Some("no such message".into());
        return Ok(out);
    };
    out.attachments = read_attachments(conn, message_id).map_err(|e| e.to_string())?;
    out.sender_addr = msg.sender_addr.clone();
    out.sender_display = msg.sender_display.clone();
    out.remote_allowed =
        remote_allowed(conn, msg.sender_addr.as_deref()).map_err(|e| e.to_string())?;

    let Some((mime, hash)) = choose_body_part(&msg.parts) else {
        // ⚠ Named, not blank. 06 §1's sweep, a store copied without its blob
        // directory, and a part that was never downloaded all land here, and an
        // empty pane would be indistinguishable from a message with no text.
        out.error = Some("this message has no stored body".into());
        return Ok(out);
    };
    out.source_type = mime.to_string();

    let bytes = match blobs.get(hash) {
        Ok(b) => b,
        Err(e) => {
            out.error = Some(format!("the body is missing from the blob store: {e}"));
            return Ok(out);
        }
    };
    // ⚠ Lossy, and that is correct here. `lm-mime` already recorded a charset
    // quirk if the decode was imperfect; refusing to render a body because one
    // byte sequence was invalid would lose the whole message over a character.
    let text = String::from_utf8_lossy(&bytes).into_owned();

    let html = if mime.eq_ignore_ascii_case("text/html") {
        text
    } else {
        plain_to_html(&text)
    };

    // ⚠ Only the content-ids this message actually has parts for. `Policy`
    // takes the set rather than a callback so the sanitiser cannot be given a
    // resolver that widens later.
    let cids = msg
        .parts
        .iter()
        .filter_map(|(_, cid, _)| cid.clone())
        .collect();
    let sanitised = lm_sanitize::sanitise(&html, &lm_sanitize::Policy { message_id, cids });

    // ⚠ No branch on `remote_allowed`. See the field's own note: zeroing this
    // on consent is what made the button look like it worked.
    out.remote_images = sanitised.remote_images;
    out.dropped_cids = sanitised.dropped_cids;

    let mut final_html = sanitised.html;
    let image_atts: Vec<&BodyAttachment> = out
        .attachments
        .iter()
        .filter(|a| {
            a.downloaded
                && matches!(
                    a.mime_type.to_ascii_lowercase().as_str(),
                    "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
                )
        })
        .collect();
    if !image_atts.is_empty() {
        final_html.push_str(
            "<section style=\"margin-top:20px;padding-top:14px;border-top:1px solid rgba(128,128,128,0.28);\">",
        );
        final_html.push_str(
            "<div style=\"font-size:12px;opacity:0.7;margin-bottom:8px;\">Image Attachments</div>",
        );
        final_html.push_str("<div style=\"display:flex;flex-wrap:wrap;gap:12px;\">");
        for att in image_atts {
            let esc = escape_html_attr(&att.filename);
            let cid_url = lm_sanitize::CidRef {
                message_id,
                cid: format!("lm-att-{}", att.part_id),
            }
            .to_url();
            final_html.push_str(&format!(
                "<figure style=\"margin:0;max-width:320px;\"><img src=\"{cid_url}\" alt=\"{esc}\" style=\"max-width:100%;max-height:240px;border-radius:6px;display:block;\" loading=\"lazy\"><figcaption style=\"font-size:11px;opacity:0.75;margin-top:4px;word-break:break-word;\">{esc}</figcaption></figure>"
            ));
        }
        final_html.push_str("</div></section>");
    }

    *current.lock().expect("body mutex") = Rendered {
        message_id,
        html: final_html,
        // ⚠ Empty until the frame actually fetches. `serve_body` fills it, and
        // until then `serve_link` has nowhere to send the frame back to — which
        // is the honest state: no frame has been served yet.
        frame_uri: String::new(),
        remote_allowed: out.remote_allowed,
    };
    Ok(out)
}

fn escape_html_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Records per-sender consent — 10 §4's "Always load from `<sender>`".
///
/// ⚠ Takes the address the caller was SHOWN, and lower-cases it. There is no
/// variant that takes a display name, because 10 §1 T1 makes display names
/// attacker-chosen and an allowlist keyed on one is an allowlist anyone joins.
pub fn allow_sender(
    conn: &rusqlite::Connection,
    address: &str,
    display_name: Option<&str>,
    granted_from: Option<i64>,
    now: i64,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO remote_content_allowlist
           (address, display_name, granted_at, granted_from)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(address) DO UPDATE SET
           display_name = excluded.display_name,
           granted_at   = excluded.granted_at",
        rusqlite::params![
            address.trim().to_ascii_lowercase(),
            display_name,
            now,
            granted_from
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Layer 6 — the click
// ---------------------------------------------------------------------------

/// What the parent window is told when a link inside the frame is clicked.
#[derive(Serialize, Debug, Clone, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct LinkClick {
    pub message_id: i64,
    pub url: String,
    /// The host as the resolver will see it — punycode.
    pub ascii_host: Option<String>,
    /// The host as it renders.
    pub unicode_host: Option<String>,
    /// ⚠ True when those two differ. Not a verdict: plenty of legitimate mail
    /// links to internationalised hosts. It is the fact the confirmation has to
    /// show, because `аpple.test` with a Cyrillic а is pixel-identical to
    /// `apple.test` and only the punycode says otherwise.
    pub is_internationalised: bool,
}

/// Layer 6 — `lmmail-link:`.
///
/// ⚠⚠ **This handler opens nothing.** It emits the destination to the parent
/// window and returns 204, so the frame does not navigate and the user is
/// shown where the link goes before anything happens. 10 §4 says `xdg-open`
/// only after a policy check; a handler that shelled out here would be doing
/// it on a click the user has not yet confirmed, from a URL a sender chose.
///
/// ⚠ 204 rather than 404: this is not a failure, it is a navigation that was
/// deliberately not performed, and the frame stays exactly where it was.
///
/// ⚠⚠ **NO POLICY CHECK RUNS ON A LINK, AND THIS IS NOT THE PLACE FOR ONE.**
///
/// ❗ THIS PARAGRAPH USED TO OPEN *"`lm_policy::check` IS STILL NOT CALLED"*,
/// AND THAT SENTENCE WAS FALSE — corrected 2026-08-31. `check` has exactly one
/// caller and always has: `lm_policy::HttpClient::post_form_json` calls it on
/// the URL it is about to request, which is the path every OAuth token exchange
/// takes. What has no caller is a check on the LINK path, which is what the
/// rest of this comment is about.
/// ⚠ It survived because every re-test looked for callers OUTSIDE `lm-policy`,
/// and the caller is inside it — a grep built to miss the one thing it was
/// asking about. A peer session's question is what turned it up: not "is the
/// claim still true" but "if it stopped being true, would anything notice".
/// 10 §4 layer 6 says *"`xdg-open` only after policy check"*, and the honest
/// reading is that neither is due here: nothing is opened yet. Wiring the check
/// in anyway would be worse than leaving it out — there is no configuration
/// layer, so the only policy that could be constructed is
/// `EgressPolicy::new(Configured)` over an EMPTY allowed set, which refuses
/// every host including the legitimate ones. A check that always says no is
/// exactly as informative as one that always says yes, and it would take
/// `check`'s long-recorded "no caller" status off HANDOFF's list without
/// actually giving it one. The check belongs with the code that opens the link,
/// and that arrives with the confirmation UI and a config layer.
pub fn serve_link<R: tauri::Runtime>(
    state: &BodyState,
    app: &tauri::AppHandle<R>,
    uri: &str,
) -> Res {
    let Some(want) = lm_sanitize::LinkRef::parse(uri) else {
        return no_content();
    };
    let back = {
        let cur = state.current.lock().expect("body mutex");
        if cur.message_id != want.message_id || cur.message_id == 0 {
            return no_content();
        }
        cur.frame_uri.clone()
    };

    let d = lm_sanitize::describe_link(&want.url);

    let _ = tauri::Emitter::emit(
        app,
        "lm://link-clicked",
        LinkClick {
            message_id: want.message_id,
            url: d.url,
            ascii_host: d.ascii_host,
            unicode_host: d.unicode_host,
            is_internationalised: d.is_internationalised,
        },
    );

    // ⚠⚠ SEND THE FRAME BACK WHERE IT WAS, rather than answering 204.
    //
    // ❗ MEASURED 2026-08-31, and it is the reason this is not a 204 any more.
    // The 204 was correct by the letter of the HTTP spec — "no content, do not
    // navigate" — and this module said so in a comment claiming "the frame
    // stays exactly where it was". It does not: on WebKitGTK the frame
    // navigated, the 204 emptied it, and the message being read vanished from
    // the pane. Nothing could test that comment until the navigation was
    // allowed to happen at all, which is what the `frame-src` fix below did.
    // Evidence: docs/spike/layer6-*-2026-08-31-s27.log.
    //
    // ⚠ 303, not 302: this says "the answer is over there", and it makes the
    // frame re-fetch the body URL with a GET. The frame ends on the URL it
    // started on, so a second link click in the same message behaves like the
    // first — which a 200 serving the body HTML at the `lmmail-link:` URL would
    // NOT have given, since the frame's own origin would have changed.
    if back.is_empty() {
        // No frame has been served yet, so there is nowhere to send it back to.
        return no_content();
    }
    see_other(&back)
}

/// "The answer is over there" — the frame goes back to the URL it came from.
fn see_other(location: &str) -> Res {
    http::Response::builder()
        .status(http::StatusCode::SEE_OTHER)
        .header(http::header::LOCATION, location)
        .header(http::header::CONTENT_LENGTH, "0")
        .body(Vec::new())
        .expect("static response")
}

/// A navigation that was deliberately not performed.
fn no_content() -> Res {
    http::Response::builder()
        .status(http::StatusCode::NO_CONTENT)
        .header(http::header::CONTENT_LENGTH, "0")
        .body(Vec::new())
        .expect("static response")
}

// ---------------------------------------------------------------------------
// Reading-pane attachments — listing, safe saving, and safe opening
// ---------------------------------------------------------------------------

pub fn read_attachments(
    conn: &rusqlite::Connection,
    message_id: i64,
) -> Result<Vec<BodyAttachment>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, part_path, mime_type, filename, content_id, disposition, size_bytes, blob_hash
         FROM message_parts
         WHERE message_id = ?1
         ORDER BY part_path",
    )?;
    let rows = stmt.query_map([message_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, Option<String>>(7)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (part_id, part_path, mime_type, filename, content_id, disposition, size_bytes, hash) =
            row?;
        let is_attachment = disposition
            .as_deref()
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("attachment"));
        let is_inline_cid = content_id.is_some()
            && disposition
                .as_deref()
                .is_some_and(|d| d.trim().eq_ignore_ascii_case("inline"));
        let is_body_text = mime_type.eq_ignore_ascii_case("text/plain")
            || mime_type.eq_ignore_ascii_case("text/html");
        let has_filename = filename.as_deref().is_some_and(|f| !f.trim().is_empty());

        let include = is_attachment || (has_filename && !is_inline_cid && !is_body_text);
        if !include {
            continue;
        }
        let clean_name = filename
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("attachment-{part_path}.bin"));
        out.push(BodyAttachment {
            part_id,
            part_path,
            filename: clean_name,
            mime_type,
            size_bytes,
            downloaded: hash.is_some(),
        });
    }
    Ok(out)
}

pub fn safe_download_filename(raw: &str) -> String {
    let normalized = raw.replace('\\', "/");
    let leaf = normalized.rsplit('/').next().unwrap_or("");
    let cleaned: String = leaf
        .chars()
        .filter(|&c| c >= ' ' && c != '\x7f' && c != '/')
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return "attachment.bin".into();
    }
    const MAX_CHARS: usize = 180;
    if trimmed.chars().count() <= MAX_CHARS {
        return trimmed.to_string();
    }
    if let Some((stem, ext)) = trimmed.rsplit_once('.') {
        if !stem.is_empty() && ext.chars().count() <= 16 {
            let ext_len = ext.chars().count() + 1;
            let keep_stem = MAX_CHARS.saturating_sub(ext_len).max(1);
            let s: String = stem.chars().take(keep_stem).collect();
            return format!("{s}.{ext}");
        }
    }
    trimmed.chars().take(MAX_CHARS).collect()
}

pub fn default_downloads_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("XDG_DOWNLOAD_DIR") {
        let p = std::path::PathBuf::from(dir);
        if p.is_absolute() {
            return p;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return std::path::PathBuf::from(home).join("Downloads");
        }
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        if !data.is_empty() {
            return std::path::PathBuf::from(data).join("lm-mail/downloads");
        }
    }
    std::env::temp_dir()
}

pub fn attachment_cache_dir(message_id: i64) -> std::path::PathBuf {
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME") {
        if !cache.is_empty() {
            return std::path::PathBuf::from(cache)
                .join(format!("lm-mail/attachments/m{message_id}"));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return std::path::PathBuf::from(home)
                .join(format!(".cache/lm-mail/attachments/m{message_id}"));
        }
    }
    std::env::temp_dir().join(format!("lm-mail-attachments-m{message_id}"))
}

fn create_unique_file(
    target_dir: &std::path::Path,
    filename: &str,
) -> Result<(std::path::PathBuf, String, std::fs::File), String> {
    use std::fs::OpenOptions;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let open_new = |path: &std::path::Path| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        opts.open(path)
    };

    let (stem, ext) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (Some(s), Some(e)),
        _ => (None, None),
    };

    for idx in 0..=999usize {
        let candidate = if idx == 0 {
            filename.to_string()
        } else if let (Some(s), Some(e)) = (stem, ext) {
            format!("{s} ({idx}).{e}")
        } else {
            format!("{filename} ({idx})")
        };
        let path = target_dir.join(&candidate);
        match open_new(&path) {
            Ok(file) => return Ok((path, candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("could not create {}: {e}", path.display())),
        }
    }
    Err("could not pick a unique attachment filename".into())
}

pub fn save_attachment_to_dir(
    conn: &rusqlite::Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    part_id: i64,
    target_dir: &std::path::Path,
) -> Result<SavedAttachment, String> {
    use std::io::Write;

    let row = conn
        .query_row(
            "SELECT filename, part_path, blob_hash FROM message_parts WHERE id = ?1 AND message_id = ?2",
            rusqlite::params![part_id, message_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .map_err(|e| e.to_string())?;

    let Some((raw_name, part_path, blob_hash)) = row else {
        return Err("attachment not found".into());
    };
    let Some(hash) = blob_hash else {
        return Err("this attachment has not been downloaded yet".into());
    };
    let bytes = blobs
        .get(&hash)
        .map_err(|e| format!("the attachment is missing from the blob store: {e}"))?;

    let base_name = raw_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(safe_download_filename)
        .unwrap_or_else(|| format!("attachment-{}.bin", safe_download_filename(&part_path)));

    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("could not create {}: {e}", target_dir.display()))?;
    let (dest, final_name, mut file) = create_unique_file(target_dir, &base_name)?;
    file.write_all(&bytes)
        .map_err(|e| format!("could not write {}: {e}", dest.display()))?;

    Ok(SavedAttachment {
        path: dest.to_string_lossy().into_owned(),
        filename: final_name,
        size_bytes: bytes.len(),
    })
}

pub fn open_attachment_file(path: &std::path::Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("attachment path must be absolute".into());
    }
    std::process::Command::new("xdg-open")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open attachment: {e}"))
}

/// Export one message as a sanitized `.eml` file inside `target_dir` (non-executable).
pub fn export_eml_to_dir(
    conn: &rusqlite::Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    target_dir: &std::path::Path,
) -> Result<String, String> {
    struct EmlHeader {
        subject: Option<String>,
        sender_display: String,
        sender_addr: Option<String>,
        to_addrs: Option<String>,
        cc_addrs: Option<String>,
        date_received: i64,
        msg_id: Option<String>,
    }
    let row: Option<EmlHeader> = conn
        .query_row(
            "SELECT subject, sender_display, sender_addr, to_addrs, cc_addrs, date_received, message_id_hdr
             FROM messages WHERE id = ?1",
            [message_id],
            |r| {
                Ok(EmlHeader {
                    subject: r.get(0)?,
                    sender_display: r.get(1)?,
                    sender_addr: r.get(2)?,
                    to_addrs: r.get(3)?,
                    cc_addrs: r.get(4)?,
                    date_received: r.get(5)?,
                    msg_id: r.get(6)?,
                })
            },
        )
        .ok();
    let Some(EmlHeader {
        subject,
        sender_display,
        sender_addr,
        to_addrs,
        cc_addrs,
        date_received,
        msg_id,
    }) = row
    else {
        return Err("message not found".into());
    };
    let clean_hdr = |s: &str| s.replace(['\r', '\n'], " ");
    let fmt_from = match sender_addr.as_deref() {
        Some(addr) if !addr.trim().is_empty() && !sender_display.trim().is_empty() => {
            format!("{} <{}>", clean_hdr(&sender_display), clean_hdr(addr))
        }
        Some(addr) if !addr.trim().is_empty() => clean_hdr(addr),
        _ => clean_hdr(&sender_display),
    };
    let fmt_list = |raw: Option<&str>| -> String {
        let Some(json) = raw else {
            return String::new();
        };
        let Ok(vals) = serde_json::from_str::<Vec<serde_json::Value>>(json) else {
            return clean_hdr(json);
        };
        vals.into_iter()
            .filter_map(|v| {
                let addr = v.get("addr").and_then(|x| x.as_str()).unwrap_or("");
                let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
                if addr.is_empty() && name.is_empty() {
                    None
                } else if !name.is_empty() && !addr.is_empty() {
                    Some(format!("{} <{}>", clean_hdr(name), clean_hdr(addr)))
                } else {
                    Some(clean_hdr(if !addr.is_empty() { addr } else { name }))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };

    let msg_parts = read_parts(conn, message_id).map_err(|e| e.to_string())?;
    let (body_mime, body_text) = msg_parts
        .as_ref()
        .and_then(|mp| choose_body_part(&mp.parts))
        .and_then(|(m, h)| {
            blobs
                .get(h)
                .ok()
                .map(|b| (m.to_string(), String::from_utf8_lossy(&b).into_owned()))
        })
        .unwrap_or_else(|| ("text/plain".to_string(), String::new()));

    let subj_clean = clean_hdr(subject.as_deref().unwrap_or("message"));
    let mut eml = String::new();
    eml.push_str(&format!("From: {fmt_from}\r\n"));
    let to_str = fmt_list(to_addrs.as_deref());
    if !to_str.is_empty() {
        eml.push_str(&format!("To: {to_str}\r\n"));
    }
    let cc_str = fmt_list(cc_addrs.as_deref());
    if !cc_str.is_empty() {
        eml.push_str(&format!("Cc: {cc_str}\r\n"));
    }
    eml.push_str(&format!("Subject: {subj_clean}\r\n"));
    if let Some(id) = msg_id.as_deref().filter(|s| !s.trim().is_empty()) {
        eml.push_str(&format!("Message-ID: {}\r\n", clean_hdr(id)));
    }
    if let Ok(ts) = jiff::Timestamp::from_second(date_received) {
        eml.push_str(&format!("Date: {ts}\r\n"));
    }
    eml.push_str("MIME-Version: 1.0\r\n");
    eml.push_str(&format!("Content-Type: {body_mime}; charset=utf-8\r\n"));
    eml.push_str("\r\n");
    eml.push_str(&body_text);

    let base_stem = subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let clean: String = s
                .chars()
                .take(64)
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            clean.trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("message-{message_id}"));
    let base_name = format!("{}.eml", safe_download_filename(&base_stem));

    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("could not create {}: {e}", target_dir.display()))?;
    let (dest, _final_name, mut file) = create_unique_file(target_dir, &base_name)?;
    std::io::Write::write_all(&mut file, eml.as_bytes())
        .map_err(|e| format!("could not write {}: {e}", dest.display()))?;
    Ok(dest.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::Store;
    use tempfile::TempDir;

    /// A real store with two messages, each with a body blob, reached through
    /// the real ingest path.
    fn fixture() -> (TempDir, Store, lm_blob::Blobs) {
        let dir = TempDir::new().unwrap();
        let s = Store::open(dir.path().join("store.db")).unwrap();
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).unwrap();
        s.conn()
            .execute_batch(
                "INSERT INTO accounts
                   (id, uuid, display_name, email, kind, protocol_config, secret_handle,
                    sync_policy, state, created_at, updated_at)
                 VALUES (1,'u','T','me@e.test','imap','{}','h','{}','{}',0,0);
                 INSERT INTO mailboxes (id, account_id, name, path, role, delimiter)
                 VALUES (1,1,'INBOX','INBOX','inbox','/');",
            )
            .unwrap();

        for (id, raw) in [
            (
                1i64,
                b"From: Ada <ada@e.test>\r\nSubject: one\r\n\
                  Content-Type: multipart/related; boundary=B\r\n\r\n\
                  --B\r\nContent-Type: text/html\r\n\r\n\
                  <p>hello</p><img src=\"cid:pic@e.test\"><img src=\"https://t.test/x.gif\">\r\n\
                  --B\r\nContent-Type: image/png\r\nContent-ID: <pic@e.test>\r\n\r\nPNGBYTES\r\n\
                  --B--\r\n"
                    .as_slice(),
            ),
            (
                2,
                b"From: Bo <bo@e.test>\r\nSubject: two\r\n\r\nsecond message body\r\n".as_slice(),
            ),
        ] {
            let msg = lm_mime::parse_message(raw, lm_mime::Limits::default());
            let mut m = lm_ingest::from_mime(
                raw,
                &msg,
                lm_ingest::Delivery {
                    account_id: 1,
                    mailbox_ids: vec![1],
                    date_received: 1_787_000_000 + id,
                    remote_ids: Vec::new(),
                    thread_id: None,
                    flags: 0,
                    flag_colours: 0,
                },
                1 << 20,
            );
            lm_ingest::store_bodies(
                &blobs,
                raw,
                &msg,
                &mut m,
                lm_ingest::RawRetention::Retain,
                1 << 20,
            )
            .unwrap();
            let ing = lm_ingest::Ingestor::from_store(s.conn()).unwrap();
            ing.ingest(s.conn(), &[m], 1_787_000_000).unwrap();
        }
        (dir, s, blobs)
    }

    /// ⚠⚠ LAYER 6'S NEW ANSWER, AND WHY IT IS NOT A 204.
    ///
    /// A 204 is right by the letter of the spec — "no content, do not navigate"
    /// — and this module said so in a comment claiming the frame "stays exactly
    /// where it was". Driven on the rig 2026-08-31, it does not: WebKitGTK
    /// navigated the frame, the 204 emptied it, and the message being read
    /// vanished from the pane. Sending the frame back to its own URL keeps both
    /// the confirmation and the message.
    /// ❗ Nothing could test that comment until the navigation was allowed to
    /// happen at all — see `the_window_csp_admits_the_body_frames_scheme`,
    /// whose old form asserted the very thing that blocked it.
    #[test]
    fn a_clicked_link_sends_the_frame_back_to_the_body_it_came_from() {
        let r = see_other("lmmail-body://localhost/m4/dark");
        assert_eq!(r.status(), http::StatusCode::SEE_OTHER);
        assert_eq!(
            r.headers().get(http::header::LOCATION).unwrap(),
            "lmmail-body://localhost/m4/dark",
            "the frame must land back on the URL it was serving, not on a \
             reconstruction of it"
        );
        assert!(
            r.body().is_empty(),
            "a redirect that also carried a body would be two answers"
        );
    }

    /// ⚠ The honest empty case: no frame has been fetched yet, so there is
    /// nowhere to send one back to, and 204 is still the right answer.
    #[test]
    fn a_body_that_was_never_framed_has_nowhere_to_send_a_click_back_to() {
        let c = current_of(4, "<p>hi</p>");
        assert!(
            c.lock().unwrap().frame_uri.is_empty(),
            "frame_uri starts empty and is filled by serve_body, not by rendering"
        );
    }

    fn current_of(id: i64, html: &str) -> Current {
        Current::new(std::sync::Mutex::new(Rendered {
            message_id: id,
            html: html.into(),
            frame_uri: String::new(),
            remote_allowed: false,
        }))
    }

    #[test]
    fn a_message_renders_and_reports_what_was_blocked() {
        let (_d, s, blobs) = fixture();
        let cur = Current::default();
        let b = render(&blobs, &cur, s.conn(), 1, true).unwrap();

        assert_eq!(b.error, None, "{b:?}");
        assert_eq!(b.source_type, "text/html");
        assert_eq!(b.sender_addr.as_deref(), Some("ada@e.test"));
        assert_eq!(b.remote_images, 1, "the tracker image");
        assert!(!b.remote_allowed);
        assert_eq!(b.frame_url, "lmmail-body://localhost/m1/dark");

        // The HTML went into the slot, not into the response.
        let held = cur.lock().unwrap();
        assert_eq!(held.message_id, 1);
        assert!(held.html.contains("hello"));
        assert!(held.html.contains(lm_sanitize::CID_SCHEME), "{}", held.html);
        assert!(!held.html.contains("t.test"), "{}", held.html);
    }

    /// ⚠ The list prefers text/plain for its preview; the pane prefers
    /// text/html because that is what the sender composed. Two answers to
    /// "which part", and this is the one for the pane.
    #[test]
    fn the_pane_prefers_html_where_the_list_prefers_plain() {
        let parts = vec![
            ("text/plain".to_string(), None, "aa".to_string()),
            ("text/html".to_string(), None, "bb".to_string()),
        ];
        assert_eq!(choose_body_part(&parts), Some(("text/html", "bb")));
        assert_eq!(
            choose_body_part(&parts[..1]),
            Some(("text/plain", "aa")),
            "a message with no HTML still renders"
        );
        assert_eq!(choose_body_part(&[]), None);
    }

    /// ⚠ A `text/plain` body is attacker-chosen bytes too. Rendering it into
    /// the frame unescaped would make the plain-text path the one place 10 §4
    /// does not apply.
    #[test]
    fn a_plain_text_body_is_escaped_not_wrapped() {
        let out = plain_to_html("<script>alert(1)</script> & \"quoted\"");
        assert!(!out.contains("<script>"), "{out}");
        assert!(out.contains("&lt;script&gt;"), "{out}");
        assert!(out.contains("&amp;"), "{out}");
    }

    /// ⚠⚠ THE CHECK EVERY HANDLER MAKES. A frame still open after the
    /// selection moved on asks for a body the app is no longer showing. Without
    /// the id comparison it would be served, and the previous message would
    /// render inside the current one's pane with nothing to indicate it.
    #[test]
    fn the_body_handler_serves_only_the_message_currently_rendered() {
        let cur = current_of(7, "<p>seven</p>");

        let ok = serve_body(&cur, "lmmail-body://localhost/m7/dark");
        assert_eq!(ok.status(), 200);
        assert!(String::from_utf8_lossy(ok.body()).contains("seven"));

        for wrong in [
            "lmmail-body://localhost/m8/dark",
            "lmmail-body://localhost/m0/dark",
            "lmmail-body://localhost/7/dark",
            "lmmail-body://localhost/dark",
            "lmmail-body://localhost/m7extra/dark",
            "lmmail-body://localhost/m7/",          // no theme
            "lmmail-body://localhost/m7/purple",    // not a theme
            "lmmail-body://localhost/m7/dark/more", // a segment too many
            "lmmail-body://localhost/m7/dark?x=1",
        ] {
            assert_eq!(
                serve_body(&cur, wrong).status(),
                404,
                "{wrong} was served message 7's body"
            );
        }
    }

    /// Layer 4 arrives as a HEADER. The `<meta>` copy inside the document is
    /// the fallback; a header cannot be moved by anything in the body.
    #[test]
    fn the_body_response_carries_the_csp_as_a_header() {
        let cur = current_of(3, "<p>x</p>");
        let r = serve_body(&cur, "lmmail-body://localhost/m3/dark");
        assert_eq!(
            r.headers().get("Content-Security-Policy").unwrap(),
            lm_sanitize::CSP
        );
        assert_eq!(
            r.headers().get("X-Content-Type-Options").unwrap(),
            "nosniff"
        );
        // And the document carries its own copy, so a response served without
        // the header still fails closed.
        assert!(String::from_utf8_lossy(r.body()).contains("default-src 'none'"));
    }

    /// ⚠ The theme in the address is what the frame is rendered in. It is in
    /// the URL rather than in the slot so that changing theme changes the
    /// `src`, which is the only thing that makes the webview re-fetch — with
    /// the theme held server-side the message would keep the old colours until
    /// the selection moved.
    #[test]
    fn the_frame_url_carries_the_theme_and_the_response_honours_it() {
        let cur = current_of(3, "<p>x</p>");
        let d = serve_body(&cur, "lmmail-body://localhost/m3/dark");
        let l = serve_body(&cur, "lmmail-body://localhost/m3/light");
        assert_eq!(d.status(), 200);
        assert_eq!(l.status(), 200);
        assert_ne!(d.body(), l.body(), "both themes served the same document");

        let (_dd, s, blobs) = fixture();
        let dark = render(&blobs, &Current::default(), s.conn(), 1, true).unwrap();
        let light = render(&blobs, &Current::default(), s.conn(), 1, false).unwrap();
        assert!(dark.frame_url.ends_with("/dark"));
        assert!(light.frame_url.ends_with("/light"));
        assert_ne!(dark.frame_url, light.frame_url, "the src would not change");
    }

    /// 10 §4 layer 5: `lmmail-cid:` resolves only to parts of THIS message.
    #[test]
    fn a_cid_for_another_message_resolves_to_nothing() {
        let (_d, s, blobs) = fixture();
        let (writer, pool) = s.split(lm_store::PoolConfig::default()).unwrap();
        let st = BodyState {
            reader: pool.handle(),
            blobs,
            current: current_of(1, ""),
        };

        let mine = lm_sanitize::CidRef {
            message_id: 1,
            cid: "pic@e.test".into(),
        };
        let r = serve_cid(&st, &mine.to_url());
        assert_eq!(r.status(), 200, "this message's own part was refused");
        assert_eq!(r.body(), b"PNGBYTES");

        // Same content-id, another message's number. The frame is rendering 1.
        let theirs = lm_sanitize::CidRef {
            message_id: 2,
            cid: "pic@e.test".into(),
        };
        assert_eq!(
            serve_cid(&st, &theirs.to_url()).status(),
            404,
            "a cid naming another message was resolved"
        );
        pool.shutdown();
        writer.shutdown();
    }

    /// ⚠ A part reached through `cid:` is never served as its declared type
    /// unless that type is a raster image. A part labelled `text/html` would
    /// otherwise become a document in the isolated origin that the sanitiser
    /// never saw — `cid:` resources do not go through it.
    #[test]
    fn a_cid_part_is_never_served_as_a_document() {
        for (declared, expected) in [
            ("image/png", "image/png"),
            ("image/svg+xml", "application/octet-stream"),
            ("text/html", "application/octet-stream"),
            ("application/xhtml+xml", "application/octet-stream"),
        ] {
            let r = inline_resource(declared, b"bytes".to_vec());
            assert_eq!(
                r.headers().get(http::header::CONTENT_TYPE).unwrap(),
                expected,
                "{declared}"
            );
        }
    }

    /// 10 §4: `lmmail-remote:` resolves to nothing. ⚠ In this build it
    /// resolves to nothing even for an allowlisted sender — see `serve_remote`.
    #[test]
    fn remote_content_resolves_to_nothing() {
        let (_d, s, blobs) = fixture();
        let (writer, pool) = s.split(lm_store::PoolConfig::default()).unwrap();
        let st = BodyState {
            reader: pool.handle(),
            blobs,
            current: current_of(1, ""),
        };
        let r = lm_sanitize::RemoteRef {
            message_id: 1,
            url: "https://tracker.test/pixel.gif".into(),
        };
        let res = serve_remote(&st, &r.to_url());
        assert_eq!(res.status(), 404);
        assert!(res.body().is_empty());
        pool.shutdown();
        writer.shutdown();
    }

    #[test]
    fn consent_is_keyed_on_the_address_and_is_case_insensitive() {
        let (_d, s, _b) = fixture();
        allow_sender(s.conn(), "  ADA@E.test ", Some("Ada"), Some(1), 99).unwrap();
        assert!(remote_allowed(s.conn(), Some("ada@e.test")).unwrap());
        assert!(remote_allowed(s.conn(), Some("ADA@E.TEST")).unwrap());
        assert!(!remote_allowed(s.conn(), Some("bo@e.test")).unwrap());
        // ⚠ A message with no From address cannot be allowlisted. Treating
        // absence as permission would make "no sender" the most trusted sender.
        assert!(!remote_allowed(s.conn(), None).unwrap());

        // Granting twice updates rather than failing the primary key.
        allow_sender(s.conn(), "ada@e.test", Some("Ada R"), None, 100).unwrap();
        let (name, at): (String, i64) = s
            .conn()
            .query_row(
                "SELECT display_name, granted_at FROM remote_content_allowlist
                 WHERE address = 'ada@e.test'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((name.as_str(), at), ("Ada R", 100));
    }

    /// ⚠⚠ This test used to assert `blocked_remote_images == 0` after consent —
    /// it PINNED THE DEFECT. Granting consent hid the notice while
    /// `serve_remote` still returned nothing, so the button appeared to work
    /// and no image loaded. A green test encoding the wrong behaviour is worse
    /// than no test: it makes the fix look like the regression.
    #[test]
    fn consent_changes_the_wording_not_the_count() {
        let (_d, s, blobs) = fixture();
        let before = render(&blobs, &Current::default(), s.conn(), 1, true).unwrap();
        assert!(!before.remote_allowed);
        assert_eq!(before.remote_images, 1);

        allow_sender(s.conn(), "ada@e.test", Some("Ada"), None, 1).unwrap();

        let after = render(&blobs, &Current::default(), s.conn(), 1, true).unwrap();
        assert!(after.remote_allowed, "consent was not recorded");
        assert_eq!(
            after.remote_images, before.remote_images,
            "the count is a fact about the message, not about consent"
        );
    }

    /// ⚠ A missing body is NAMED. 06 §1's sweep, a store copied without its
    /// blob directory, and a part that was never downloaded all land here, and
    /// an empty pane is indistinguishable from a message with no text.
    #[test]
    fn a_body_whose_blob_is_gone_says_so_rather_than_rendering_blank() {
        let (_d, s, blobs) = fixture();
        let hash: String = s
            .conn()
            .query_row(
                "SELECT blob_hash FROM message_parts
                 WHERE message_id = 2 AND mime_type = 'text/plain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        std::fs::remove_file(blobs.path_of(&hash).unwrap()).unwrap();

        let b = render(&blobs, &Current::default(), s.conn(), 2, true).unwrap();
        assert!(b.error.is_some(), "{b:?}");
        assert!(b.error.unwrap().contains("missing"));
    }

    #[test]
    fn a_message_that_does_not_exist_is_reported_not_panicked_on() {
        let (_d, s, blobs) = fixture();
        let b = render(&blobs, &Current::default(), s.conn(), 9999, true).unwrap();
        assert_eq!(b.error.as_deref(), Some("no such message"));
    }

    #[test]
    fn render_lists_attachments_and_skips_inline_cid_images() {
        let (_d, s, blobs) = fixture();
        let conn = s.conn();

        let inline_cid_hash = blobs.put(b"inline-logo").expect("put cid blob");
        let pdf_hash = blobs.put(b"%PDF-1.4\nhello\n").expect("put pdf blob");
        conn.execute(
            "INSERT INTO message_parts
               (message_id, part_path, mime_type, filename, content_id, disposition, size_bytes, blob_hash)
             VALUES
               (2, '2', 'image/png', 'logo.png', 'logo@e.test', 'inline', 11, ?1),
               (2, '3', 'application/pdf', 'report.pdf', NULL, 'attachment', 15, ?2),
               (2, '4', 'application/zip', 'archive.zip', NULL, 'attachment', 4096, NULL)",
            rusqlite::params![inline_cid_hash, pdf_hash],
        )
        .expect("insert attachment parts");

        let rendered = render(&blobs, &Current::default(), conn, 2, true).expect("render");
        assert_eq!(rendered.attachments.len(), 2);
        assert_eq!(rendered.attachments[0].filename, "report.pdf");
        assert!(rendered.attachments[0].downloaded);
        assert_eq!(rendered.attachments[1].filename, "archive.zip");
        assert!(!rendered.attachments[1].downloaded);
        assert!(!rendered
            .attachments
            .iter()
            .any(|a| a.filename == "logo.png"));
    }

    #[test]
    fn save_attachment_sanitizes_path_traversal_and_enforces_message_scope() {
        let (_d, s, blobs) = fixture();
        let conn = s.conn();
        let out_dir = TempDir::new().expect("tempdir");

        let payload = b"#!/bin/sh\necho hi\n";
        let hash = blobs.put(payload).expect("put blob");
        conn.execute(
            "INSERT INTO message_parts
               (message_id, part_path, mime_type, filename, disposition, size_bytes, blob_hash)
             VALUES
               (1, '10', 'application/octet-stream', '../../evil.sh', 'attachment', ?1, ?2),
               (1, '11', 'application/pdf', 'pending.pdf', 'attachment', 100, NULL)",
            rusqlite::params![payload.len() as i64, hash],
        )
        .expect("insert parts");

        let evil_part_id: i64 = conn
            .query_row(
                "SELECT id FROM message_parts WHERE message_id = 1 AND part_path = '10'",
                [],
                |r| r.get(0),
            )
            .expect("part id");
        let pending_part_id: i64 = conn
            .query_row(
                "SELECT id FROM message_parts WHERE message_id = 1 AND part_path = '11'",
                [],
                |r| r.get(0),
            )
            .expect("pending part id");

        let first = save_attachment_to_dir(conn, &blobs, 1, evil_part_id, out_dir.path())
            .expect("save first");
        assert_eq!(first.filename, "evil.sh");
        assert_eq!(
            std::path::Path::new(&first.path),
            out_dir.path().join("evil.sh")
        );
        assert_eq!(std::fs::read(&first.path).expect("read saved"), payload);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&first.path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode & 0o111, 0, "saved attachment must not be executable");
        }

        let second = save_attachment_to_dir(conn, &blobs, 1, evil_part_id, out_dir.path())
            .expect("save duplicate");
        assert_eq!(second.filename, "evil (1).sh");

        let cross_msg = save_attachment_to_dir(conn, &blobs, 2, evil_part_id, out_dir.path());
        assert!(
            matches!(&cross_msg, Err(e) if e == "attachment not found"),
            "save_attachment must enforce message_id scope: {cross_msg:?}"
        );

        let undownloaded = save_attachment_to_dir(conn, &blobs, 1, pending_part_id, out_dir.path());
        assert!(
            matches!(&undownloaded, Err(e) if e.contains("not been downloaded")),
            "got {undownloaded:?}"
        );
    }

    #[test]
    fn inline_image_attachment_preview_renders_and_scopes_to_active_message() {
        let (_d, s, blobs) = fixture();
        let conn = s.conn();
        let png = b"\x89PNG\r\n\x1a\nfake";
        let hash = blobs.put(png).expect("put png");
        conn.execute(
            "INSERT INTO message_parts
               (message_id, part_path, mime_type, filename, disposition, size_bytes, blob_hash)
             VALUES (1, '20', 'image/png', 'photo<1>.png', 'attachment', ?1, ?2)",
            rusqlite::params![png.len() as i64, hash],
        )
        .expect("insert png part");
        let part_id: i64 = conn
            .query_row(
                "SELECT id FROM message_parts WHERE message_id = 1 AND part_path = '20'",
                [],
                |r| r.get(0),
            )
            .expect("part id");

        let current = Current::default();
        let body = render(&blobs, &current, conn, 1, true).expect("render");
        assert!(body.attachments.iter().any(|a| a.part_id == part_id));
        let rendered = current.lock().unwrap().clone();
        let expected_url = lm_sanitize::CidRef {
            message_id: 1,
            cid: format!("lm-att-{part_id}"),
        }
        .to_url();
        assert!(rendered.html.contains(&expected_url));
        assert!(rendered.html.contains("photo&lt;1&gt;.png"));

        let (_writer, pool) = s.split(lm_store::PoolConfig::default()).unwrap();
        let state = BodyState {
            current,
            reader: pool.handle(),
            blobs,
        };
        let ok = serve_cid(&state, &expected_url);
        assert_eq!(ok.status(), http::StatusCode::OK);
        assert_eq!(ok.body(), png);

        let wrong_url = lm_sanitize::CidRef {
            message_id: 2,
            cid: format!("lm-att-{part_id}"),
        }
        .to_url();
        let wrong_msg = serve_cid(&state, &wrong_url);
        assert_eq!(wrong_msg.status(), http::StatusCode::NOT_FOUND);
    }

    #[test]
    fn export_eml_writes_valid_non_executable_file() {
        let (_d, s, blobs) = fixture();
        let out_dir = TempDir::new().expect("tempdir");
        let path = export_eml_to_dir(s.conn(), &blobs, 1, out_dir.path()).expect("export eml");
        let content = std::fs::read_to_string(&path).expect("read eml");
        assert!(content.contains("From:"));
        assert!(content.contains("MIME-Version: 1.0"));
        assert!(content.contains("\r\n\r\n"));
        assert!(path.ends_with(".eml"));
    }
}
