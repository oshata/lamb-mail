//! 04 §172's attachment-text extraction — PDF, DOCX, ODT, TXT and HTML.
//!
//! The text this produces goes into `messages_fts.attachment_text`, which 04
//! §6.1 weights at ×0.5 against a subject's ×4. It is search fodder and nothing
//! else: it is never rendered, never shown to the user, and never returned
//! through IPC. That is what makes a lossy, best-effort extraction the right
//! shape — a PDF whose text comes out slightly wrong makes a search slightly
//! worse, where the same bytes rendered wrongly would be a security problem.
//!
//! ⚠⚠ EVERY INPUT HERE IS HOSTILE BY DEFAULT. 10 §11's T1 is a message sender
//! sending arbitrary attachments, and this crate is the first thing that parses
//! them in-process. Three bounds follow, and all three are enforced here rather
//! than left to callers:
//!
//!   * the INPUT is refused above `MAX_INPUT` before any parser sees it;
//!   * the OUTPUT is capped at `MAX_TEXT` — 04 §172's "1 MB per attachment";
//!   * a ZIP member is read through a BOUNDED reader, because a 40 KB DOCX can
//!     declare a 4 GB member and the archive never has to be honest about it.
//!
//! ⚠ A refusal is a normal outcome, not an error to shout about. Most
//! attachments are images and there is no text in a JPEG; `Kind::of` returning
//! `None` is the common case.

#![forbid(unsafe_code)]

use std::io::Read;

/// 04 §172's cap: "capped at 1 MB per attachment".
///
/// ⚠ Applied to the EXTRACTED TEXT, not the file. The spec's sentence is about
/// how much indexed text one attachment may contribute, and a 30 MB PDF that
/// yields two paragraphs is not the case worth refusing.
pub const MAX_TEXT: usize = 1024 * 1024;

/// The largest attachment this will open at all.
///
/// ⚠⚠ SEPARATE FROM `MAX_TEXT` AND NOT IN THE SPEC. A parser has to read a file
/// before it can tell you how little text is in it, so an output cap alone
/// still hands `pdf-extract` an arbitrary number of bytes. 64 MiB is well above
/// any real document and far below "the sender chose it".
pub const MAX_INPUT: usize = 64 * 1024 * 1024;

/// The largest single member this will decompress out of a ZIP container.
///
/// ⚠⚠ THE ZIP-BOMB BOUND. `word/document.xml` in a real DOCX is kilobytes;
/// deflate reaches ~1000:1, so a small archive can declare an enormous member.
/// The reader below is `take()`-bounded, so this is enforced on BYTES ACTUALLY
/// READ rather than on the header's claimed size — a header is attacker-written
/// and checking it proves nothing.
const MAX_ZIP_MEMBER: u64 = 32 * 1024 * 1024;

/// What this build can extract text from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Docx,
    Odt,
    Text,
    Html,
}

/// Why an extraction produced nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractError {
    /// Bigger than `MAX_INPUT`.
    TooLarge { bytes: usize },
    /// The parser refused it. ⚠ Carries a short reason for the log, never for
    /// the user: an attachment failing to index is not something to interrupt
    /// anyone about.
    Malformed(String),
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExtractError::TooLarge { bytes } => {
                write!(f, "attachment is {bytes} bytes, over the {MAX_INPUT} limit")
            }
            ExtractError::Malformed(why) => write!(f, "could not be read: {why}"),
        }
    }
}

impl std::error::Error for ExtractError {}

impl Kind {
    /// Decides from the MIME type, falling back to the filename extension.
    ///
    /// ⚠⚠ THE MIME TYPE IS ATTACKER-CHOSEN AND SO IS THE FILENAME, so neither
    /// is trusted for anything but ROUTING. Getting this wrong picks the wrong
    /// parser, which produces a `Malformed` and no text — it cannot produce
    /// wrong text attributed to the right message, because each parser either
    /// understands its container or refuses it.
    ///
    /// ⚠ The extension is a FALLBACK, not a tie-break: mail routinely carries
    /// `application/octet-stream` for everything, and a sender who labels a PDF
    /// that way is being ordinary rather than hostile.
    pub fn of(mime: &str, filename: Option<&str>) -> Option<Kind> {
        let m = mime.trim().to_ascii_lowercase();
        let m = m.split(';').next().unwrap_or("").trim();
        let by_mime = match m {
            "application/pdf" | "application/x-pdf" => Some(Kind::Pdf),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
                Some(Kind::Docx)
            }
            "application/vnd.oasis.opendocument.text" => Some(Kind::Odt),
            "text/html" | "application/xhtml+xml" => Some(Kind::Html),
            "text/plain" => Some(Kind::Text),
            _ => None,
        };
        if by_mime.is_some() {
            return by_mime;
        }
        let ext = filename?.rsplit('.').next()?.to_ascii_lowercase();
        match ext.as_str() {
            "pdf" => Some(Kind::Pdf),
            "docx" => Some(Kind::Docx),
            "odt" => Some(Kind::Odt),
            "htm" | "html" | "xhtml" => Some(Kind::Html),
            "txt" | "text" | "md" | "log" => Some(Kind::Text),
            _ => None,
        }
    }
}

/// Extracts indexable text, or explains why it could not.
pub fn extract(kind: Kind, bytes: &[u8]) -> Result<String, ExtractError> {
    if bytes.len() > MAX_INPUT {
        return Err(ExtractError::TooLarge { bytes: bytes.len() });
    }
    let text = match kind {
        Kind::Text => decode_text(bytes),
        Kind::Html => html_text(bytes),
        Kind::Pdf => pdf_text(bytes)?,
        Kind::Docx => zip_xml_text(bytes, "word/document.xml")?,
        Kind::Odt => zip_xml_text(bytes, "content.xml")?,
    };
    Ok(cap(collapse_whitespace(&text)))
}

/// ⚠ Lossy on purpose. A mislabelled charset is normal in mail, and one
/// undecodable byte must not cost the whole document's text.
fn decode_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Markup out, text in.
///
/// ⚠⚠ `ammonia` WITH AN EMPTY TAG ALLOWLIST, not a tag-stripping regex. It is
/// html5ever underneath, so it sees the tree a browser would build; a regex
/// sees angle brackets. `<script>` and `<style>` go through `clean_content_tags`
/// so their CONTENTS are dropped rather than indexed — otherwise every message
/// with a stylesheet contributes `font-family` to the search index.
fn html_text(bytes: &[u8]) -> String {
    use std::collections::HashSet;
    let src = String::from_utf8_lossy(bytes);
    let cleaned = ammonia::Builder::new()
        .tags(HashSet::new())
        // ⚠ `head` REMOVED 2026-08-26: it never did anything. `clean` parses a
        // FRAGMENT, so html5ever reparents `<head>`/`<title>` before this list
        // is consulted and the title text reaches the output regardless.
        // ⚠⚠ AND AMMONIA ALREADY DEFAULTS TO DROPPING script/style CONTENT —
        // `perturb-extract` E4 stayed green with this whole call removed, which
        // means the two obvious assertions about it were testing ammonia's
        // defaults, not this crate. Kept as explicit reinforcement against that
        // default changing under us; the control that can actually fire is on
        // `.tags()` below.
        .clean_content_tags(HashSet::from(["script", "style"]))
        .clean(&src)
        .to_string();
    // ⚠ Ammonia emits ESCAPED text, so `&amp;` would reach the index as five
    // characters and `you & me` would not match a search for "&". Unescaped
    // with quick-xml's own decoder rather than a hand-rolled table — the five
    // named entities are the easy half and numeric references are the half
    // that gets forgotten.
    match quick_xml::escape::unescape(&cleaned) {
        Ok(s) => s.into_owned(),
        // ⚠ An entity we cannot resolve is not a reason to lose the document.
        Err(_) => cleaned,
    }
}

fn pdf_text(bytes: &[u8]) -> Result<String, ExtractError> {
    // ⚠⚠ `catch_unwind` BECAUSE THIS PARSER PANICS ON HOSTILE INPUT AND A PANIC
    // HERE WOULD TAKE DOWN WHATEVER THREAD THE QUEUE RUNS ON. `pdf-extract`
    // indexes and unwraps its way through a format defined by what Acrobat
    // happens to accept; a malformed xref is an ordinary thing to receive by
    // mail. The queue must survive one bad attachment out of a mailbox.
    // ⚠ `AssertUnwindSafe` is sound here because nothing observable is shared
    // across the boundary — `bytes` is borrowed read-only and the result is
    // moved out.
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text_from_mem(bytes)
    }));
    match out {
        Ok(Ok(t)) => Ok(t),
        Ok(Err(e)) => Err(ExtractError::Malformed(e.to_string())),
        Err(_) => Err(ExtractError::Malformed("the PDF parser panicked".into())),
    }
}

/// DOCX and ODT: one named XML member inside a ZIP, text nodes concatenated.
fn zip_xml_text(bytes: &[u8], member: &str) -> Result<String, ExtractError> {
    let reader = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(reader)
        .map_err(|e| ExtractError::Malformed(format!("not a readable archive: {e}")))?;
    let entry = zip
        .by_name(member)
        .map_err(|e| ExtractError::Malformed(format!("no {member}: {e}")))?;

    // ⚠⚠ BOUNDED READ. `entry.size()` is the archive's CLAIM about the
    // decompressed size and a hostile archive may lie in either direction, so
    // the bound goes on the reader rather than on a trusted header.
    let mut buf = Vec::new();
    entry
        .take(MAX_ZIP_MEMBER)
        .read_to_end(&mut buf)
        .map_err(|e| ExtractError::Malformed(format!("{member} would not decompress: {e}")))?;

    xml_text(&buf)
}

/// Every text node in an XML document, in order.
///
/// ⚠ Element names are deliberately NOT matched — not `w:t` for DOCX, not
/// `text:p` for ODT. Two formats, one traversal: the namespaces differ, the
/// text nodes do not, and a name-matching version would silently return nothing
/// the day either vocabulary gained a wrapper element.
fn xml_text(bytes: &[u8]) -> Result<String, ExtractError> {
    use quick_xml::events::Event;
    let mut r = quick_xml::Reader::from_reader(bytes);
    r.config_mut().trim_text(false);
    let mut out = String::new();
    let mut buf = Vec::new();
    let mut skip_depth = 0usize;
    let mut pending_space = false;
    loop {
        match r.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                // ⚠ Skip the CONTENTS of these: an ODT's `office:settings` and
                // a DOCX's `w:instrText` are machine text, and indexing them
                // makes every document match "MERGEFIELD".
                let n = e.name();
                let local = n.local_name();
                // ⚠ Either this element starts a skipped region, or we are
                // already inside one — in both cases the depth goes up, so the
                // matching End takes it back down and nesting stays balanced.
                if skip_depth > 0
                    || matches!(local.as_ref(), b"settings" | b"instrText" | b"binary-data")
                {
                    skip_depth += 1;
                }
            }
            Ok(Event::End(_)) => {
                skip_depth = skip_depth.saturating_sub(1);
                // Two adjacent runs are two words; the boundary is where a
                // space belongs.
                pending_space = true;
            }
            Ok(Event::Text(t)) if skip_depth == 0 => {
                if let Ok(s) = t.decode() {
                    if !s.trim().is_empty() {
                        // ⚠⚠ THE SPACE COMES FROM AN ELEMENT BOUNDARY, NOT FROM
                        // EVERY FRAGMENT. quick-xml splits a text run at each
                        // entity reference, so joining fragments with a space
                        // turned `Gr&#252;&#223;e` into "Gr e" — a corrupted
                        // WORD, not a dropped accent, and it would have made
                        // that document unfindable by its own text. Caught by
                        // the ODT fixture; a hand-written XML snippet with no
                        // entities in it would have passed.
                        if pending_space && !out.is_empty() {
                            out.push(' ');
                        }
                        pending_space = false;
                        out.push_str(s.trim());
                    }
                }
                if out.len() > MAX_TEXT {
                    break;
                }
            }
            // ⚠ `&#252;`, `&amp;` and friends arrive as their own event in
            // quick-xml 0.38 and are NOT part of the Text event beside them.
            // Ignoring them silently drops characters out of the middle of
            // words, which is the failure above.
            Ok(Event::GeneralRef(r)) if skip_depth == 0 => {
                match r.resolve_char_ref() {
                    // A numeric reference — `&#252;` or `&#xFC;`.
                    Ok(Some(c)) => {
                        pending_space = false;
                        out.push(c);
                    }
                    // A named one. ⚠ Only XML's five predefined names are
                    // resolved here: an ODT or DOCX cannot legally use an HTML
                    // entity like `&nbsp;` without declaring it, and guessing
                    // at a DTD we never read would be inventing text.
                    _ => {
                        if let Ok(name) = std::str::from_utf8(r.as_ref()) {
                            let c = match name {
                                "amp" => Some('&'),
                                "lt" => Some('<'),
                                "gt" => Some('>'),
                                "quot" => Some('"'),
                                "apos" => Some('\''),
                                _ => None,
                            };
                            if let Some(c) = c {
                                pending_space = false;
                                out.push(c);
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => return Err(ExtractError::Malformed(format!("malformed XML: {e}"))),
        }
        buf.clear();
    }
    Ok(out)
}

/// ⚠ Runs of whitespace become one space. PDF extraction in particular emits
/// a great deal of layout whitespace, and an index full of it is an index of
/// nothing — it also eats the cap that real words should be using.
fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_TEXT));
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

/// ⚠⚠ TRUNCATES ON A CHARACTER BOUNDARY. `s.truncate(MAX_TEXT)` panics if that
/// byte index lands inside a multi-byte character, and the input that reaches
/// it is a document chosen by the sender — so the boundary case is reachable on
/// purpose, not by accident.
fn cap(mut s: String) -> String {
    if s.len() <= MAX_TEXT {
        return s;
    }
    let mut end = MAX_TEXT;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}
